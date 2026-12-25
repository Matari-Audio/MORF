#![forbid(unsafe_code)]
//! Zoomable signal plots and signed waveform thumbnails. Plot coordinates are also usable for input.

use std::fmt;
use std::sync::Arc;

use morf::geometry::{Point, Rect as GeoRect};
use morf::prelude::{A11y, Buttons, Color, Cursor, El, Font, Len, Rect, stack};
use morf::raw::{
    CanvasKey, ColorStop, Draw, FillRule, Gradient, Paint, Path, StrokeStyle, canvas_keyed,
    canvas_sized,
};
use morf::{DrawFont, DrawText, DrawTextAlign};
use morf_kit::paint::{solid, stroke};

use crate::scope::{Span, column, peak as loudest};

/// Theme and typography of a signal plot. The caller supplies the editor's colors and faces.
#[derive(Clone, Debug)]
pub struct SignalPlotStyle {
    pub plot: Color,
    pub panel: Color,
    pub ink1: Color,
    pub ink2: Color,
    pub accent: Color,
    pub wave_stops: Option<[Color; 3]>,
    pub font: Font,
    pub symbols: Font,
    pub corner: f32,
    pub border: Color,
    pub border_width: f32,
}

pub const RULER: f32 = 24.0;
pub const KEYFRAME_STRIP_H: f32 = 28.0;
/// Default waveform opacity scaling body fill, sink gradient, and crest/rim strokes.
pub const DEFAULT_WAVE_OPACITY: f32 = 0.34;
/// Default peak opacity of the playhead comet trail behind the current playhead line.
pub const DEFAULT_PLAYHEAD_TRAIL_ALPHA: f32 = 0.06;
const INSET: f32 = 0.0;
const INSET_Y: f32 = 7.0;
const KNOT: f32 = 4.8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlotView {
    pub bend: f32,
    pub value_bend: f32,
    pub time: [f32; 2],
    pub value: [f32; 2],
}

impl Default for PlotView {
    fn default() -> Self {
        Self {
            bend: 0.0,
            value_bend: 0.0,
            time: [0.0, 1.0],
            value: [0.0, 1.0],
        }
    }
}

impl PlotView {
    pub fn warp(self, t: f32) -> f32 {
        let k = (std::f32::consts::LN_10 * 4.0 * self.bend).exp_m1();
        if k > 1e-4 {
            (k * t).ln_1p() / k.ln_1p()
        } else {
            t
        }
    }

    pub fn unwarp(self, x: f32) -> f32 {
        let k = (std::f32::consts::LN_10 * 4.0 * self.bend).exp_m1();
        if k > 1e-4 {
            (x * k.ln_1p()).exp_m1() / k
        } else {
            x
        }
    }

    /// Asymmetric vertical power warp (`value_bend > 0` expands upper boost values and
    /// compresses deep floor values while remaining a smooth bijection on `[0.0, 1.0]`).
    pub fn warp_value(self, v: f32) -> f32 {
        let v = v.clamp(0.0, 1.0);
        let gamma = (1.0 + self.value_bend).max(0.1);
        if (gamma - 1.0).abs() > 1e-4 {
            v.powf(gamma)
        } else {
            v
        }
    }

    pub fn unwarp_value(self, y: f32) -> f32 {
        let y = y.clamp(0.0, 1.0);
        let gamma = (1.0 + self.value_bend).max(0.1);
        if (gamma - 1.0).abs() > 1e-4 {
            y.powf(1.0 / gamma)
        } else {
            y
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PlotFrame {
    pub view: PlotView,
    size: Rect,
}

impl PlotFrame {
    pub fn new(size: Rect, view: PlotView) -> Self {
        Self { view, size }
    }

    pub fn width(self) -> f32 {
        (self.size.w - 2.0 * INSET).max(1.0)
    }

    pub fn height(self) -> f32 {
        (self.size.h - RULER - INSET_Y).max(1.0)
    }

    pub fn point(self, [t, v]: [f32; 2]) -> Point {
        let [a, b] = self.view.time;
        let [lo, hi] = self.view.value;
        let lo_w = self.view.warp_value(lo);
        let hi_w = self.view.warp_value(hi);
        let dt = (b - a).max(1e-6);
        let dv = (hi_w - lo_w).max(1e-6);
        Point::new(
            INSET + ((self.view.warp(t) - a) / dt) * self.width(),
            RULER + ((hi_w - self.view.warp_value(v)) / dv) * self.height(),
        )
    }

    pub fn value_at(self, p: Point) -> [f32; 2] {
        let [a, b] = self.view.time;
        let [lo, hi] = self.view.value;
        let lo_w = self.view.warp_value(lo);
        let hi_w = self.view.warp_value(hi);
        let dt = (b - a).max(1e-6);
        let dv = (hi_w - lo_w).max(1e-6);
        let x = (p.x - INSET) / self.width();
        let y = (p.y - RULER) / self.height();
        [
            self.view.unwarp((a + x * dt).clamp(0.0, 1.0)),
            self.view.unwarp_value((hi_w - y * dv).clamp(0.0, 1.0)),
        ]
    }

    pub fn visible(self, p: Point) -> bool {
        (INSET - 1.0..=INSET + self.width() + 1.0).contains(&p.x)
            && (RULER - 1.0..=RULER + self.height() + 1.0).contains(&p.y)
    }

    /// Finds the closest point on the plotted curve to `target` within `radius` screen pixels,
    /// returning `(segment_index, curve_t, closest_screen_point, distance_px)`.
    /// Projects onto dense warped-time micro-chords with endpoint cliff clustering so steep decays,
    /// vertical steps, and narrow resonant bells maintain uniform perpendicular grab thickness.
    pub fn closest_on_curve(
        self,
        points: &[[f32; 2]],
        evaluate: impl Fn(f32) -> f32,
        target: Point,
        radius: f32,
    ) -> Option<(usize, f32, Point, f32)> {
        if points.len() < 2 || radius <= 0.0 {
            return None;
        }
        let mut best_d2 = radius * radius;
        let mut best: Option<(usize, f32, Point)> = None;
        for (j, seg) in points.windows(2).enumerate() {
            let ([t0, v0], [t1, v1]) = (seg[0], seg[1]);
            if t1 <= t0 {
                continue;
            }
            let pa = self.point([t0, v0]);
            let pb = self.point([t1, v1]);
            let x_lo = pa.x.min(pb.x);
            let x_hi = pa.x.max(pb.x);
            if target.x < x_lo - radius || target.x > x_hi + radius {
                continue;
            }
            let (ta, tb) = if x_hi - x_lo > 2.6 * radius {
                let px0 = (target.x - 1.3 * radius).max(x_lo);
                let px1 = (target.x + 1.3 * radius).min(x_hi);
                let u0 = self.value_at(Point::new(px0, RULER))[0].clamp(t0, t1);
                let u1 = self.value_at(Point::new(px1, RULER))[0].clamp(u0, t1);
                (u0, u1)
            } else {
                (t0, t1)
            };
            let wa = self.view.warp(ta);
            let wb = self.view.warp(tb);
            const STEPS: usize = 48;
            let mut prev_t = ta;
            let mut prev_p = self.point([ta, evaluate(ta)]);
            for k in 1..=STEPS {
                let s = k as f32 / STEPS as f32;
                // Smooth endpoint-clustered bijection w'(s) > 0 resolves extreme exponential bends near knots.
                let w = 0.15 * s + 0.85 * s * s * (3.0 - 2.0 * s);
                let cur_t = if k == STEPS {
                    tb
                } else {
                    self.view.unwarp(wa + (wb - wa) * w).clamp(ta, tb)
                };
                let cur_p = self.point([cur_t, evaluate(cur_t)]);
                let dx = cur_p.x - prev_p.x;
                let dy = cur_p.y - prev_p.y;
                let len2 = dx * dx + dy * dy;
                let frac = if len2 > 1e-10 {
                    (((target.x - prev_p.x) * dx + (target.y - prev_p.y) * dy) / len2)
                        .clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let q = Point::new(prev_p.x + frac * dx, prev_p.y + frac * dy);
                let d2 = (target.x - q.x).powi(2) + (target.y - q.y).powi(2);
                if d2 <= best_d2 {
                    best_d2 = d2;
                    best = Some((j, prev_t + frac * (cur_t - prev_t), q));
                }
                prev_t = cur_t;
                prev_p = cur_p;
            }
        }
        best.map(|(j, t, q)| (j, t, q, best_d2.sqrt()))
    }
}

#[derive(Debug)]
pub enum PlotSignal {
    Wave {
        samples: Arc<Vec<f32>>,
        side: Option<Arc<Vec<f32>>>,
        duration: f32,
        reference: Option<(Arc<Vec<f32>>, f32)>,
    },
    Spectrum(Vec<f32>),
    Tones(Vec<[f32; 2]>),
}

#[derive(Debug, Default)]
pub struct PlotMarks {
    pub selected: Vec<usize>,
    pub locked: Vec<(usize, char)>,
    pub hot_knot: Option<usize>,
    pub hot_segment: Option<Point>,
    pub marquee: Option<(Point, Point)>,
    pub label: Option<(usize, String)>,
    pub readout_at: Option<(Point, String)>,
}

pub struct Plot {
    pub view: PlotView,
    pub points: Vec<[f32; 2]>,
    pub evaluate: Box<dyn Fn(f32) -> f32 + Send + Sync>,
    pub signal: Option<PlotSignal>,
    pub x_ticks: Vec<(f32, String)>,
    pub y_ticks: Vec<(f32, String)>,
    pub marks: PlotMarks,
    pub head: Option<f32>,
    pub ghost_curves: Vec<Vec<[f32; 2]>>,
    pub baseline: Option<f32>,
    /// Multiplier (`0.0..=1.0`) applied to waveform body fill, halo, sink, and crest/rim strokes.
    pub wave_opacity: f32,
    /// Optional signal-driven horizontal color ramp (sampled evenly across `[0.0, 1.0]` screen width),
    /// overriding static `SignalPlotStyle::wave_stops` when `>= 2` stops are supplied.
    pub wave_ramp: Option<Arc<[Color]>>,
    /// Peak opacity (`0.0..=1.0`) of the playhead comet trail behind the playhead line.
    pub playhead_trail_alpha: f32,
    /// Optional hover tooltip attached directly to the interactive plot trace element.
    pub tip: Option<String>,
}

impl Default for Plot {
    fn default() -> Self {
        Self {
            view: PlotView::default(),
            points: Vec::new(),
            evaluate: Box::new(|_| 0.0),
            signal: None,
            x_ticks: Vec::new(),
            y_ticks: Vec::new(),
            marks: PlotMarks::default(),
            head: None,
            ghost_curves: Vec::new(),
            baseline: None,
            wave_opacity: DEFAULT_WAVE_OPACITY,
            wave_ramp: None,
            playhead_trail_alpha: DEFAULT_PLAYHEAD_TRAIL_ALPHA,
            tip: None,
        }
    }
}

impl Plot {
    #[must_use]
    pub fn with_ghost_curves(mut self, ghost_curves: Vec<Vec<[f32; 2]>>) -> Self {
        self.ghost_curves = ghost_curves;
        self
    }

    #[must_use]
    pub fn with_baseline(mut self, baseline: Option<f32>) -> Self {
        self.baseline = baseline;
        self
    }

    #[must_use]
    pub fn with_wave_opacity(mut self, wave_opacity: f32) -> Self {
        self.wave_opacity = wave_opacity.clamp(0.0, 1.0);
        self
    }

    #[must_use]
    pub fn with_wave_ramp(mut self, wave_ramp: Arc<[Color]>) -> Self {
        self.wave_ramp = Some(wave_ramp);
        self
    }

    #[must_use]
    pub fn with_playhead_trail_alpha(mut self, playhead_trail_alpha: f32) -> Self {
        self.playhead_trail_alpha = playhead_trail_alpha.clamp(0.0, 1.0);
        self
    }

    #[must_use]
    pub fn with_tip(mut self, tip: impl Into<String>) -> Self {
        self.tip = Some(tip.into());
        self
    }
}

impl fmt::Debug for Plot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plot")
            .field("view", &self.view)
            .field("knots", &self.points.len())
            .field("head", &self.head)
            .field("ghost_curves", &self.ghost_curves.len())
            .field("baseline", &self.baseline)
            .field("wave_opacity", &self.wave_opacity)
            .field("playhead_trail_alpha", &self.playhead_trail_alpha)
            .finish_non_exhaustive()
    }
}

pub fn box_at(a: Point, b: Point) -> Path {
    polyline([a, Point::new(b.x, a.y), b, Point::new(a.x, b.y)], true)
}

/// Rounded rectangle closed polyline approximating each 90° corner with 4 smooth arc segments.
pub fn round_box_at(a: Point, b: Point, radius: f32) -> Path {
    let x0 = a.x.min(b.x);
    let x1 = a.x.max(b.x);
    let y0 = a.y.min(b.y);
    let y1 = a.y.max(b.y);
    let r = radius.max(0.0).min(0.5 * (x1 - x0)).min(0.5 * (y1 - y0));
    if r <= 1e-3 {
        return box_at(Point::new(x0, y0), Point::new(x1, y1));
    }
    let q = std::f32::consts::FRAC_PI_2;
    let corners = [
        (x1 - r, y0 + r, -q),
        (x1 - r, y1 - r, 0.0),
        (x0 + r, y1 - r, q),
        (x0 + r, y0 + r, 2.0 * q),
    ];
    let mut pts = Vec::with_capacity(20);
    for (cx, cy, start) in corners {
        for step in 0..=4 {
            let theta = start + q * (step as f32 * 0.25);
            let (s, c) = theta.sin_cos();
            pts.push(Point::new(cx + r * c, cy + r * s));
        }
    }
    polyline(pts, true)
}

fn polyline(points: impl IntoIterator<Item = Point>, closed: bool) -> Path {
    let mut path = Path::new();
    let mut points = points.into_iter();
    if let Some(first) = points.next() {
        path.move_to(first);
        for point in points {
            path.line_to(point);
        }
        if closed {
            path.close();
        }
    }
    path
}

fn circle(at: Point, radius: f32) -> Path {
    let mut path = Path::new();
    path.circle(at, radius);
    path
}

fn diamond(at: Point, rx: f32, ry: f32) -> Path {
    polyline(
        [
            Point::new(at.x, at.y - ry),
            Point::new(at.x + rx, at.y),
            Point::new(at.x, at.y + ry),
            Point::new(at.x - rx, at.y),
        ],
        true,
    )
}

fn linear<const N: usize>(a: Point, b: Point, stops: [(f32, Color); N]) -> Paint {
    Paint::Gradient(Gradient::linear(
        a,
        b,
        stops
            .map(|(offset, c)| ColorStop {
                offset,
                rgba: c.to_linear_rgba().to_array(),
            })
            .to_vec(),
    ))
}

fn linear_vec(a: Point, b: Point, stops: Vec<(f32, Color)>) -> Paint {
    Paint::Gradient(Gradient::linear(
        a,
        b,
        stops
            .into_iter()
            .map(|(offset, c)| ColorStop {
                offset,
                rgba: c.to_linear_rgba().to_array(),
            })
            .collect::<Vec<_>>(),
    ))
}

fn line(a: Point, b: Point, ink: Color, width: f32) -> Draw {
    Draw::stroke(polyline([a, b], false), solid(ink), stroke(width, true))
}

fn measure_plot_text(font: &Font, draw_font: Option<&DrawFont>, text: &str, size_px: f32) -> f32 {
    if text.trim().is_empty() {
        return 0.0;
    }
    if let Some(df) = draw_font {
        df.measure_width(text, size_px, &[], font.weight).max(0.0)
    } else {
        // Matches `DrawText::ink_bounds_scaled` and `FallbackLineMetrics::measure_width`.
        text.chars().count() as f32 * size_px.max(6.0) * 0.56
    }
}

fn plot_text_in(
    rect: GeoRect,
    text: impl Into<String>,
    size_px: f32,
    color: Color,
    font: Option<DrawFont>,
    weight: u16,
    align: DrawTextAlign,
) -> Draw {
    Draw::text_styled(
        DrawText::in_rect(rect, text, size_px, color.to_linear_rgba().to_array())
            .font_opt(font)
            .weight(weight)
            .align(align),
    )
}

fn draw_readout_pill(
    draws: &mut Vec<Draw>,
    t: &SignalPlotStyle,
    font_handle: Option<&DrawFont>,
    size: Rect,
    at: Point,
    lift: f32,
    text: &str,
) {
    const READOUT_PX: f32 = 11.0;
    let text_w = measure_plot_text(&t.font, font_handle, text, READOUT_PX);
    if text_w <= 0.0 {
        return;
    }
    let pad_x = 7.5;
    let h = 20.0;
    let w = (text_w + 2.0 * pad_x).ceil();
    let x = (at.x - w * 0.5)
        .round()
        .clamp(2.0, (size.w - w - 2.0).floor().max(2.0));
    let y = if at.y - lift < RULER + 3.0 {
        (at.y + 10.0)
            .round()
            .min((size.h - h - 2.0).floor().max(RULER + 3.0))
    } else {
        (at.y - lift).round().max(RULER + 3.0)
    };
    draws.push(Draw::fill(
        round_box_at(
            Point::new(x - 2.2, y + 3.0 - 2.2),
            Point::new(x + w + 2.2, y + h + 3.0 + 2.2),
            8.2,
        ),
        solid(Color::from_rgba8(0, 0, 0, 38)),
    ));
    draws.push(Draw::fill(
        round_box_at(
            Point::new(x - 1.0, y + 1.5 - 1.0),
            Point::new(x + w + 1.0, y + h + 1.5 + 1.0),
            7.0,
        ),
        solid(Color::from_rgba8(0, 0, 0, 68)),
    ));
    let bg = round_box_at(Point::new(x, y), Point::new(x + w, y + h), 6.0);
    draws.push(Draw::fill(bg.clone(), solid(t.panel.mix(t.ink1, 0.032))));
    draws.push(Draw::stroke(
        bg,
        solid(t.ink1.mix(t.accent, 0.22).with_alpha(0.09)),
        stroke(1.0, true),
    ));
    draws.push(plot_text_in(
        GeoRect::new(x, y, w, h),
        text,
        READOUT_PX,
        t.ink1,
        font_handle.cloned(),
        t.font.weight,
        DrawTextAlign::Center,
    ));
}

/// 25-stop attack-weighted OKLCH/OKLab spectral gradient (`u = t^0.65`, transient strike boost at `t = 0`).
pub fn wave_stops_25([c0, c1, c2]: [Color; 3], alpha: f32) -> Vec<(f32, Color)> {
    (0..=24)
        .map(|k| {
            let t_stop = k as f32 / 24.0;
            let u = t_stop.powf(0.65);
            let (ca, cb, seg_t) = if u < 0.45 {
                (c0, c1, u / 0.45)
            } else {
                (c1, c2, (u - 0.45) / 0.55)
            };
            let mixed = ca.mix(cb, seg_t);
            let polar_c = ca.0.c + (cb.0.c - ca.0.c) * seg_t;
            let c_walk = mixed.0.c + (polar_c - mixed.0.c).max(0.0) * 0.65;
            let strike = (1.0 - t_stop).powi(5);
            let l = (mixed.0.l + 0.055 * strike).clamp(0.0, 1.0);
            let c = c_walk * (1.0 + 0.16 * strike);
            (
                t_stop,
                Color::oklcha(l, c, mixed.0.h, alpha).emissive(mixed.hdr_gain()),
            )
        })
        .collect()
}

/// The body of a waveform gets denser from its centre to full scale in this many coarse steps, each
/// of this many fine ones.
const WAVE_STEPS: usize = 8;
/// The sheen along its edges, `(reach, opacity)`: together about `0.18 * exp(-distance / 2)`.
const WAVE_SHEEN: [(f32, f32); 5] = [
    (0.5, 0.040),
    (1.2, 0.045),
    (2.2, 0.038),
    (3.6, 0.028),
    (6.0, 0.018),
];

#[allow(clippy::too_many_arguments)]
fn wave(
    draws: &mut Vec<Draw>,
    f: PlotFrame,
    t: &SignalPlotStyle,
    samples: &[f32],
    side: Option<&[f32]>,
    duration: f32,
    reference: Option<(&[f32], f32)>,
    wave_opacity: f32,
    wave_ramp: Option<&[Color]>,
) {
    if samples.is_empty() {
        return;
    }
    let op = wave_opacity.clamp(0.0, 1.0);
    if op <= 1e-4 {
        return;
    }
    let ink = t.accent;
    let peak = reference
        .map_or(samples, |(samples, _)| samples)
        .iter()
        .fold(1.0_f32, |a, v| a.max(v.abs()));

    // Half-logical-pixel columns (1 physical px at 2x DPI) with symmetric centered windows keep
    // steep attack cycles silky-smooth while `column_stats` guarantees zero aliasing at any zoom.
    let count = (f.width() * 2.0).ceil().max(1.0) as usize;
    let dx = f.width() / count as f32;
    let x = |i: usize| INSET + i as f32 * dx;
    let rate = samples.len() as f32 / duration.max(1e-5);
    let edge_hi = INSET + f.width();
    let sample_at_x = |px: f32| f.value_at(Point::new(px.clamp(INSET, edge_hi), RULER))[0] * rate;

    // Audio waveform stays vertically centered in the stage even when curve value bounds are zoomed/warped.
    let y = |v: f32| RULER + (0.5 - 0.45 * (v / peak)) * f.height();
    let center = y(0.0);

    #[derive(Clone, Copy)]
    struct Col {
        px: f32,
        min_v: f32,
        max_v: f32,
        rms_v: f32,
        spp: f32,
    }

    let mut cols = Vec::with_capacity(count + 1);
    let mut sig_top_pts = Vec::with_capacity(count + 1);
    let mut sig_bot_pts = Vec::with_capacity(count + 1);
    let mut halo_top = Vec::new();
    let mut halo_bot = Vec::new();
    for i in 0..=count {
        let px = x(i);
        let a = sample_at_x(px - 0.5 * dx);
        let b = sample_at_x(px + 0.5 * dx);
        let spp = (b - a).abs();
        let [min_v, max_v, _, rms_v] = column(samples, a, b);
        cols.push(Col {
            px,
            min_v,
            max_v,
            rms_v,
            spp,
        });
        // True continuous column envelope — never clamped to `center`, so unipolar noisy ribbons
        // riding on positive/negative cycles keep their real thickness without a centerline cut.
        sig_top_pts.push(Point::new(px, y(max_v)));
        sig_bot_pts.push(Point::new(px, y(min_v)));
        if let Some(side) = side {
            let [lo, hi, ..] = column(side, a, b);
            let spread = (-lo).max(hi);
            halo_top.push(Point::new(px, y((max_v + spread).min(peak))));
            halo_bot.push(Point::new(px, y((min_v - spread).max(-peak))));
        }
    }

    let gx0 = f.point([0.0, 0.5]).x;
    let gx1 = f.point([1.0, 0.5]).x.max(gx0 + 1.0);
    let make_paint = |lift: f32, alpha: f32| {
        let tint = |c: Color| {
            let base = if lift > 0.0 { c.mix(t.ink1, lift) } else { c };
            base.with_alpha(alpha)
        };
        if let Some(ramp) = wave_ramp
            && ramp.len() >= 2
        {
            let denom = (ramp.len() - 1) as f32;
            let stops: Vec<(f32, Color)> = ramp
                .iter()
                .enumerate()
                .map(|(i, &c)| (i as f32 / denom, tint(c)))
                .collect();
            return linear_vec(
                Point::new(INSET, center),
                Point::new(edge_hi, center),
                stops,
            );
        }
        match t.wave_stops {
            Some(stops) => linear_vec(
                Point::new(gx0, center),
                Point::new(gx1, center),
                wave_stops_25(stops, 1.0)
                    .into_iter()
                    .map(|(pos, c)| (pos, tint(c)))
                    .collect(),
            ),
            None => solid(tint(ink)),
        }
    };

    // Subtle zero-crossing reference axis for polarity & symmetry.
    draws.push(line(
        Point::new(INSET, center),
        Point::new(edge_hi, center),
        t.ink1.with_alpha(0.09 * op),
        0.75,
    ));

    // Stereo side halo behind the mono peak silhouette.
    if side.is_some() && !halo_top.is_empty() {
        let halo = polyline(halo_top.into_iter().chain(halo_bot.into_iter().rev()), true);
        draws.push(Draw::fill(halo, make_paint(0.0, 0.22 * op)));
    }

    // Collect unbroken outer contour runs into ONE multi-subpath `Path`: continuous `sig_top`
    // across all active columns (exact sub-pixel continuity across zero crossings), plus `sig_bot`
    // ONLY where the ribbon opens wider than 1.25 px so thin resolved sine traces never get double
    // borders while dense/noisy envelopes get crisp top + bottom borders with zero center cuts.
    let mut rim_path = Path::new();
    let mut has_rim = false;
    let append_rim_runs =
        |rim_path: &mut Path, has_rim: &mut bool, pts: &[Point], active: &dyn Fn(usize) -> bool| {
            let n = pts.len();
            let mut i = 0;
            while i < n {
                if !active(i) {
                    i += 1;
                    continue;
                }
                let start = i;
                while i + 1 < n && active(i + 1) {
                    i += 1;
                }
                let end = i;
                let lo = start.saturating_sub(1);
                let hi = (end + 1).min(n - 1);
                if hi > lo {
                    rim_path.move_to(pts[lo]);
                    for &pt in &pts[lo + 1..=hi] {
                        rim_path.line_to(pt);
                    }
                    *has_rim = true;
                }
                i += 1;
            }
        };
    append_rim_runs(&mut rim_path, &mut has_rim, &sig_top_pts, &|i| {
        (sig_top_pts[i].y - center).abs() > 0.1 || (sig_bot_pts[i].y - center).abs() > 0.1
    });
    append_rim_runs(&mut rim_path, &mut has_rim, &sig_bot_pts, &|i| {
        sig_bot_pts[i].y - sig_top_pts[i].y > 1.25
    });

    let body_op = (op * 1.45).min(0.68);
    let rim_op = (op * 1.95).min(0.92);

    // The inner RMS core blooms only where many cycles share a column, and closes to the centre
    // on single resolved cycles.
    let eps = 1e-4 * peak;
    let one_sided = |c: &Col| (c.max_v > eps) != (c.min_v < -eps);
    let (mut core_top, mut core_bot) = (Vec::new(), Vec::new());
    for (i, c) in cols.iter().enumerate() {
        let crossing = c.max_v > eps
            && c.min_v < -eps
            && i > 0
            && i < count
            && one_sided(&cols[i - 1])
            && one_sided(&cols[i + 1])
            && (cols[i - 1].max_v > eps) != (cols[i + 1].max_v > eps);
        let depth = ((-c.min_v).min(c.max_v) / peak).clamp(0.0, 1.0);
        let mix = if crossing {
            0.0
        } else {
            ((c.spp - 1.2) / 3.0).clamp(0.0, 1.0) * (depth * 6.0).min(1.0)
        };
        let core = c.rms_v * mix;
        core_top.push(Point::new(c.px, y(core.min(c.max_v.max(0.0)))));
        core_bot.push(Point::new(c.px, y((-core).max(c.min_v.min(0.0)))));
    }
    let between = |top: &[Point], bot: &[Point]| {
        polyline(top.iter().copied().chain(bot.iter().rev().copied()), true)
    };
    let half_h = (0.45 * f.height()).max(1.0);
    // Opacity grows from the centre outwards, over a colour that runs along x. Coarse steps reach
    // out to the edge, each over the ones before it; the fine steps between two of them stop where
    // the next coarse one starts. So few layers lie on one pixel, and all are too faint for a seam.
    let bands = |opacity: &dyn Fn(f32) -> f32| -> Vec<Draw> {
        let mut out = Vec::new();
        let mut ring = |from: f32, to: f32, below: f32, want: f32| {
            let paint = make_paint(0.0, (want - below) / (1.0 - below));
            let mut fill = |top: f32, bottom: f32| {
                let rect = box_at(Point::new(INSET, top), Point::new(edge_hi, bottom));
                out.push(Draw::fill(rect, paint.clone()));
            };
            if from == 0.0 {
                fill(center - to, center + to);
            } else {
                fill(center - to, center - from);
                fill(center + from, center + to);
            }
        };
        let at = |step: usize| step as f32 / (WAVE_STEPS * WAVE_STEPS) as f32;
        let want = |step: usize| opacity(at(step) + 0.5 * at(1));
        let edge = f.height();
        let mut coarse = 0.0;
        for zone in 0..WAVE_STEPS {
            let first = zone * WAVE_STEPS;
            let next = if zone + 1 == WAVE_STEPS {
                edge
            } else {
                at(first + WAVE_STEPS) * half_h
            };
            ring(at(first) * half_h, edge, coarse, want(first));
            coarse = want(first);
            for step in first + 1..first + WAVE_STEPS {
                ring(at(step) * half_h, next, want(step - 1), want(step));
            }
        }
        out
    };

    // Where the ribbon lies on one side of the centre, the lobe below it fades out towards it.
    let lobe_far = |i: usize| -> f32 {
        let (top, bot) = (sig_top_pts[i].y, sig_bot_pts[i].y);
        if bot < center { bot } else { top.max(center) }
    };
    let lobe = (0..=count).map(|i| Point::new(x(i), lobe_far(i)));
    let lobe = polyline(
        lobe.chain([Point::new(edge_hi, center), Point::new(INSET, center)]),
        true,
    );
    draws.push(Draw::clip_path(
        lobe,
        FillRule::NonZero,
        bands(&|v| 0.55 * body_op * v.powf(0.85)),
    ));

    let mut body = bands(&|v| body_op * (0.50 + 0.50 * v.powf(0.88)));
    body.push(Draw::fill(
        between(&core_top, &core_bot),
        make_paint(0.0, 0.12 * body_op),
    ));
    // A sheen inwards from both edges: strokes on them, of which the clip keeps the inner half.
    for (reach, alpha) in WAVE_SHEEN {
        for edge in [&sig_top_pts, &sig_bot_pts] {
            body.push(Draw::stroke(
                polyline(edge.iter().copied(), false),
                make_paint(0.58, alpha),
                stroke(2.0 * reach, true),
            ));
        }
    }
    draws.push(Draw::clip_path(
        between(&sig_top_pts, &sig_bot_pts),
        FillRule::NonZero,
        body,
    ));

    // Layer 3: Crisp color-harmonized outer border — unbroken through every zero crossing,
    // anchoring the subtle inward sheen with zero double min-max borders.
    if has_rim {
        draws.push(Draw::stroke(
            rim_path,
            make_paint(0.42, (0.82 * rim_op).min(0.84)),
            stroke(1.0, true),
        ));
    }

    if let Some((reference, ref_duration)) = reference {
        let ref_rate = reference.len() as f32 / ref_duration.max(1e-5);
        let reference_at = |i: usize| f.value_at(Point::new(x(i), RULER))[0] * ref_rate;
        let mut ref_high = Vec::with_capacity(count + 1);
        let mut ref_low = Vec::with_capacity(count + 1);
        for i in 0..=count {
            let [min, max, ..] = column(reference, reference_at(i), reference_at(i + 1));
            ref_high.push(Point::new(x(i), y(max)));
            ref_low.push(Point::new(x(i), y(min)));
        }
        for contour in [ref_high, ref_low] {
            draws.push(Draw::stroke(
                polyline(contour, false),
                solid(t.ink1.with_alpha(0.32)),
                stroke(1.0, true),
            ));
        }
    }
}

fn axes(
    draws: &mut Vec<Draw>,
    p: &Plot,
    f: PlotFrame,
    t: &SignalPlotStyle,
    font_handle: Option<&DrawFont>,
) {
    const AXIS_LABEL_PX: f32 = 9.0;
    let font = &t.font;
    let grid = t.ink1.with_alpha(0.032);
    let major_tick = t.ink1.with_alpha(0.20);
    let medium_tick = t.ink1.with_alpha(0.11);
    let minor_tick = t.ink1.with_alpha(0.07);
    let edge = INSET + f.width();
    draws.push(line(
        Point::new(0.0, RULER),
        Point::new(f.size.w, RULER),
        t.ink1.with_alpha(0.085),
        1.0,
    ));
    let mut last_label_right = f32::NEG_INFINITY;
    let mut prev_tick_x: Option<f32> = None;
    for (at, text) in &p.x_ticks {
        let x = f.point([*at, 0.0]).x;
        if !(INSET - 1.0..=edge + 1.0).contains(&x) {
            continue;
        }
        if prev_tick_x.is_some_and(|px| (x - px).abs() < 5.0) {
            continue;
        }
        if let Some(px) = prev_tick_x
            && x - px >= 24.0
        {
            let mid_x = 0.5 * (px + x);
            draws.push(line(
                Point::new(mid_x, RULER - 3.5),
                Point::new(mid_x, RULER),
                minor_tick,
                0.85,
            ));
        }
        prev_tick_x = Some(x);

        let text_w = measure_plot_text(font, font_handle, text, AXIS_LABEL_PX);
        let w = text_w.ceil();
        let left = (x - w * 0.5)
            .round()
            .clamp(2.0, (f.size.w - w - 2.0).floor().max(2.0));
        let labeled = if text_w > 0.0 && left > last_label_right + 20.0 {
            draws.push(plot_text_in(
                GeoRect::new(left, 1.0, w, 14.0),
                text,
                AXIS_LABEL_PX,
                t.ink2,
                font_handle.cloned(),
                font.weight,
                DrawTextAlign::Center,
            ));
            last_label_right = left + w;
            true
        } else {
            false
        };

        if labeled {
            draws.push(line(
                Point::new(x, RULER - 8.5),
                Point::new(x, RULER),
                major_tick,
                1.0,
            ));
            draws.push(line(
                Point::new(x, RULER),
                Point::new(x, RULER + f.height()),
                grid,
                0.85,
            ));
        } else {
            draws.push(line(
                Point::new(x, RULER - 4.5),
                Point::new(x, RULER),
                medium_tick,
                0.9,
            ));
        }
    }
    for (at, text) in &p.y_ticks {
        let y = f.point([0.0, *at]).y;
        if !(RULER..=RULER + f.height()).contains(&y) {
            continue;
        }
        draws.push(line(Point::new(INSET, y), Point::new(edge, y), grid, 0.85));
        let text_w = measure_plot_text(font, font_handle, text, AXIS_LABEL_PX);
        if text_w > 0.0 {
            let y_max = (RULER + f.height() - 7.0).max(RULER + 6.5);
            let y = y.clamp(RULER + 6.5, y_max);
            let lx = INSET + KNOT + 11.0;
            let pill_y0 = (y - 6.5).round();
            let pill_h = 12.0;
            let pill_w = (text_w + 6.0).ceil();
            draws.push(Draw::fill(
                round_box_at(
                    Point::new(lx - 3.0, pill_y0),
                    Point::new(lx - 3.0 + pill_w, pill_y0 + pill_h),
                    3.0,
                ),
                solid(t.plot.with_alpha(0.76)),
            ));
            draws.push(plot_text_in(
                GeoRect::new(lx - 3.0, pill_y0, pill_w, pill_h),
                text,
                AXIS_LABEL_PX,
                t.ink2,
                font_handle.cloned(),
                font.weight,
                DrawTextAlign::Center,
            ));
        }
    }
}

/// Use pixel sampling within each segment and always include the knots.
/// The stroke itself is the tagged segment hit area.
pub fn signal_plot(id: &str, style: SignalPlotStyle, mut p: Plot) -> El {
    let ink = style.accent;
    let cursor = if p.marks.hot_knot.is_some() || p.marks.hot_segment.is_some() {
        Cursor::Grab
    } else {
        Cursor::Crosshair
    };
    let waveform = if matches!(p.signal, Some(PlotSignal::Wave { .. })) {
        p.signal.take()
    } else {
        None
    };
    let has_waveform = waveform.is_some();
    let head_pos = p.head;
    let view = p.view;
    let wave_opacity = if p.wave_opacity.is_finite() {
        p.wave_opacity.clamp(0.0, 1.0)
    } else {
        DEFAULT_WAVE_OPACITY
    };
    let wave_ramp = p.wave_ramp.take();
    let trail_alpha = if p.playhead_trail_alpha.is_finite() {
        p.playhead_trail_alpha.clamp(0.0, 1.0)
    } else {
        DEFAULT_PLAYHEAD_TRAIL_ALPHA
    };
    let trace_tip = p.tip.take();
    let trace_style = style.clone();
    let mut trace = canvas_sized(move |size| {
        let t = &trace_style;
        let f = PlotFrame::new(size, p.view);
        let mut draws = Vec::new();
        match &p.signal {
            Some(PlotSignal::Spectrum(values)) if values.len() > 1 => {
                let baseline = RULER + f.height();
                let edge: Vec<_> = values
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| f.point([i as f32 / (values.len() - 1) as f32, v]))
                    .collect();
                let fill = edge.iter().copied().chain([
                    Point::new(INSET + f.width(), baseline),
                    Point::new(INSET, baseline),
                ]);
                draws.push(Draw::fill(
                    polyline(fill, true),
                    solid(ink.with_alpha(0.14)),
                ));
                draws.push(Draw::stroke(
                    polyline(edge, false),
                    solid(ink.with_alpha(0.36)),
                    stroke(0.9, true),
                ));
            }
            Some(PlotSignal::Tones(tones)) => {
                for &[time, value] in tones {
                    let at = f.point([time, value]);
                    draws.push(line(f.point([time, 0.0]), at, ink.with_alpha(0.35), 1.0));
                    draws.push(Draw::fill(circle(at, 2.0), solid(ink.with_alpha(0.64))));
                }
            }
            _ => {}
        }
        let font_handle = t.font.draw_font();
        let symbols_handle = t.symbols.draw_font();
        axes(&mut draws, &p, f, t, font_handle.as_ref());
        if !has_waveform && let Some(head) = p.head {
            let hx = f.point([head, 0.5]).x;
            let start = (hx - 48.0).max(INSET);
            if hx > start && (INSET - 1.0..=INSET + f.width() + 1.0).contains(&hx) {
                draws.push(Draw::fill(
                    box_at(Point::new(start, RULER), Point::new(hx, RULER + f.height())),
                    linear(
                        Point::new(start, RULER),
                        Point::new(hx, RULER),
                        [
                            (0.0, ink.with_alpha(0.0)),
                            (1.0, ink.with_alpha(trail_alpha)),
                        ],
                    ),
                ));
            }
        }
        if let Some(base_v) = p.baseline {
            let base_y = f.point([0.0, base_v]).y;
            if (RULER..=RULER + f.height()).contains(&base_y) {
                draws.push(line(
                    Point::new(INSET, base_y),
                    Point::new(INSET + f.width(), base_y),
                    t.ink1.with_alpha(0.14),
                    0.9,
                ));
            }
        }
        let visible_time = p.view.time.map(|x| p.view.unwarp(x));
        let (t_lo, t_hi) = (
            visible_time[0].min(visible_time[1]),
            visible_time[0].max(visible_time[1]),
        );
        let (v_lo, v_hi) = (
            p.view.value[0].min(p.view.value[1]),
            p.view.value[0].max(p.view.value[1]),
        );
        for ghost in &p.ghost_curves {
            if ghost.len() < 2 {
                continue;
            }
            let mut ghost_path = Path::new();
            let mut started = false;
            for seg in ghost.windows(2) {
                let (a_pt, b_pt) = if seg[0][0] <= seg[1][0] {
                    (seg[0], seg[1])
                } else {
                    (seg[1], seg[0])
                };
                if b_pt[0] < t_lo || a_pt[0] > t_hi {
                    started = false;
                    continue;
                }
                let span = (b_pt[0] - a_pt[0]).max(1e-6);
                let lerp = |u: f32| {
                    (a_pt[1] + (b_pt[1] - a_pt[1]) * ((u - a_pt[0]) / span).clamp(0.0, 1.0))
                        .clamp(v_lo, v_hi)
                };
                let ca = a_pt[0].max(t_lo);
                let cb = b_pt[0].min(t_hi);
                let pa = f.point([ca, lerp(ca)]);
                let pb = f.point([cb, lerp(cb)]);
                if !started {
                    ghost_path.move_to(pa);
                    started = true;
                }
                if p.view.bend.abs() > 1e-3 && (pb.x - pa.x).abs() > 6.0 {
                    let sub = ((pb.x - pa.x).abs() / 6.0).ceil() as usize;
                    let w_ca = p.view.warp(ca);
                    let w_cb = p.view.warp(cb);
                    for s in 1..=sub {
                        let ut = p
                            .view
                            .unwarp(w_ca + (w_cb - w_ca) * (s as f32 / sub as f32));
                        ghost_path.line_to(f.point([ut, lerp(ut)]));
                    }
                } else {
                    ghost_path.line_to(pb);
                }
            }
            if started {
                draws.push(Draw::stroke(
                    ghost_path,
                    solid(t.ink2.mix(ink, 0.25).with_alpha(0.24)),
                    StrokeStyle {
                        dash: vec![4.0, 3.5],
                        ..stroke(1.15, true)
                    },
                ));
            }
        }
        // Extend free-floating endpoints horizontally to 0.0 and 1.0 so single-knot or
        // mid-timeline curves visibly hold flat before the first knot and after the last knot.
        let mut ext_pts: Vec<[f32; 2]> = Vec::with_capacity(p.points.len() + 2);
        if let Some(&first) = p.points.first()
            && first[0] > 1e-5
        {
            ext_pts.push([0.0, first[1]]);
        }
        ext_pts.extend_from_slice(&p.points);
        if let Some(&last) = p.points.last()
            && last[0] < 1.0 - 1e-5
        {
            ext_pts.push([1.0, last[1]]);
        }
        let mut curve_pts: Vec<Point> = Vec::new();
        for ends in ext_pts.windows(2) {
            let a = ends[0][0].max(visible_time[0]);
            let b = ends[1][0].min(visible_time[1]);
            if a >= b {
                continue;
            }
            let xa = p.view.warp(a);
            let xb = p.view.warp(b);
            let width = (f.point([b, 0.0]).x - f.point([a, 0.0]).x).abs();
            let steps = if width < 0.5 {
                1
            } else {
                (width * 1.5).ceil().max(8.0) as usize
            };
            let start_i = usize::from(!curve_pts.is_empty());
            for i in start_i..=steps {
                let time = match i {
                    0 => a,
                    _ if i == steps => b,
                    _ => p.view.unwarp(xa + (xb - xa) * i as f32 / steps as f32),
                };
                curve_pts.push(f.point([time, (p.evaluate)(time)]));
            }
        }
        if curve_pts.len() >= 2 {
            let base_v = p.baseline.unwrap_or(0.0);
            let top_y = RULER;
            let bot_y = RULER + f.height();
            let base_y = f.point([0.0, base_v]).y.clamp(top_y, bot_y);
            let mut c_min_y = base_y;
            let mut c_max_y = base_y;
            for pt in &curve_pts {
                let cy = pt.y.clamp(top_y, bot_y);
                c_min_y = c_min_y.min(cy);
                c_max_y = c_max_y.max(cy);
            }
            let span_top = c_min_y.min(base_y);
            let span_bot = c_max_y.max(base_y);
            if span_bot - span_top > 0.25 {
                let first_x = curve_pts[0].x;
                let last_x = curve_pts[curve_pts.len() - 1].x;
                let area = polyline(
                    curve_pts
                        .iter()
                        .copied()
                        .chain([Point::new(last_x, base_y), Point::new(first_x, base_y)]),
                    true,
                );
                let (peak_a, base_a) = if has_waveform && p.baseline.is_none() {
                    (0.13, 0.0)
                } else {
                    (0.26, 0.03)
                };
                let bf = ((base_y - span_top) / (span_bot - span_top)).clamp(0.0, 1.0);
                let stops = if bf <= 0.02 {
                    vec![(0.0, ink.with_alpha(base_a)), (1.0, ink.with_alpha(peak_a))]
                } else if bf >= 0.98 {
                    vec![(0.0, ink.with_alpha(peak_a)), (1.0, ink.with_alpha(base_a))]
                } else {
                    vec![
                        (0.0, ink.with_alpha(peak_a)),
                        (bf, ink.with_alpha(base_a)),
                        (1.0, ink.with_alpha(peak_a)),
                    ]
                };
                draws.push(Draw::fill(
                    area,
                    linear_vec(Point::new(0.0, span_top), Point::new(0.0, span_bot), stops),
                ));
            }
            let line_path = polyline(curve_pts, false);
            let lin = ink.to_linear_rgba();
            let lum = (0.2126 * lin.r + 0.7152 * lin.g + 0.0722 * lin.b).max(0.10);
            let glow_k = (0.35 / lum).clamp(0.55, 1.65);
            draws.push(Draw::stroke(
                line_path.clone(),
                solid(t.plot.with_alpha(0.68)),
                stroke(3.2, true),
            ));
            for (w, base_a) in [(6.0, 0.0045), (3.6, 0.0095), (2.2, 0.019)] {
                draws.push(Draw::stroke(
                    line_path.clone(),
                    solid(ink.with_alpha((base_a * glow_k).min(0.055))),
                    stroke(w, true),
                ));
            }
            draws.push(Draw::stroke(
                line_path,
                solid(t.ink1.mix(ink, 0.14).with_alpha(0.95)),
                stroke(1.55, true),
            ));
        }
        if let Some(head) = p.head {
            let at = f.point([head, (p.evaluate)(head)]);
            if (INSET - 1.0..=INSET + f.width() + 1.0).contains(&at.x) {
                draws.push(line(
                    Point::new(at.x, RULER),
                    Point::new(at.x, RULER + f.height()),
                    ink.with_alpha(0.72),
                    1.1,
                ));
            }
            if f.visible(at) {
                draws.push(Draw::fill(circle(at, 7.5), solid(ink.with_alpha(0.22))));
                draws.push(Draw::fill(circle(at, 3.6), solid(ink)));
                draws.push(Draw::fill(circle(at, 1.4), solid(t.ink1)));
            }
        }
        if let Some(at) = p.marks.hot_segment
            && f.visible(at)
        {
            draws.push(Draw::fill(circle(at, 6.2), solid(ink.with_alpha(0.22))));
            draws.push(Draw::fill(circle(at, 3.3), solid(ink)));
        }
        for (i, &point) in p.points.iter().enumerate() {
            let at = f.point(point);
            if !f.visible(at) {
                continue;
            }
            // Clamp rendered endpoint knot centers inside the plot bounds so x=0 / x=1 handles
            // and their stroke are never sliced in half, while keeping PlotFrame coord math exact.
            let x_pad = KNOT + 1.5;
            let draw_at = Point::new(at.x.clamp(x_pad, (size.w - x_pad).max(x_pad)), at.y);
            let badge = p
                .marks
                .locked
                .iter()
                .find(|(index, _)| *index == i)
                .map(|(_, ch)| *ch);
            let is_selected = p.marks.selected.contains(&i);
            let is_hot = p.marks.hot_knot == Some(i);
            let lit = is_selected || is_hot || badge.is_some();
            if is_hot {
                draws.push(Draw::fill(
                    circle(draw_at, KNOT + 4.0),
                    solid(ink.with_alpha(0.24)),
                ));
            }
            if is_selected {
                let sel_ring = circle(draw_at, KNOT + 3.6);
                draws.push(Draw::fill(sel_ring.clone(), solid(ink.with_alpha(0.12))));
                draws.push(Draw::stroke(
                    sel_ring,
                    solid(ink.with_alpha(0.92)),
                    stroke(1.45, true),
                ));
            }
            let dot = circle(draw_at, KNOT);
            draws.push(Draw::fill(
                dot.clone(),
                solid(if lit { ink } else { t.plot }),
            ));
            let rim_ink = if lit { t.ink1 } else { t.ink1.mix(ink, 0.25) };
            draws.push(Draw::stroke(dot, solid(rim_ink), stroke(1.85, true)));
            if let Some(ch) = badge {
                let center = Point::new(draw_at.x, (draw_at.y - 15.0).max(RULER + 8.0));
                draws.push(Draw::fill(circle(center, 8.0), solid(t.panel)));
                draws.push(Draw::stroke(
                    circle(center, 8.0),
                    solid(ink.with_alpha(0.32)),
                    stroke(0.9, true),
                ));
                let is_phase = matches!(ch, 'Φ' | 'φ' | 'Ø' | 'ø' | 'P' | 'p');
                let has_glyph = !is_phase
                    && !ch.is_whitespace()
                    && t.symbols
                        .face
                        .as_deref()
                        .and_then(|face| face.glyph_index(ch))
                        .is_some();
                if has_glyph {
                    const BADGE_PX: f32 = 12.0;
                    let mut buf = [0u8; 4];
                    let sym = ch.encode_utf8(&mut buf);
                    let glyph_w =
                        measure_plot_text(&t.symbols, symbols_handle.as_ref(), sym, BADGE_PX);
                    let box_w = 16.0_f32.max(glyph_w.ceil());
                    draws.push(plot_text_in(
                        GeoRect::new(center.x - box_w * 0.5, center.y - 8.0, box_w, 16.0),
                        sym,
                        BADGE_PX,
                        ink,
                        symbols_handle.clone(),
                        t.symbols.weight,
                        DrawTextAlign::Center,
                    ));
                } else {
                    draws.push(Draw::stroke(
                        circle(center, 3.6),
                        solid(ink),
                        stroke(1.3, true),
                    ));
                    draws.push(line(
                        Point::new(center.x - 3.3, center.y + 3.3),
                        Point::new(center.x + 3.3, center.y - 3.3),
                        ink,
                        1.3,
                    ));
                }
            }
        }
        if let Some((a, b)) = p.marks.marquee {
            let path = box_at(a, b);
            draws.push(Draw::fill(path.clone(), solid(ink.with_alpha(0.13))));
            draws.push(Draw::stroke(
                path,
                solid(ink.with_alpha(0.7)),
                stroke(1.0, true),
            ));
        }
        if let Some((at, text)) = &p.marks.readout_at {
            let clamped = Point::new(
                at.x.clamp(INSET, INSET + f.width()),
                at.y.clamp(RULER, RULER + f.height()),
            );
            draw_readout_pill(
                &mut draws,
                t,
                font_handle.as_ref(),
                size,
                clamped,
                27.0,
                text,
            );
        } else if let Some((index, label)) = &p.marks.label
            && let Some(&knot) = p.points.get(*index)
        {
            let at = f.point(knot);
            if f.visible(at) {
                let lift = if p.marks.locked.iter().any(|(i, _)| i == index) {
                    43.0
                } else {
                    29.0
                };
                draw_readout_pill(&mut draws, t, font_handle.as_ref(), size, at, lift, label);
            }
        }
        draws
            .iter()
            .map(|d| d.transform(1.0, 1.0, size.x, size.y))
            .collect()
    })
    .id(id)
    .cursor(cursor)
    .capture_buttons(Buttons::ALL)
    .control(A11y::new("Signal plot", "group"))
    .full();
    if let Some(tip) = trace_tip {
        trace = trace.tip(tip);
    }
    let panel = (style.corner, style.plot, style.border, style.border_width);
    let children = match waveform {
        Some(PlotSignal::Wave {
            samples,
            side,
            duration,
            reference,
        }) => {
            // The closure retains both sample buffers while the cache holds this key.
            let key = CanvasKey::new(0x534947504c4f5432)
                .u64(Arc::as_ptr(&samples) as usize as u64)
                .u64(side.as_ref().map_or(0, |s| Arc::as_ptr(s) as usize as u64))
                .u64(
                    reference
                        .as_ref()
                        .map_or(0, |(s, _)| Arc::as_ptr(s) as usize as u64),
                )
                .opt_f32(reference.as_ref().map(|(_, seconds)| *seconds))
                .color(ink)
                .color(style.ink1)
                .color(style.plot)
                .f32(duration)
                .f32(view.bend)
                .f32(view.value_bend)
                .f32(wave_opacity);
            let key = match &wave_ramp {
                Some(ramp) => ramp
                    .iter()
                    .fold(key.u64(2).u64(ramp.len() as u64), |acc, &c| acc.color(c)),
                None => match style.wave_stops {
                    Some([c0, c1, c2]) => key.u64(1).color(c0).color(c1).color(c2),
                    None => key.u64(0),
                },
            };
            let key = view
                .time
                .into_iter()
                .chain(view.value)
                .fold(key, CanvasKey::f32)
                .finish();
            let waveform = canvas_keyed(key, move |size| {
                let mut draws = Vec::new();
                let f = PlotFrame::new(size, view);
                wave(
                    &mut draws,
                    f,
                    &style,
                    samples.as_slice(),
                    side.as_deref().map(Vec::as_slice),
                    duration,
                    reference
                        .as_ref()
                        .map(|(samples, duration)| (samples.as_slice(), *duration)),
                    wave_opacity,
                    wave_ramp.as_deref(),
                );
                draws
            })
            .id(format!("{id}::waveform"))
            .full()
            .pass_through();
            if let Some(head) = head_pos {
                let comet = canvas_sized(move |size| {
                    let f = PlotFrame::new(size, view);
                    let hx = f.point([head, 0.5]).x;
                    let start = (hx - 48.0).max(INSET);
                    if hx > start && (INSET - 1.0..=INSET + f.width() + 1.0).contains(&hx) {
                        vec![
                            Draw::fill(
                                box_at(
                                    Point::new(start, RULER),
                                    Point::new(hx, RULER + f.height()),
                                ),
                                linear(
                                    Point::new(start, RULER),
                                    Point::new(hx, RULER),
                                    [
                                        (0.0, ink.with_alpha(0.0)),
                                        (1.0, ink.with_alpha(trail_alpha)),
                                    ],
                                ),
                            )
                            .transform(1.0, 1.0, size.x, size.y),
                        ]
                    } else {
                        Vec::new()
                    }
                })
                .id(format!("{id}::comet"))
                .full()
                .pass_through();
                vec![waveform, comet, trace]
            } else {
                vec![waveform, trace]
            }
        }
        _ => vec![trace],
    };
    stack(children)
        .radius(panel.0)
        .fill(panel.1)
        .stroke(panel.2, panel.3)
        .clip()
        .w(Len::Fill)
        .flex(1.0)
}

/// The outline of `spans` with a left-to-right gradient and an optional playhead.
pub fn waveform_thumbnail(
    id: &str,
    spans: Arc<[Span]>,
    playhead: Option<f32>,
    colors: (Color, Color, Color, Color),
    peak: Option<f32>,
) -> El {
    let seed = CanvasKey::new(0x736967706c6f7432)
        .color(colors.0)
        .color(colors.1)
        .color(colors.2)
        .color(colors.3)
        .opt_f32(playhead)
        .opt_f32(peak);
    let key = spans
        .iter()
        .flat_map(|span| &span[..2])
        .fold(seed.u64(spans.len() as u64), |k, &v| k.f32(v));
    canvas_keyed(key.finish(), move |size| {
        if spans.is_empty() {
            return Vec::new();
        }
        let middle = size.h * 0.5;
        let n = (spans.len() - 1).max(1) as f32;
        let peak = peak.unwrap_or_else(|| loudest(&spans).max(0.08));
        let point = |(i, pair): (usize, &Span), side: usize| {
            let x = if pair[side].is_nan() { 0.0 } else { pair[side] };
            let h = middle - x / peak * middle * 0.90;
            Point::new(
                i as f32 * size.w / n,
                if side == 1 {
                    h.min(middle - 0.35)
                } else {
                    h.max(middle + 0.35)
                },
            )
        };
        let upper = spans.iter().enumerate().map(|p| point(p, 1));
        let lower = spans.iter().enumerate().rev().map(|p| point(p, 0));
        let mut draws = vec![Draw::fill(
            polyline(upper.chain(lower), true),
            linear(
                Point::new(0.0, middle),
                Point::new(size.w, middle),
                [(0.0, colors.0), (0.50, colors.1), (1.0, colors.2)],
            ),
        )];
        if let Some(at) = playhead {
            let x = at.clamp(0.0, 1.0) * size.w;
            let start = (x - 24.0).max(0.0);
            draws.push(Draw::fill(
                box_at(Point::new(start, 0.0), Point::new(x, size.h)),
                linear(
                    Point::new(start, 0.0),
                    Point::new(x, 0.0),
                    [
                        (0.0, colors.3.with_alpha(0.0)),
                        (1.0, colors.3.with_alpha(0.18)),
                    ],
                ),
            ));
            draws.push(line(
                Point::new(x, 0.0),
                Point::new(x, size.h),
                colors.3,
                1.15,
            ));
        }
        draws
    })
    .id(id)
}

/// One marker on an interactive [`keyframe_strip`] timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyframePin {
    /// Normalized time position (`0.0..=1.0`).
    pub at: f32,
    /// Whether this keyframe is currently selected for editing.
    pub active: bool,
    /// Normalized energy hint (`0.0..=1.0`) shown as a vertical luminance bar behind the pin.
    pub energy: f32,
    /// Inter-keyframe morph curvature (`-1.0..=1.0`) toward the next keyframe.
    pub bend: f32,
}

/// Maps a local pointer `x` coordinate inside a [`keyframe_strip`] `rect` back to `(unwarped_time, hit_pin_index)`.
#[must_use]
pub fn keyframe_hit_x(
    rect: Rect,
    view: PlotView,
    local_x: f32,
    pins: &[KeyframePin],
    radius_px: f32,
) -> (f32, Option<usize>) {
    let f = PlotFrame::new(rect, view);
    let unwarped_time = f.value_at(Point::new(local_x, RULER))[0];
    let mut best: Option<(usize, f32)> = None;
    for (i, pin) in pins.iter().enumerate() {
        let px = f.point([pin.at.clamp(0.0, 1.0), 0.0]).x;
        let dist = (px - local_x).abs();
        if dist <= radius_px
            && best.is_none_or(|(bi, bd)| {
                dist < bd - 0.25 || ((dist - bd).abs() <= 0.25 && pin.active && !pins[bi].active)
            })
        {
            best = Some((i, dist));
        }
    }
    (unwarped_time, best.map(|(i, _)| i))
}

/// Returns `Some(i)` when `local_x` lies strictly between pin `i` and pin `i + 1`
/// outside `radius_px` of every pin on the [`keyframe_strip`].
#[must_use]
pub fn keyframe_segment_at(
    rect: Rect,
    view: PlotView,
    pins: &[KeyframePin],
    local_x: f32,
    radius_px: f32,
) -> Option<usize> {
    if pins.len() < 2
        || keyframe_hit_x(rect, view, local_x, pins, radius_px)
            .1
            .is_some()
    {
        return None;
    }
    let f = PlotFrame::new(rect, view);
    for (i, pair) in pins.windows(2).enumerate() {
        let xa = f.point([pair[0].at.clamp(0.0, 1.0), 0.0]).x;
        let xb = f.point([pair[1].at.clamp(0.0, 1.0), 0.0]).x;
        if local_x > xa + radius_px && local_x < xb - radius_px {
            return Some(i);
        }
    }
    None
}

/// Interactive timeline keyframe strip aligned pixel-for-pixel with [`PlotFrame`] time coordinates.
pub fn keyframe_strip(
    id: &str,
    style: SignalPlotStyle,
    view: PlotView,
    pins: Arc<[KeyframePin]>,
    playhead: Option<f32>,
    hot: Option<usize>,
) -> El {
    let cursor = if hot.is_some() {
        Cursor::Grab
    } else {
        Cursor::Pointer
    };
    let panel = (style.corner, style.plot, style.border, style.border_width);
    let seed = CanvasKey::new(0x4b465f5354524951)
        .color(style.plot)
        .color(style.panel)
        .color(style.ink1)
        .color(style.ink2)
        .color(style.accent)
        .f32(view.bend)
        .f32(view.time[0])
        .f32(view.time[1])
        .opt_f32(playhead)
        .u64(hot.map_or(u64::MAX, |i| i as u64))
        .u64(pins.len() as u64);
    let key = pins
        .iter()
        .fold(seed, |k, pin| {
            k.f32(pin.at).bool(pin.active).f32(pin.energy).f32(pin.bend)
        })
        .finish();
    let canvas = canvas_keyed(key, move |size| {
        let mut draws = Vec::new();
        let f = PlotFrame::new(size, view);
        let cy = size.h * 0.5;
        let x0 = INSET;
        let x1 = INSET + f.width();

        draws.push(line(
            Point::new(0.0, 0.5),
            Point::new(size.w, 0.5),
            style.ink1.with_alpha(0.075),
            1.0,
        ));

        for step in 0..=20 {
            let t = step as f32 * 0.05;
            let tx = f.point([t, 0.0]).x;
            if !(x0 - 0.5..=x1 + 0.5).contains(&tx) {
                continue;
            }
            let major = step % 5 == 0;
            let half = if major { 5.5 } else { 3.2 };
            let alpha = if major { 0.11 } else { 0.05 };
            draws.push(line(
                Point::new(tx, cy - half),
                Point::new(tx, cy + half),
                style.ink1.with_alpha(alpha),
                0.75,
            ));
        }
        draws.push(line(
            Point::new(x0, cy),
            Point::new(x1, cy),
            style.ink1.with_alpha(0.13),
            1.0,
        ));

        for pair in pins.windows(2) {
            let xa = f.point([pair[0].at.clamp(0.0, 1.0), 0.0]).x.clamp(x0, x1);
            let xb = f.point([pair[1].at.clamp(0.0, 1.0), 0.0]).x.clamp(x0, x1);
            if xb > xa + 0.5 {
                let bend = if pair[0].bend.is_finite() {
                    pair[0].bend.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let seg_alpha = if pair[0].active || pair[1].active {
                    0.48
                } else if bend.abs() > 1e-3 {
                    0.34
                } else {
                    0.20
                };
                if bend.abs() <= 1e-3 {
                    draws.push(line(
                        Point::new(xa, cy),
                        Point::new(xb, cy),
                        style.accent.with_alpha(seg_alpha),
                        1.6,
                    ));
                } else {
                    let max_bow = (cy - 4.5).max(2.0);
                    let amp = bend * max_bow;
                    let pts = (0..=16).map(|step| {
                        let u = step as f32 / 16.0;
                        let x = xa + (xb - xa) * u;
                        let y = cy - amp * (std::f32::consts::PI * u).sin();
                        Point::new(x, y)
                    });
                    draws.push(Draw::stroke(
                        polyline(pts, false),
                        solid(style.accent.with_alpha(seg_alpha)),
                        stroke(1.75, true),
                    ));
                }
            }
        }

        if let Some(head) = playhead {
            let hx = f.point([head.clamp(0.0, 1.0), 0.0]).x;
            if (x0 - 1.0..=x1 + 1.0).contains(&hx) {
                let start = (hx - 24.0).max(x0);
                draws.push(Draw::fill(
                    box_at(Point::new(start, 0.0), Point::new(hx, size.h)),
                    linear(
                        Point::new(start, 0.0),
                        Point::new(hx, 0.0),
                        [
                            (0.0, style.accent.with_alpha(0.0)),
                            (1.0, style.accent.with_alpha(0.16)),
                        ],
                    ),
                ));
                draws.push(line(
                    Point::new(hx, 1.0),
                    Point::new(hx, (size.h - 1.0).max(1.0)),
                    style.accent.with_alpha(0.78),
                    1.15,
                ));
            }
        }

        for (i, pin) in pins.iter().enumerate() {
            let px = f.point([pin.at.clamp(0.0, 1.0), 0.0]).x;
            if !(x0 - 6.0..=x1 + 6.0).contains(&px) {
                continue;
            }
            let is_hot = hot == Some(i);
            let energy = pin.energy.clamp(0.0, 1.0);
            let bar_half = 3.0 + energy * (cy - 4.0).max(1.0);
            draws.push(line(
                Point::new(px, cy - bar_half),
                Point::new(px, cy + bar_half),
                style.accent.with_alpha(0.16 + 0.34 * energy),
                if pin.active { 2.6 } else { 1.8 },
            ));

            let center = Point::new(px, cy);
            if pin.active || is_hot {
                draws.push(Draw::fill(
                    circle(center, 8.0),
                    solid(style.accent.with_alpha(0.22)),
                ));
            }
            if pin.active {
                draws.push(Draw::fill(
                    diamond(center, 8.2, 8.2),
                    solid(style.accent.with_alpha(0.16)),
                ));
                draws.push(Draw::stroke(
                    diamond(center, 7.6, 7.6),
                    solid(style.accent.with_alpha(0.86)),
                    stroke(1.2, true),
                ));
            } else if is_hot {
                draws.push(Draw::stroke(
                    diamond(center, 6.8, 6.8),
                    solid(style.accent.with_alpha(0.56)),
                    stroke(1.05, true),
                ));
            }

            let r = if pin.active {
                5.0
            } else if is_hot {
                4.7
            } else {
                4.1
            };
            let fill_ink = if pin.active {
                style.accent
            } else if is_hot {
                style.accent.mix(style.panel, 0.35)
            } else {
                style.panel.mix(style.accent, 0.18 + 0.36 * energy)
            };
            let marker = diamond(center, r, r);
            draws.push(Draw::fill(marker.clone(), solid(fill_ink)));
            draws.push(Draw::stroke(
                marker,
                solid(if pin.active || is_hot {
                    style.ink1
                } else {
                    style.ink1.with_alpha(0.78)
                }),
                stroke(1.35, true),
            ));
        }

        draws
    })
    .full()
    .pass_through();

    stack(vec![canvas])
        .radius(panel.0)
        .fill(panel.1)
        .stroke(panel.2, panel.3)
        .clip()
        .cursor(cursor)
        .w(Len::Fill)
        .h(KEYFRAME_STRIP_H)
        .fixed()
        .id(id)
}
