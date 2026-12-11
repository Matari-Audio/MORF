//! Zoomable signal plots and signed waveform thumbnails. Plot coordinates are also usable for input.

use std::fmt;
use std::sync::Arc;

use morf::geometry::Point;
use morf::prelude::{
    CanvasKey, Color, ColorStop, Cursor, Draw, El, Font, Gradient, Len, Paint, Path, Rect,
    canvas_keyed, canvas_sized, stack,
};
use morf_kit::paint::{fill_at, outline, solid, stroke};

/// Theme and typography of a signal plot. The caller supplies the editor's colors and faces.
#[derive(Clone, Debug)]
pub struct SignalPlotStyle {
    pub plot: Color,
    pub panel: Color,
    pub ink1: Color,
    pub ink2: Color,
    pub accent: Color,
    pub font: Font,
    pub symbols: Font,
    pub corner: f32,
    pub border: Color,
    pub border_width: f32,
}

pub const RULER: f32 = 24.0;
const INSET: f32 = 10.0;
const KNOT: f32 = 4.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlotView {
    pub bend: f32,
    pub time: [f32; 2],
    pub value: [f32; 2],
}

impl Default for PlotView {
    fn default() -> Self {
        Self {
            bend: 0.0,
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
        (self.size.h - RULER - INSET).max(1.0)
    }

    pub fn point(self, [t, v]: [f32; 2]) -> Point {
        let [a, b] = self.view.time;
        let [lo, hi] = self.view.value;
        Point::new(
            INSET + ((self.view.warp(t) - a) / (b - a)) * self.width(),
            RULER + ((hi - v) / (hi - lo)) * self.height(),
        )
    }

    pub fn value_at(self, p: Point) -> [f32; 2] {
        let [a, b] = self.view.time;
        let [lo, hi] = self.view.value;
        let x = (p.x - INSET) / self.width();
        let y = (p.y - RULER) / self.height();
        [
            self.view.unwarp((a + x * (b - a)).clamp(0.0, 1.0)),
            (hi - y * (hi - lo)).clamp(0.0, 1.0),
        ]
    }

    fn visible(self, p: Point) -> bool {
        (INSET - 1.0..=INSET + self.width() + 1.0).contains(&p.x)
            && (RULER - 1.0..=RULER + self.height() + 1.0).contains(&p.y)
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
}

impl fmt::Debug for Plot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plot")
            .field("view", &self.view)
            .field("knots", &self.points.len())
            .field("head", &self.head)
            .finish_non_exhaustive()
    }
}

pub fn box_at(a: Point, b: Point) -> Path {
    polyline([a, Point::new(b.x, a.y), b, Point::new(a.x, b.y)], true)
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

fn line(a: Point, b: Point, ink: Color, width: f32) -> Draw {
    Draw::stroke(polyline([a, b], false), solid(ink), stroke(width, true))
}

/// The old waveform envelope reads both edges and any samples between them.
/// Zooming in past one sample per pixel reveals the signed signal itself.
fn bounds(samples: &[f32], from: f32, to: f32) -> (f32, f32) {
    let n = samples.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    let sample = |x: f32| {
        let i = x.floor() as usize;
        let a = samples.get(i).copied().unwrap_or(0.0);
        let b = samples.get(i + 1).copied().unwrap_or(0.0);
        a + x.fract() * (b - a)
    };
    let (a, b) = (sample(from), sample(to));
    let range = ((from.floor() as usize + 1).min(n))..((to.ceil() as usize).min(n));
    samples
        .get(range)
        .unwrap_or_default()
        .iter()
        .fold((a.min(b), a.max(b)), |(lo, hi), &v| (lo.min(v), hi.max(v)))
}

fn wave(
    draws: &mut Vec<Draw>,
    f: PlotFrame,
    t: &SignalPlotStyle,
    samples: &[f32],
    side: Option<&[f32]>,
    duration: f32,
    reference: Option<(&[f32], f32)>,
) {
    if samples.is_empty() {
        return;
    }
    let ink = t.accent;
    let peak = reference
        .map_or(samples, |(samples, _)| samples)
        .iter()
        .fold(1.0_f32, |a, v| a.max(v.abs()));

    let count = (f.width() * 2.0).ceil() as usize;
    let x = |i| INSET + i as f32 / count as f32 * f.width();
    let at = |i| f.value_at(Point::new(x(i), RULER))[0] * samples.len() as f32 / duration.max(1e-5);
    let mut high = Vec::with_capacity(count + 1);
    let mut low = Vec::with_capacity(count + 1);
    let mut upper = Vec::with_capacity(count + 1);
    let mut lower = Vec::with_capacity(count + 1);
    let mut halo_top = Vec::new();
    let mut halo_bottom = Vec::new();
    let y = |v: f32| f.point([0.0, 0.5 + 0.46 * v / peak]).y;
    let center = y(0.0);
    if let Some((reference, duration)) = reference {
        let rate = reference.len() as f32 / duration.max(1e-5);
        let reference_at = |i| f.value_at(Point::new(x(i), RULER))[0] * rate;
        let mut high = Vec::with_capacity(count + 1);
        let mut low = Vec::with_capacity(count + 1);
        for i in 0..=count {
            let (min, max) = bounds(reference, reference_at(i), reference_at(i + 1));
            high.push(Point::new(x(i), y(max)));
            low.push(Point::new(x(i), y(min)));
        }
        for outline in [high, low] {
            draws.push(Draw::stroke(
                polyline(outline, false),
                solid(t.ink1.with_alpha(0.035)),
                stroke(0.75, true),
            ));
        }
    }
    for i in 0..=count {
        let (a, b) = (at(i), at(i + 1));
        let (min, max) = bounds(samples, a, b);
        let x = x(i);
        high.push(Point::new(x, y(max)));
        low.push(Point::new(x, y(min)));
        upper.push(Point::new(x, y(max).min(center)));
        lower.push(Point::new(x, y(min).max(center)));
        if let Some(side) = side {
            let (lo, hi) = bounds(side, a, b);
            let spread = (-lo).max(hi);
            halo_top.push(Point::new(x, y((max + spread).min(peak))));
            halo_bottom.push(Point::new(x, y((min - spread).max(-peak))));
        }
    }
    if side.is_some() {
        let halo = polyline(
            halo_top.into_iter().chain(halo_bottom.into_iter().rev()),
            true,
        );
        draws.push(Draw::fill(halo, solid(ink.with_alpha(0.21))));
    }
    let shape = polyline(upper.into_iter().chain(lower.into_iter().rev()), true);
    draws.push(Draw::fill(shape.clone(), solid(ink.with_alpha(0.87))));
    draws.push(Draw::fill(
        shape,
        linear(
            Point::new(0.0, RULER),
            Point::new(0.0, RULER + f.height()),
            [
                (0.0, t.plot.with_alpha(0.0)),
                (0.5, t.plot.with_alpha(0.85)),
                (1.0, t.plot.with_alpha(0.0)),
            ],
        ),
    ));
    draws.push(Draw::stroke(
        polyline(high, false),
        solid(t.ink1.with_alpha(0.83)),
        stroke(1.0, true),
    ));
    draws.push(Draw::stroke(
        polyline(low, false),
        solid(t.ink1.with_alpha(0.70)),
        stroke(0.8, true),
    ));
}

fn axes(draws: &mut Vec<Draw>, p: &Plot, f: PlotFrame, t: &SignalPlotStyle) {
    let font = &t.font;
    let rule = t.ink1.with_alpha(0.045);
    let grid = t.ink1.with_alpha(0.007);
    let edge = INSET + f.width();
    draws.push(line(
        Point::new(0.0, RULER),
        Point::new(f.size.w, RULER),
        rule,
        0.7,
    ));
    let mut last = -25.0;
    for (at, text) in &p.x_ticks {
        let x = f.point([*at, 0.0]).x;
        if !(INSET - 1.0..=edge + 1.0).contains(&x) || x - last < 7.0 {
            continue;
        }
        draws.push(line(
            Point::new(x, RULER - 4.0),
            Point::new(x, RULER),
            rule,
            0.75,
        ));
        if let Some((path, b)) = outline(font, text, 9.0)
            && x - b.w * 0.5 > last + 22.0
        {
            let left = (x - b.w * 0.5).clamp(2.0, (f.size.w - b.w - 2.0).max(2.0));
            draws.push(fill_at(&path, left, 12.5, t.ink2));
            last = left + b.w;
            draws.push(line(
                Point::new(x, RULER),
                Point::new(x, RULER + f.height()),
                grid,
                0.75,
            ));
        }
    }
    for (at, text) in &p.y_ticks {
        let y = f.point([0.0, *at]).y;
        if !(RULER..=RULER + f.height()).contains(&y) {
            continue;
        }
        draws.push(line(Point::new(INSET, y), Point::new(edge, y), grid, 0.75));
        if let Some((path, b)) = outline(font, text, 9.0) {
            let y = y.clamp(RULER + 5.0, RULER + f.height() + 1.0);
            draws.push(Draw::fill(
                box_at(Point::new(2.0, y - 6.0), Point::new(b.w + 8.0, y + 5.0)),
                solid(t.plot.with_alpha(0.78)),
            ));
            draws.push(fill_at(&path, 4.0, y + 2.0, t.ink2));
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
    let view = p.view;
    let trace_style = style.clone();
    let trace = canvas_sized(move |size| {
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
        axes(&mut draws, &p, f, t);
        let visible_time = p.view.time.map(|x| p.view.unwarp(x));
        let mut line_path = Path::new();
        let mut first = true;
        for ends in p.points.windows(2) {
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
            let trace = (0..=steps).map(|i| {
                let time = match i {
                    0 => a,
                    _ if i == steps => b,
                    _ => p.view.unwarp(xa + (xb - xa) * i as f32 / steps as f32),
                };
                f.point([time, (p.evaluate)(time)])
            });
            for point in trace {
                if first {
                    line_path.move_to(point);
                    first = false;
                } else {
                    line_path.line_to(point);
                }
            }
        }
        if !first {
            draws.push(Draw::stroke(
                line_path.clone(),
                solid(t.plot.with_alpha(0.66)),
                stroke(3.5, true),
            ));
            draws.push(Draw::stroke(line_path, solid(t.ink1), stroke(1.45, true)));
        }
        if let Some(head) = p.head {
            let at = f.point([head, (p.evaluate)(head)]);
            if f.visible(at) {
                let start = (at.x - 48.0).max(0.0);
                draws.push(Draw::fill(
                    box_at(
                        Point::new(start, RULER),
                        Point::new(at.x, RULER + f.height()),
                    ),
                    linear(
                        Point::new(start, RULER),
                        at,
                        [(0.0, ink.with_alpha(0.0)), (1.0, ink.with_alpha(0.14))],
                    ),
                ));
                draws.push(line(
                    Point::new(at.x, RULER),
                    Point::new(at.x, RULER + f.height()),
                    ink.with_alpha(0.45),
                    0.85,
                ));
                draws.push(Draw::fill(circle(at, 3.0), solid(ink)));
            }
        }
        if let Some(at) = p.marks.hot_segment
            && f.visible(at)
        {
            draws.push(Draw::fill(circle(at, 3.0), solid(ink)));
        }
        for (i, &point) in p.points.iter().enumerate() {
            let at = f.point(point);
            if !f.visible(at) {
                continue;
            }
            let badge = p
                .marks
                .locked
                .iter()
                .find(|(index, _)| *index == i)
                .map(|(_, ch)| *ch);
            let lit =
                p.marks.selected.contains(&i) || p.marks.hot_knot == Some(i) || badge.is_some();
            if p.marks.selected.contains(&i) {
                draws.push(Draw::stroke(
                    circle(at, KNOT + 3.0),
                    solid(ink.with_alpha(0.75)),
                    stroke(1.1, true),
                ));
            }
            let dot = circle(at, KNOT);
            draws.push(Draw::fill(
                dot.clone(),
                solid(if lit { ink } else { t.plot }),
            ));
            draws.push(Draw::stroke(dot, solid(t.ink1), stroke(1.6, true)));
            if let Some(ch) = badge
                && let Some((path, bounds)) = outline(&t.symbols, &ch.to_string(), 12.0)
            {
                let center = Point::new(at.x, (at.y - 15.0).max(RULER + 8.0));
                draws.push(Draw::fill(circle(center, 8.0), solid(t.panel)));
                draws.push(fill_at(
                    &path,
                    center.x - bounds.x - bounds.w * 0.5,
                    center.y - bounds.y - bounds.h * 0.5,
                    ink,
                ));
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
        if let Some((index, label)) = &p.marks.label
            && let Some(&knot) = p.points.get(*index)
            && let Some((path, b)) = outline(&t.font, label, 11.0)
        {
            let at = f.point(knot);
            if f.visible(at) {
                let w = b.w + 12.0;
                let x = (at.x - w / 2.0).clamp(1.0, (size.w - w - 1.0).max(1.0));
                let lift = if p.marks.locked.iter().any(|(i, _)| i == index) {
                    43.0
                } else {
                    29.0
                };
                let y = (at.y - lift).max(RULER + 3.0);
                let bg = box_at(Point::new(x, y), Point::new(x + w, y + 19.0));
                draws.push(Draw::fill(bg.clone(), solid(t.panel)));
                draws.push(Draw::stroke(
                    bg,
                    solid(ink.with_alpha(0.34)),
                    stroke(1.0, true),
                ));
                draws.push(fill_at(&path, x + 6.0, y + 13.0, t.ink1));
            }
        }
        draws
            .iter()
            .map(|d| d.transform(1.0, 1.0, size.x, size.y))
            .collect()
    })
    .id(id)
    .cursor(cursor)
    .focusable()
    .full();
    let panel = (style.corner, style.plot, style.border, style.border_width);
    let children = match waveform {
        Some(PlotSignal::Wave {
            samples,
            side,
            duration,
            reference,
        }) => {
            // The closure retains both sample buffers while the cache holds this key.
            let key = CanvasKey::new(0x534947504c4f5431)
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
                .f32(view.bend);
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
                );
                draws
            })
            .full()
            .pass_through();
            vec![waveform, trace]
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

/// Minimum and maximum for each signed waveform bucket, shared by the strip and cards.
pub fn waveform_buckets(samples: &[f32], count: usize) -> Arc<[[f32; 2]]> {
    if samples.is_empty() {
        return Arc::from([]);
    }
    (0..count)
        .map(|i| {
            let a = i * samples.len() / count;
            let b = ((i + 1) * samples.len() / count)
                .max(a + 1)
                .min(samples.len());
            samples[a..b]
                .iter()
                .fold([0.0_f32, 0.0_f32], |[lo, hi], &v| [lo.min(v), hi.max(v)])
        })
        .collect()
}

/// Signed min/max buckets with a left-to-right gradient and an optional playhead.
pub fn waveform_thumbnail(
    id: &str,
    buckets: Arc<[[f32; 2]]>,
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
    let key = buckets
        .iter()
        .flatten()
        .fold(seed.u64(buckets.len() as u64), |k, &v| k.f32(v));
    canvas_keyed(key.finish(), move |size| {
        if buckets.is_empty() {
            return Vec::new();
        }
        let middle = size.h * 0.5;
        let n = (buckets.len() - 1).max(1) as f32;
        let peak = peak.unwrap_or_else(|| {
            buckets
                .iter()
                .flatten()
                .fold(0.08_f32, |p, v| p.max(v.abs()))
        });
        let point = |(i, pair): (usize, &[f32; 2]), side: usize| {
            let h = middle - pair[side] / peak * middle * 0.90;
            Point::new(
                i as f32 * size.w / n,
                if side == 1 {
                    h.min(middle - 0.35)
                } else {
                    h.max(middle + 0.35)
                },
            )
        };
        let upper = buckets.iter().enumerate().map(|p| point(p, 1));
        let lower = buckets.iter().enumerate().rev().map(|p| point(p, 0));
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

#[cfg(test)]
mod tests {
    use super::bounds;

    #[test]
    fn waveform_column_at_edit_end_keeps_the_interpolated_value_with_a_tail() {
        let samples = [0.0, 0.2, -0.7, 0.4, 0.0];
        assert_eq!(bounds(&samples, 2.0, 2.0), (-0.7, -0.7));
        assert_eq!(bounds(&samples, 1.0, 3.0), (-0.7, 0.4));
    }
}
