#![forbid(unsafe_code)]
//! Zoomable signal plots and signed waveform thumbnails. Plot coordinates are also usable for input.

use std::any::TypeId;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Weak};

use morf::geometry::{Point, Rect as GeoRect};
use morf::prelude::{
    A11y, Align, Buttons, Color, Cursor, El, Font, Len, Padding, Rect, block, stack,
};
use morf::raw::{
    CanvasKey, ColorStop, Draw, Gradient, Paint, Path, StrokeStyle, canvas_keyed, canvas_sized,
};
use morf::{DrawFont, DrawText, DrawTextAlign};
use morf_kit::paint::{solid, stroke};

use crate::scope::{Span, peak as loudest};
use crate::signal_scope::{Glow, Line, Look, SignalScope, SignalScopeParts};
use crate::trace::{PAD, Sound, Trace, View};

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
/// Minimum fallback height for [`signal_plot`] when placed inside an unbounded vertical scroll
/// container without an explicit `.h(...)` or `.min_h(...)`.
pub const DEFAULT_MIN_HEIGHT: f32 = 120.0;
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
        if points.len() < 2
            || !radius.is_finite()
            || radius <= 0.0
            || !target.x.is_finite()
            || !target.y.is_finite()
        {
            return None;
        }
        let mut best: Option<morf_kit::CurveHit> = None;
        for (j, seg) in points.windows(2).enumerate() {
            let ([t0, v0], [t1, v1]) = (seg[0], seg[1]);
            if !t0.is_finite() || !t1.is_finite() || !v0.is_finite() || !v1.is_finite() || t1 <= t0
            {
                continue;
            }
            let pa = self.point([t0, v0]);
            let pb = self.point([t1, v1]);
            if !pa.x.is_finite() || !pb.x.is_finite() {
                continue;
            }
            let x_lo = pa.x.min(pb.x);
            let x_hi = pa.x.max(pb.x);
            if target.x < x_lo - radius || target.x > x_hi + radius {
                continue;
            }
            let (ta, tb) = if x_hi - x_lo > 2.6 * radius {
                let px0 = (target.x - 1.3 * radius).max(x_lo);
                let px1 = (target.x + 1.3 * radius).min(x_hi);
                let raw0 = self.value_at(Point::new(px0, RULER))[0];
                let raw1 = self.value_at(Point::new(px1, RULER))[0];
                let u0 = if raw0.is_finite() {
                    raw0.clamp(t0, t1)
                } else {
                    t0
                };
                let u1 = if raw1.is_finite() {
                    raw1.clamp(u0, t1)
                } else {
                    t1
                };
                (u0, u1)
            } else {
                (t0, t1)
            };
            let wa = self.view.warp(ta);
            let wb = self.view.warp(tb);
            let lim = best.map_or(radius, |b| b.distance);
            if let Some(hit) = morf_kit::closest_on_segment(
                j,
                ta,
                tb,
                wa,
                wb,
                48,
                |w| self.view.unwarp(w),
                &evaluate,
                |t, v| self.point([t, v]),
                target,
                lim,
            ) && best.is_none_or(|b| hit.distance < b.distance)
            {
                best = Some(hit);
            }
        }
        best.map(|h| (h.segment, h.x, h.closest, h.distance))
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

/// Columns of a waveform: a plot does not know its width, and this is a sharp picture up to 1600 px.
const WAVE_COLUMNS: usize = 1600;
/// The part of the half height that the loudest value takes.
const WAVE_REACH: f32 = 0.9;
/// A body that is denser outwards, with a sheen along its edges.
const WAVE_LOOK: Look = Look {
    fill: 0.62,
    envelope: 0.30,
    core: 0.12,
    fade: 0.7,
    glow: Glow::Inner,
    glow_radius: 5.0,
    ..Look::CLEAN
};

/// Bounded cache for [`wave`] shader payloads so 60 Hz playhead ticks and hover frames reuse the
/// packed `SignalScope` `ShaderData` with zero sample rescan and zero buffer allocation.
const WAVE_CACHE_CAP: usize = 16;

struct WaveBufKey {
    weak: Weak<Vec<f32>>,
    len: usize,
    fingerprint: u64,
}

impl WaveBufKey {
    fn from_arc(buf: &Arc<Vec<f32>>) -> Self {
        Self {
            weak: Arc::downgrade(buf),
            len: buf.len(),
            fingerprint: sample_fingerprint(buf),
        }
    }

    fn matches(&self, buf: &Arc<Vec<f32>>) -> bool {
        self.len == buf.len()
            && self
                .weak
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, buf))
            && self.fingerprint == sample_fingerprint(buf)
    }

    fn is_alive(&self) -> bool {
        self.weak.strong_count() > 0
    }
}

struct WaveCacheKey {
    id: String,
    samples: WaveBufKey,
    side: Option<WaveBufKey>,
    reference: Option<(WaveBufKey, u32)>,
    duration_bits: u32,
    view_bits: [u32; 3],
    wave_opacity_bits: u32,
    ramp_hash: u64,
    style_hash: u64,
}

struct WaveCacheEntry {
    key: WaveCacheKey,
    parts: SignalScopeParts,
}

thread_local! {
    static WAVE_CACHE: RefCell<Vec<WaveCacheEntry>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn mix_u64(h: &mut u64, v: u64) {
    *h = (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
}

#[inline]
fn hash_color(h: &mut u64, c: Color) {
    let rgba = c.to_linear_rgba().to_array();
    for ch in rgba {
        mix_u64(h, u64::from(ch.to_bits()));
    }
    mix_u64(h, u64::from(c.hdr_gain().to_bits()));
}

/// Fast O(1) 8-point fingerprint of a sample slice, paired with `Weak` `Arc` identity so pointer
/// reuse cannot alias stale data and in-place mutations cannot slip past the cache.
fn sample_fingerprint(samples: &[f32]) -> u64 {
    let n = samples.len();
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    mix_u64(&mut h, n as u64);
    if n == 0 {
        return h;
    }
    let last = n - 1;
    for step in 0..8 {
        let idx = (last * step) / 7;
        mix_u64(&mut h, u64::from(samples[idx].to_bits()));
    }
    h
}

fn hash_wave_ramp(wave_ramp: Option<&[Color]>, wave_stops: Option<[Color; 3]>) -> u64 {
    let mut h = 0x9e37_79b9_7f4a_7c15_u64;
    match (wave_ramp, wave_stops) {
        (Some(ramp), _) if ramp.len() >= 2 => {
            mix_u64(&mut h, 1);
            mix_u64(&mut h, ramp.len() as u64);
            for &c in ramp {
                hash_color(&mut h, c);
            }
        }
        (_, Some(stops)) => {
            mix_u64(&mut h, 2);
            for c in stops {
                hash_color(&mut h, c);
            }
        }
        _ => mix_u64(&mut h, 0),
    }
    h
}

fn hash_wave_style(t: &SignalPlotStyle) -> u64 {
    let mut h = 0x517c_c1b7_2722_0a95_u64;
    hash_color(&mut h, t.accent);
    hash_color(&mut h, t.ink1);
    h
}

fn wave_view_bits(view: PlotView) -> [u32; 3] {
    [
        view.bend.to_bits(),
        view.time[0].to_bits(),
        view.time[1].to_bits(),
    ]
}

/// The waveform of a plot, in the place that [`PlotFrame`] gives the curves over it.
#[allow(clippy::too_many_arguments)]
fn wave(
    id: &str,
    view: PlotView,
    t: &SignalPlotStyle,
    samples: &Arc<Vec<f32>>,
    side: Option<&Arc<Vec<f32>>>,
    duration: f32,
    reference: Option<(&Arc<Vec<f32>>, f32)>,
    wave_opacity: f32,
    wave_ramp: Option<&[Color]>,
) -> Option<El> {
    let op = wave_opacity.clamp(0.0, 1.0);
    if samples.is_empty() || op <= 1e-4 {
        return None;
    }
    let duration_bits = duration.to_bits();
    let view_bits = wave_view_bits(view);
    let wave_opacity_bits = op.to_bits();
    let ramp_hash = hash_wave_ramp(wave_ramp, t.wave_stops);
    let style_hash = hash_wave_style(t);

    let cached_parts = WAVE_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        // Opportunistically drop entries whose backing `Arc` buffers are no longer alive.
        cache.retain(|e| {
            e.key.samples.is_alive()
                && e.key.side.as_ref().is_none_or(WaveBufKey::is_alive)
                && e.key
                    .reference
                    .as_ref()
                    .is_none_or(|(buf, _)| buf.is_alive())
        });
        let hit = cache.iter().position(|e| {
            let k = &e.key;
            k.id == id
                && k.duration_bits == duration_bits
                && k.view_bits == view_bits
                && k.wave_opacity_bits == wave_opacity_bits
                && k.ramp_hash == ramp_hash
                && k.style_hash == style_hash
                && k.samples.matches(samples)
                && match (&k.side, side) {
                    (None, None) => true,
                    (Some(ks), Some(s)) => ks.matches(s),
                    _ => false,
                }
                && match (&k.reference, reference) {
                    (None, None) => true,
                    (Some((kr, sec_bits)), Some((r, sec))) => {
                        *sec_bits == sec.to_bits() && kr.matches(r)
                    }
                    _ => false,
                }
        });
        hit.map(|idx| {
            // Move-to-back LRU promotion preserving true recency order.
            let entry = cache.remove(idx);
            let parts = entry.parts.clone();
            cache.push(entry);
            parts
        })
    });

    let parts = if let Some(parts) = cached_parts {
        parts
    } else {
        let samples_slice = &samples[..];
        let side_slice = side.map(|s| &s[..]);
        let ref_slice = reference.map(|(r, secs)| (&r[..], secs));
        let loudest = ref_slice
            .map_or(samples_slice, |(samples, _)| samples)
            .iter();
        let peak = loudest.fold(1.0_f32, |a, v| a.max(v.abs()));
        let columns = View::new(WAVE_COLUMNS as f64, WAVE_COLUMNS as f64, WAVE_COLUMNS);
        let [from, to] = view.time;
        // Where the edge of a column is, in the warped time of the plot.
        let across = |column: usize| (column as f32 - PAD as f32) / WAVE_COLUMNS as f32;
        let warped = |column: usize| from + across(column) * (to - from).max(1e-6);
        let read = |samples: &[f32], seconds: f32| {
            let rate = samples.len() as f32 / seconds.max(1e-5);
            let mut trace = Trace::default();
            trace.read_by(Sound::samples(samples, 0), &columns, |column| {
                f64::from(view.unwarp(warped(column).clamp(0.0, 1.0)) * rate)
            });
            trace
        };
        let body = read(samples_slice, duration);
        // The sides of a stereo sound reach as far out as they add to the middle.
        let halo = side_slice.map(|side| {
            let mut halo = read(side, duration);
            for i in 0..halo.lo.len() {
                if halo.lo[i] <= halo.hi[i] && body.lo[i] <= body.hi[i] {
                    let spread = (-halo.lo[i]).max(halo.hi[i]);
                    halo.lo[i] = (body.lo[i] - spread).max(-peak);
                    halo.hi[i] = (body.hi[i] + spread).min(peak);
                }
            }
            halo
        });
        let reference_trace = ref_slice.map(|(samples, seconds)| read(samples, seconds));

        let ramp: Option<Vec<(f32, Color)>> = match (wave_ramp, t.wave_stops) {
            (Some(ramp), _) if ramp.len() >= 2 => {
                let last = (ramp.len() - 1) as f32;
                let stops = ramp.iter().enumerate();
                Some(stops.map(|(i, &c)| (i as f32 / last, c)).collect())
            }
            (_, Some(stops)) => Some(wave_stops_25(stops, 1.0)),
            _ => None,
        };
        let on_screen = wave_ramp.is_some_and(|ramp| ramp.len() >= 2);
        let place = |i| if on_screen { across(i) } else { warped(i) };
        let places: Vec<f32> = (0..columns.len())
            .map(|i| place(i).clamp(0.0, 1.0))
            .collect();
        let tint = ramp.is_some().then_some(&places[..]);

        let ink = |alpha: f32| t.accent.with_alpha(alpha);
        let mut scope = SignalScope::new(id, columns, WAVE_LOOK).gain(peak.recip());
        scope.reach = WAVE_REACH;
        if let Some(halo) = &halo {
            let line = Line::new(halo, ink(0.4 * op)).width(0.0);
            scope.lines.push(Line { tint, ..line });
        }
        let line = Line::new(&body, ink((2.4 * op).min(0.92)));
        scope.lines.push(Line { tint, ..line });
        if let Some(reference) = &reference_trace {
            let line = Line::new(reference, t.ink1.with_alpha(0.32));
            scope.lines.push(line.width(1.0).fill(0.0));
        }
        if let Some(ramp) = ramp {
            scope = scope.tint(ramp);
        }
        let built = scope.build_parts()?;
        let key = WaveCacheKey {
            id: id.to_owned(),
            samples: WaveBufKey::from_arc(samples),
            side: side.map(WaveBufKey::from_arc),
            reference: reference.map(|(r, secs)| (WaveBufKey::from_arc(r), secs.to_bits())),
            duration_bits,
            view_bits,
            wave_opacity_bits,
            ramp_hash,
            style_hash,
        };
        WAVE_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.len() >= WAVE_CACHE_CAP {
                cache.remove(0);
            }
            cache.push(WaveCacheEntry {
                key,
                parts: built.clone(),
            });
        });
        built
    };

    let nought = t.ink1.with_alpha(0.09 * op);
    let axis = block(Len::Fill, 0.75)
        .fill(nought)
        .anchor_xy(Align::Start, Align::Center);
    Some(
        stack([axis, parts.el()])
            .full()
            .pad(Padding([RULER, INSET, INSET_Y, INSET])),
    )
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

/// Cache key covering every visual input of [`signal_plot`]'s trace layer (axes, curve, knots,
/// ghosts, spectrum/tones, marks, and readouts), independent of the moving playhead.
#[must_use]
pub fn signal_plot_trace_key(style: &SignalPlotStyle, p: &Plot, has_waveform: bool) -> u64 {
    signal_plot_trace_key_inner(style, p, has_waveform, None)
}

/// Computes the exact trace-layer cache key for [`signal_plot_cached`] using the plot element
/// `id`, an `evaluator_type` discriminator, and a caller-supplied `curve_revision` so independent
/// plots sharing a revision counter never collide in the keyed canvas cache.
#[must_use]
pub fn signal_plot_trace_key_with_revision(
    id: &str,
    evaluator_type: TypeId,
    style: &SignalPlotStyle,
    p: &Plot,
    has_waveform: bool,
    curve_revision: u64,
) -> u64 {
    signal_plot_trace_key_inner(
        style,
        p,
        has_waveform,
        Some((id, evaluator_type, curve_revision)),
    )
}

fn signal_plot_trace_key_inner(
    style: &SignalPlotStyle,
    p: &Plot,
    has_waveform: bool,
    curve_revision: Option<(&str, TypeId, u64)>,
) -> u64 {
    let mut k = CanvasKey::new(0x5349_4754)
        .color(style.plot)
        .color(style.panel)
        .color(style.ink1)
        .color(style.ink2)
        .color(style.accent)
        .font(Some(&style.font))
        .font(Some(&style.symbols))
        .bool(has_waveform)
        .f32(p.view.bend)
        .f32(p.view.value_bend)
        .f32(p.view.time[0])
        .f32(p.view.time[1])
        .f32(p.view.value[0])
        .f32(p.view.value[1])
        .opt_f32(p.baseline);

    match &p.signal {
        Some(PlotSignal::Spectrum(values)) => {
            k = k.u64(1).u64(values.len() as u64);
            for &v in values {
                k = k.f32(v);
            }
        }
        Some(PlotSignal::Tones(tones)) => {
            k = k.u64(2).u64(tones.len() as u64);
            for &[t, v] in tones {
                k = k.f32(t).f32(v);
            }
        }
        _ => {
            k = k.u64(0);
        }
    }

    k = k.u64(p.x_ticks.len() as u64);
    for (at, text) in &p.x_ticks {
        k = k.f32(*at).str(text);
    }
    k = k.u64(p.y_ticks.len() as u64);
    for (at, text) in &p.y_ticks {
        k = k.f32(*at).str(text);
    }

    k = k.u64(p.ghost_curves.len() as u64);
    for ghost in &p.ghost_curves {
        k = k.u64(ghost.len() as u64);
        for &[x, y] in ghost {
            k = k.f32(x).f32(y);
        }
    }

    k = k.u64(p.points.len() as u64);
    for &[x, y] in &p.points {
        k = k.f32(x).f32(y);
    }

    if let Some((plot_id, evaluator_type, rev)) = curve_revision {
        let mut type_hasher = DefaultHasher::new();
        evaluator_type.hash(&mut type_hasher);
        k = k.u64(1).str(plot_id).u64(type_hasher.finish()).u64(rev);
    } else {
        k = k.u64(0);
        let visible_time = p.view.time.map(|x| p.view.unwarp(x));
        let probe_seg = |mut key: CanvasKey, seg_a: f32, seg_b: f32| -> CanvasKey {
            if !seg_a.is_finite() || !seg_b.is_finite() {
                return key;
            }
            let a = seg_a.max(visible_time[0]);
            let b = seg_b.min(visible_time[1]);
            if !a.is_finite() || !b.is_finite() || a >= b {
                return key;
            }
            let xa = p.view.warp(a);
            let xb = p.view.warp(b);
            const UNIFORM_PROBES: usize = 32;
            for i in 0..=UNIFORM_PROBES {
                let frac = i as f32 / UNIFORM_PROBES as f32;
                let raw = p.view.unwarp(xa + (xb - xa) * frac);
                if raw.is_finite() {
                    key = key.f32((p.evaluate)(raw.clamp(a, b)));
                }
            }
            for frac in [0.015_f32, 0.04, 0.96, 0.985] {
                let raw = p.view.unwarp(xa + (xb - xa) * frac);
                if raw.is_finite() {
                    key = key.f32((p.evaluate)(raw.clamp(a, b)));
                }
            }
            key
        };
        if p.points.is_empty() {
            k = probe_seg(k, 0.0, 1.0);
        } else {
            if let Some(&first) = p.points.first()
                && first[0] > 1e-5
            {
                k = probe_seg(k, 0.0, first[0]);
            }
            for ends in p.points.windows(2) {
                k = probe_seg(k, ends[0][0], ends[1][0]);
            }
            if let Some(&last) = p.points.last()
                && last[0] < 1.0 - 1e-5
            {
                k = probe_seg(k, last[0], 1.0);
            }
        }
    }

    k = k.u64(p.marks.selected.len() as u64);
    for &idx in &p.marks.selected {
        k = k.u64(idx as u64);
    }
    k = k.u64(p.marks.locked.len() as u64);
    for &(idx, ch) in &p.marks.locked {
        k = k.u64(idx as u64).u64(u64::from(ch));
    }
    k = match p.marks.hot_knot {
        Some(idx) => k.u64(1).u64(idx as u64),
        None => k.u64(0),
    };
    k.finish()
}

/// Cache key for [`signal_plot`]'s interactive hover/selection HUD overlay
/// (`hot_segment`, `marquee`, `readout_at`, and knot `label`), kept separate
/// from [`signal_plot_trace_key`] so pointer movement never rebuilds the heavy
/// curve, axes, or tick draws.
#[must_use]
pub fn signal_plot_hud_key(
    style: &SignalPlotStyle,
    view: PlotView,
    hot_segment: Option<Point>,
    marquee: Option<(Point, Point)>,
    readout_at: Option<&(Point, String)>,
    label: Option<([f32; 2], f32, &str)>,
) -> u64 {
    let mut k = CanvasKey::new(0x5349_4748)
        .color(style.panel)
        .color(style.ink1)
        .color(style.accent)
        .font(Some(&style.font))
        .f32(view.bend)
        .f32(view.value_bend)
        .f32(view.time[0])
        .f32(view.time[1])
        .f32(view.value[0])
        .f32(view.value[1]);
    k = match hot_segment {
        Some(pt) => k.u64(1).f32(pt.x).f32(pt.y),
        None => k.u64(0),
    };
    k = match marquee {
        Some((a, b)) => k.u64(1).f32(a.x).f32(a.y).f32(b.x).f32(b.y),
        None => k.u64(0),
    };
    k = match readout_at {
        Some((pt, text)) => k.u64(1).f32(pt.x).f32(pt.y).str(text),
        None => k.u64(0),
    };
    k = match label {
        Some(([x, y], lift, text)) => k.u64(1).f32(x).f32(y).f32(lift).str(text),
        None => k.u64(0),
    };
    k.finish()
}

/// Cache key for [`signal_plot`]'s playhead/comet overlay, quantized at `1/4096` of warped
/// viewport-normalized coordinates so warped log-time bends and deeply zoomed viewports stay
/// sub-pixel smooth while never invalidating the trace canvas.
#[must_use]
pub fn signal_plot_comet_key(
    style: &SignalPlotStyle,
    view: PlotView,
    head: f32,
    head_y: f32,
    trail_alpha: f32,
) -> u64 {
    let dt = (view.time[1] - view.time[0]).max(1e-6);
    let lo_w = view.warp_value(view.value[0]);
    let hi_w = view.warp_value(view.value[1]);
    let dv = (hi_w - lo_w).max(1e-6);
    let quant_view = |v: f32| -> u64 {
        if v.is_finite() {
            // Clamp outside-viewport values to prevent i32 overflow under extreme zoom.
            let clamped = v.clamp(-2.0, 3.0);
            i64::from((clamped * 4096.0).round() as i32) as u64
        } else {
            u64::MAX
        }
    };
    let vx = if head.is_finite() {
        (view.warp(head) - view.time[0]) / dt
    } else {
        f32::NAN
    };
    let vy = if head_y.is_finite() {
        (hi_w - view.warp_value(head_y)) / dv
    } else {
        f32::NAN
    };
    CanvasKey::new(0x5349_4743)
        .u64(quant_view(vx))
        .u64(quant_view(vy))
        .color(style.accent)
        .color(style.ink1)
        .f32(trail_alpha)
        .f32(view.bend)
        .f32(view.value_bend)
        .f32(view.time[0])
        .f32(view.time[1])
        .f32(view.value[0])
        .f32(view.value[1])
        .finish()
}

/// Use pixel sampling within each segment and always include the knots.
/// The stroke itself is the tagged segment hit area.
///
/// Plots with an opaque `evaluate` curve closure bypass trace-layer caching unless an exact
/// content revision is supplied via [`signal_plot_cached`], guaranteeing narrow curve features
/// between coarse probe points can never reuse stale geometry.
pub fn signal_plot(id: &str, style: SignalPlotStyle, p: Plot) -> El {
    signal_plot_impl(id, style, p, None)
}

/// Like [`signal_plot`], enabling exact O(1) trace-layer draw caching keyed by the plot `id`,
/// `TypeId::of::<Plot>()`, and caller-supplied `curve_revision` (incremented whenever
/// `p.evaluate`'s underlying curve changes).
pub fn signal_plot_cached(id: &str, style: SignalPlotStyle, p: Plot, curve_revision: u64) -> El {
    signal_plot_impl(id, style, p, Some((TypeId::of::<Plot>(), curve_revision)))
}

/// Like [`signal_plot_cached`], also mixing `TypeId::of::<E>()` into the cache key when multiple
/// distinct evaluator types can share the same element `id` and revision counter.
pub fn signal_plot_cached_for<E: 'static>(
    id: &str,
    style: SignalPlotStyle,
    p: Plot,
    curve_revision: u64,
) -> El {
    signal_plot_impl(id, style, p, Some((TypeId::of::<E>(), curve_revision)))
}

fn signal_plot_impl(
    id: &str,
    style: SignalPlotStyle,
    mut p: Plot,
    curve_revision: Option<(TypeId, u64)>,
) -> El {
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
    let head_y = head_pos.map(|h| (p.evaluate)(h));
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
    let hud_hot_segment = p.marks.hot_segment.take();
    let hud_marquee = p.marks.marquee.take();
    let hud_readout_at = p.marks.readout_at.take();
    let hud_label = if hud_readout_at.is_none() {
        p.marks.label.take().and_then(|(index, label)| {
            let knot = *p.points.get(index)?;
            let lift = if p.marks.locked.iter().any(|(i, _)| *i == index) {
                43.0
            } else {
                29.0
            };
            Some((knot, lift, label))
        })
    } else {
        p.marks.label.take();
        None
    };
    // Only use `canvas_keyed` when the trace layer has exact content identity: either the caller
    // supplied an explicit `curve_revision`, or there are no curve points invoking the opaque
    // `p.evaluate` closure (all inputs are concrete slice/scalar fields).
    let trace_key = if curve_revision.is_some() || p.points.is_empty() {
        Some(signal_plot_trace_key_inner(
            &style,
            &p,
            has_waveform,
            curve_revision.map(|(ty, rev)| (id, ty, rev)),
        ))
    } else {
        None
    };
    let trace_style = style.clone();
    let draw_trace = move |size: morf::Rect| {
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
        let bounds_finite = visible_time[0].is_finite()
            && visible_time[1].is_finite()
            && p.view.value[0].is_finite()
            && p.view.value[1].is_finite();
        let (t_lo, t_hi) = (
            visible_time[0].min(visible_time[1]),
            visible_time[0].max(visible_time[1]),
        );
        let (v_lo, v_hi) = (
            p.view.value[0].min(p.view.value[1]),
            p.view.value[0].max(p.view.value[1]),
        );
        if bounds_finite {
            for ghost in &p.ghost_curves {
                if ghost.len() < 2 {
                    continue;
                }
                let mut ghost_path = Path::new();
                let mut started = false;
                for seg in ghost.windows(2) {
                    if !(seg[0][0].is_finite()
                        && seg[0][1].is_finite()
                        && seg[1][0].is_finite()
                        && seg[1][1].is_finite())
                    {
                        started = false;
                        continue;
                    }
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
                    if !(pa.x.is_finite()
                        && pa.y.is_finite()
                        && pb.x.is_finite()
                        && pb.y.is_finite())
                    {
                        started = false;
                        continue;
                    }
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
                            if ut.is_finite() {
                                let pt = f.point([ut, lerp(ut)]);
                                if pt.x.is_finite() && pt.y.is_finite() {
                                    ghost_path.line_to(pt);
                                }
                            }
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
        }
        // Extend free-floating endpoints horizontally to 0.0 and 1.0 without allocating an
        // extended-points Vec, reusing a thread-local point scratch buffer for curve tessellation.
        thread_local! {
            static CURVE_SCRATCH: std::cell::RefCell<Vec<Point>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let mut paint_curve = |curve_pts: &mut Vec<Point>| {
            curve_pts.clear();
            let mut sample_seg = |seg_a: f32, seg_b: f32| {
                let a = seg_a.max(visible_time[0]);
                let b = seg_b.min(visible_time[1]);
                if a >= b {
                    return;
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
                curve_pts.reserve(steps + 1 - start_i);
                for i in start_i..=steps {
                    let time = match i {
                        0 => a,
                        _ if i == steps => b,
                        _ => p.view.unwarp(xa + (xb - xa) * i as f32 / steps as f32),
                    };
                    curve_pts.push(f.point([time, (p.evaluate)(time)]));
                }
            };
            if let Some(&first) = p.points.first()
                && first[0] > 1e-5
            {
                sample_seg(0.0, first[0]);
            }
            for ends in p.points.windows(2) {
                sample_seg(ends[0][0], ends[1][0]);
            }
            if let Some(&last) = p.points.last()
                && last[0] < 1.0 - 1e-5
            {
                sample_seg(last[0], 1.0);
            }
            if curve_pts.len() >= 2 {
                let base_v = p.baseline.unwrap_or(0.0);
                let top_y = RULER;
                let bot_y = RULER + f.height();
                let base_y = f.point([0.0, base_v]).y.clamp(top_y, bot_y);
                let mut c_min_y = base_y;
                let mut c_max_y = base_y;
                for pt in curve_pts.iter() {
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
                let line_path = polyline(curve_pts.iter().copied(), false);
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
        };
        CURVE_SCRATCH.with(|cell| {
            if let Ok(mut buf) = cell.try_borrow_mut() {
                paint_curve(&mut buf);
            } else {
                let mut fallback = Vec::new();
                paint_curve(&mut fallback);
            }
        });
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
        draws
    };
    let mut trace = match trace_key {
        Some(key) => canvas_keyed(key, draw_trace),
        None => canvas_sized(move |size: morf::Rect| {
            let mut draws = draw_trace(Rect::new(0.0, 0.0, size.w, size.h));
            if size.x != 0.0 || size.y != 0.0 {
                for draw in &mut draws {
                    *draw = draw.transform(1.0, 1.0, size.x, size.y);
                }
            }
            draws
        }),
    }
    .id(id)
    .cursor(cursor)
    .capture_buttons(Buttons::ALL)
    .control(A11y::new("Signal plot", "group"))
    .full();
    if let Some(tip) = trace_tip {
        trace = trace.tip(tip);
    }
    let panel = (style.corner, style.plot, style.border, style.border_width);
    let hud = if hud_hot_segment.is_some()
        || hud_marquee.is_some()
        || hud_readout_at.is_some()
        || hud_label.is_some()
    {
        let h_key = signal_plot_hud_key(
            &style,
            view,
            hud_hot_segment,
            hud_marquee,
            hud_readout_at.as_ref(),
            hud_label
                .as_ref()
                .map(|(knot, lift, text)| (*knot, *lift, text.as_str())),
        );
        let hud_style = style.clone();
        Some(
            canvas_keyed(h_key, move |size| {
                let t = &hud_style;
                let f = PlotFrame::new(size, view);
                let mut draws = Vec::with_capacity(8);
                if let Some(at) = hud_hot_segment
                    && f.visible(at)
                {
                    draws.push(Draw::fill(circle(at, 6.2), solid(ink.with_alpha(0.22))));
                    draws.push(Draw::fill(circle(at, 3.3), solid(ink)));
                }
                if let Some((a, b)) = hud_marquee {
                    let path = box_at(a, b);
                    draws.push(Draw::fill(path.clone(), solid(ink.with_alpha(0.13))));
                    draws.push(Draw::stroke(
                        path,
                        solid(ink.with_alpha(0.7)),
                        stroke(1.0, true),
                    ));
                }
                if let Some((at, text)) = &hud_readout_at {
                    let font_handle = t.font.draw_font();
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
                } else if let Some((knot, lift, label)) = &hud_label {
                    let at = f.point(*knot);
                    if f.visible(at) {
                        let font_handle = t.font.draw_font();
                        draw_readout_pill(
                            &mut draws,
                            t,
                            font_handle.as_ref(),
                            size,
                            at,
                            *lift,
                            label,
                        );
                    }
                }
                draws
            })
            .id(format!("{id}::hud"))
            .full()
            .pass_through(),
        )
    } else {
        None
    };
    let comet = if let (Some(head), Some(hy)) = (head_pos, head_y) {
        let c_key = signal_plot_comet_key(&style, view, head, hy, trail_alpha);
        let ink1 = style.ink1;
        Some(
            canvas_keyed(c_key, move |size| {
                let f = PlotFrame::new(size, view);
                let mut draws = Vec::with_capacity(5);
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
                let at = f.point([head, hy]);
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
                    draws.push(Draw::fill(circle(at, 1.4), solid(ink1)));
                }
                draws
            })
            .id(format!("{id}::comet"))
            .full()
            .pass_through(),
        )
    } else {
        None
    };

    let children = match waveform {
        Some(PlotSignal::Wave {
            samples,
            side,
            duration,
            reference,
        }) => {
            let layer = format!("{id}::waveform");
            let reference = reference.as_ref();
            let waveform = wave(
                &layer,
                view,
                &style,
                &samples,
                side.as_ref(),
                duration,
                reference.map(|(samples, seconds)| (samples, *seconds)),
                wave_opacity,
                wave_ramp.as_deref(),
            )
            .unwrap_or_else(|| block(Len::Fill, Len::Fill))
            .id(layer)
            .full()
            .pass_through();
            let mut out = Vec::with_capacity(4);
            out.push(waveform);
            out.push(trace);
            if let Some(hud) = hud {
                out.push(hud);
            }
            if let Some(comet) = comet {
                out.push(comet);
            }
            out
        }
        _ => {
            let mut out = Vec::with_capacity(3);
            out.push(trace);
            if let Some(hud) = hud {
                out.push(hud);
            }
            if let Some(comet) = comet {
                out.push(comet);
            }
            out
        }
    };
    stack(children)
        .radius(panel.0)
        .fill(panel.1)
        .stroke(panel.2, panel.3)
        .clip()
        .full()
        .min_h(DEFAULT_MIN_HEIGHT)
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

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::Font;

    fn test_style() -> SignalPlotStyle {
        SignalPlotStyle {
            plot: Color::from_rgba8(14, 15, 18, 255),
            panel: Color::from_rgba8(22, 24, 29, 255),
            ink1: Color::from_rgba8(230, 232, 238, 255),
            ink2: Color::from_rgba8(150, 156, 168, 255),
            accent: Color::from_rgba8(120, 210, 255, 255),
            wave_stops: None,
            font: Font::system_ui(),
            symbols: Font::system_ui(),
            corner: 4.0,
            border: Color::from_rgba8(48, 52, 60, 255),
            border_width: 1.0,
        }
    }

    fn cached_data_ptr(id: &str) -> Option<(usize, u64)> {
        WAVE_CACHE.with(|cell| {
            cell.borrow()
                .iter()
                .rev()
                .find(|e| e.key.id == id)
                .map(|e| {
                    (
                        e.parts.data().values().as_ptr() as usize,
                        e.parts.data().content_hash(),
                    )
                })
        })
    }

    #[test]
    fn wave_cache_reuses_shader_data_across_frames_and_invalidates_on_change() {
        let style = test_style();
        let view = PlotView::default();
        let samples = Arc::new(
            (0..4096)
                .map(|i| (i as f32 * 0.05).sin() * 0.8)
                .collect::<Vec<_>>(),
        );
        let id = "wave_cache_test::waveform";

        // First call populates the cache.
        assert!(wave(id, view, &style, &samples, None, 1.0, None, 0.5, None).is_some());
        let first = cached_data_ptr(id).expect("wave cache entry present");

        // Second call with identical inputs (e.g. playhead tick) reuses the exact same `Arc<[f32]>` buffer.
        assert!(wave(id, view, &style, &samples, None, 1.0, None, 0.5, None).is_some());
        let second = cached_data_ptr(id).expect("wave cache entry still present");
        assert_eq!(
            first, second,
            "unchanged waveform inputs must reuse cached ShaderData without reallocating"
        );

        // Vertical zoom/pan (`value` / `value_bend`) does not affect waveform columns and must hit cache.
        let v_panned = PlotView {
            value: [0.2, 0.8],
            value_bend: 0.5,
            ..view
        };
        assert!(wave(id, v_panned, &style, &samples, None, 1.0, None, 0.5, None).is_some());
        let after_v_pan = cached_data_ptr(id).expect("vertically panned cache entry present");
        assert_eq!(
            first, after_v_pan,
            "vertical zoom/pan must still hit cached ShaderData"
        );

        // Changing view invalidates cache and builds a fresh ShaderData.
        let zoomed = PlotView {
            time: [0.1, 0.6],
            ..view
        };
        assert!(wave(id, zoomed, &style, &samples, None, 1.0, None, 0.5, None).is_some());
        let after_zoom = cached_data_ptr(id).expect("zoomed wave cache entry present");
        assert_ne!(
            first.0, after_zoom.0,
            "zooming PlotView must produce fresh ShaderData"
        );

        // Dropping the old Arc and passing a distinct waveform buffer must never alias stale data.
        let prev_hash = first.1;
        drop(samples);
        let replacement = Arc::new(
            (0..4096)
                .map(|i| (i as f32 * 0.13).cos() * 0.4)
                .collect::<Vec<_>>(),
        );
        assert!(wave(id, view, &style, &replacement, None, 1.0, None, 0.5, None).is_some());
        let replaced = cached_data_ptr(id).expect("replacement wave cache entry present");
        assert_ne!(
            prev_hash, replaced.1,
            "new sample buffer must never alias a dropped Arc's cached waveform"
        );
    }
}
