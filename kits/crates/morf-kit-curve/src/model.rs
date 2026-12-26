//! Generic normalized curve model, constraints, evaluator, transforms, presets, and clipboard
//! serialization.

use std::error::Error;
use std::fmt;
use std::str::FromStr;

use crate::tools::BrushShape;

/// Steepness constant for exponential segment shaping (`[-1.0, 1.0]` tension).
const SHAPE_STEEP: f64 = 24.0;

/// Maximum magnitude of segment time skew.
pub const MAX_SKEW: f32 = 0.65;

/// Minimum repeat count accepted by counted segment modes (`Pulse`, `Sine`, `Triangle`).
pub const MIN_SEGMENT_STEPS: u8 = 1;

/// Maximum repeat count accepted by counted segment modes (`Stairs`, `Pulse`, `Sine`, `Triangle`).
pub const MAX_SEGMENT_STEPS: u8 = 32;

/// Default repeat count assigned to counted segment modes.
pub const DEFAULT_SEGMENT_STEPS: u8 = 4;

/// Header line emitted by [`CurveModel::to_clipboard_text`].
pub const CLIPBOARD_HEADER: &str = "morf-curve-v1";

/// Wraps a periodic phase coordinate into `[0.0, 1.0)`. Non-finite inputs map to `0.0`.
#[must_use]
pub fn wrap_phase(phase: f32) -> f32 {
    if !phase.is_finite() {
        return 0.0;
    }
    let wrapped = phase.rem_euclid(1.0);
    if wrapped >= 1.0 || wrapped < 0.0 {
        0.0
    } else {
        wrapped
    }
}

/// Interpolation rule from a knot to the next knot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SegmentMode {
    /// Straight line between adjacent knots.
    Linear,
    /// Exponentially bowed segment controlled by `tension` and `skew`.
    #[default]
    Smooth,
    /// Monotone cubic through the neighbouring knots, bowed by `tension`: one flowing line that
    /// never overshoots a knot and levels off only at a peak or a dip. The mode for hand-drawn
    /// curves.
    Spline,
    /// Half-cosine S-curve eased by `tension`. Level at both knots whatever lies beyond them, so
    /// a row of these is a staircase; meant for sine shapes, use [`Self::Spline`] to draw.
    SCurve,
    /// Jumps immediately at the next knot's X position (left-continuous step).
    Step,
    /// Holds this knot's Y value flat until the next knot.
    Hold,
    /// `n` evenly spaced staircase levels from this knot's value to the next (`2..=32`).
    Stairs(u8),
    /// `n` square pulses alternating between this knot and the next (`1..=32`).
    Pulse(u8),
    /// `n` sine wave peaks transitioning smoothly from this knot to the next (`1..=32`).
    Sine(u8),
    /// `n` triangle wave peaks transitioning smoothly from this knot to the next (`1..=32`).
    Triangle(u8),
    /// Embedded shaped brush cell evaluated across the segment span.
    Brush(BrushShape),
}

const fn clamp_steps(n: u8, min_steps: u8) -> u8 {
    if n < min_steps {
        min_steps
    } else if n > MAX_SEGMENT_STEPS {
        MAX_SEGMENT_STEPS
    } else {
        n
    }
}

impl fmt::Display for SegmentMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Linear => f.write_str("linear"),
            Self::Smooth => f.write_str("smooth"),
            Self::Spline => f.write_str("spline"),
            Self::SCurve => f.write_str("scurve"),
            Self::Step => f.write_str("step"),
            Self::Hold => f.write_str("hold"),
            Self::Stairs(n) => write!(f, "stairs:{}", clamp_steps(n, 2)),
            Self::Pulse(n) => write!(f, "pulse:{}", clamp_steps(n, MIN_SEGMENT_STEPS)),
            Self::Sine(n) => write!(f, "sine:{}", clamp_steps(n, MIN_SEGMENT_STEPS)),
            Self::Triangle(n) => write!(f, "triangle:{}", clamp_steps(n, MIN_SEGMENT_STEPS)),
            Self::Brush(shape) => write!(f, "brush:{shape}"),
        }
    }
}

impl FromStr for SegmentMode {
    type Err = CurveParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower = s.trim().to_ascii_lowercase();
        if let Some((head, tail)) = lower.split_once(':') {
            return match head {
                "stairs" => {
                    let n = tail
                        .parse::<u8>()
                        .map_err(|_| CurveParseError::InvalidMode)?;
                    Ok(Self::Stairs(clamp_steps(n, 2)))
                }
                "pulse" => {
                    let n = tail
                        .parse::<u8>()
                        .map_err(|_| CurveParseError::InvalidMode)?;
                    Ok(Self::Pulse(clamp_steps(n, MIN_SEGMENT_STEPS)))
                }
                "sine" => {
                    let n = tail
                        .parse::<u8>()
                        .map_err(|_| CurveParseError::InvalidMode)?;
                    Ok(Self::Sine(clamp_steps(n, MIN_SEGMENT_STEPS)))
                }
                "triangle" | "tri" => {
                    let n = tail
                        .parse::<u8>()
                        .map_err(|_| CurveParseError::InvalidMode)?;
                    Ok(Self::Triangle(clamp_steps(n, MIN_SEGMENT_STEPS)))
                }
                "brush" => Ok(Self::Brush(BrushShape::from_str(tail)?)),
                _ => Err(CurveParseError::InvalidMode),
            };
        }
        match lower.as_str() {
            "linear" | "lin" => Ok(Self::Linear),
            "smooth" | "exp" => Ok(Self::Smooth),
            "spline" => Ok(Self::Spline),
            "scurve" | "s-curve" => Ok(Self::SCurve),
            "step" => Ok(Self::Step),
            "hold" => Ok(Self::Hold),
            "stairs" => Ok(Self::Stairs(DEFAULT_SEGMENT_STEPS)),
            "pulse" => Ok(Self::Pulse(DEFAULT_SEGMENT_STEPS)),
            "sine" => Ok(Self::Sine(DEFAULT_SEGMENT_STEPS)),
            "triangle" | "tri" => Ok(Self::Triangle(DEFAULT_SEGMENT_STEPS)),
            "brush" => Ok(Self::Brush(BrushShape::HalfSine)),
            _ => Err(CurveParseError::InvalidMode),
        }
    }
}

/// What a plugin hangs on a knot. It stays with the knot through every edit.
pub trait Tag: Copy + Default + PartialEq + fmt::Debug {}
impl<T: Copy + Default + PartialEq + fmt::Debug> Tag for T {}

/// One normalized control point on a [`CurveModel`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Knot<T = ()> {
    /// Normalized horizontal position in `0.0..=1.0`.
    pub x: f32,
    /// Vertical value inside [`CurveConstraints::y_range`].
    pub y: f32,
    /// Segment curvature in `-1.0..=1.0` (`0.0` is linear).
    pub tension: f32,
    /// Segment horizontal lean in `-MAX_SKEW..=MAX_SKEW` (`0.0` is symmetric).
    pub skew: f32,
    /// Interpolation mode for the segment leaving this knot.
    pub mode: SegmentMode,
    /// The plugin's own mark on this knot.
    pub tag: T,
}

impl Knot {
    /// Constructs a knot with zero tension and skew.
    #[must_use]
    pub const fn new(x: f32, y: f32, mode: SegmentMode) -> Self {
        Self {
            x,
            y,
            tension: 0.0,
            skew: 0.0,
            mode,
            tag: (),
        }
    }

    /// The same knot with the plugin's mark on it.
    #[must_use]
    pub const fn tagged<T: Tag>(self, tag: T) -> Knot<T> {
        Knot {
            x: self.x,
            y: self.y,
            tension: self.tension,
            skew: self.skew,
            mode: self.mode,
            tag,
        }
    }

    /// Sets the segment tension (clamped to `-1.0..=1.0`).
    #[must_use]
    pub const fn with_tension(mut self, tension: f32) -> Self {
        self.tension = clamp_f32(tension, -1.0, 1.0);
        self
    }

    /// Sets the segment skew (clamped to `-MAX_SKEW..=MAX_SKEW`).
    #[must_use]
    pub const fn with_skew(mut self, skew: f32) -> Self {
        self.skew = clamp_f32(skew, -MAX_SKEW, MAX_SKEW);
        self
    }
}

const fn clamp_f32(v: f32, lo: f32, hi: f32) -> f32 {
    if !v.is_finite() {
        0.0f32.clamp(lo, hi)
    } else if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

fn set_clamped(slot: &mut f32, val: f32, limit: f32) -> bool {
    if !val.is_finite() {
        return false;
    }
    let next = val.clamp(-limit, limit);
    let changed = (*slot - next).abs() > 1e-6;
    *slot = next;
    changed
}

/// Pluggable invariants enforced across every mutation of a [`CurveModel`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurveConstraints {
    /// Keeps knot X coordinates strictly non-decreasing (with at least `min_dx` gap).
    pub monotonic_x: bool,
    /// Locks the first knot to `x = 0.0` and the last knot to `x = 1.0`.
    pub pinned_endpoints: bool,
    /// Keeps the first and last knots at the same Y value (periodic loop).
    pub linked_loop_endpoints: bool,
    /// Minimum knot count retained after deletions.
    pub min_knots: usize,
    /// Maximum knot count accepted on insertion or paste.
    pub max_knots: usize,
    /// Allowed vertical domain `[min_y, max_y]`.
    pub y_range: [f32; 2],
    /// Minimum horizontal spacing between adjacent knots when `monotonic_x` is enabled.
    pub min_dx: f32,
}

impl Default for CurveConstraints {
    fn default() -> Self {
        Self::preset_cfg([0.0, 1.0], false)
    }
}

impl CurveConstraints {
    const fn preset_cfg(y_range: [f32; 2], linked_loop_endpoints: bool) -> Self {
        Self {
            monotonic_x: true,
            pinned_endpoints: true,
            linked_loop_endpoints,
            min_knots: 2,
            max_knots: 128,
            y_range,
            min_dx: 1e-4,
        }
    }

    /// Unipolar envelope constraints (`y` in `0.0..=1.0`, pinned ends).
    #[must_use]
    pub const fn envelope() -> Self {
        Self::preset_cfg([0.0, 1.0], false)
    }

    /// Periodic bipolar loop constraints (`y` in `-1.0..=1.0`, linked endpoints).
    #[must_use]
    pub const fn loop_bipolar() -> Self {
        Self::preset_cfg([-1.0, 1.0], true)
    }

    /// Periodic unipolar loop constraints (`y` in `0.0..=1.0`, linked endpoints).
    #[must_use]
    pub const fn loop_unipolar() -> Self {
        Self::preset_cfg([0.0, 1.0], true)
    }

    /// Bipolar transfer/shaper constraints (`y` in `-1.0..=1.0`, pinned ends).
    #[must_use]
    pub const fn bipolar() -> Self {
        Self::preset_cfg([-1.0, 1.0], false)
    }

    /// Effective horizontal spacing enforced consistently across sanitize, insert, and drags.
    #[must_use]
    pub fn effective_min_dx(self) -> f32 {
        let max_k = self.max_knots.max(self.min_knots).max(2);
        let raw = if self.min_dx.is_finite() {
            self.min_dx
        } else {
            1e-4
        };
        raw.max(1e-6).min(0.25 / (max_k as f32))
    }

    /// Normalized vertical range sanitized to ensure `lo < hi`.
    #[must_use]
    pub fn y_bounds(self) -> (f32, f32) {
        let [raw_lo, raw_hi] = self.y_range;
        let lo = if raw_lo.is_finite() { raw_lo } else { 0.0 };
        let hi = if raw_hi.is_finite() { raw_hi } else { 1.0 };
        if hi > lo { (lo, hi) } else { (lo, lo + 1.0) }
    }

    /// Vertical midpoint of `y_range` (used as bipolar baseline).
    #[must_use]
    pub fn y_mid(self) -> f32 {
        let (lo, hi) = self.y_bounds();
        0.5 * (lo + hi)
    }

    /// Whether `y_range` spans both negative and positive values.
    #[must_use]
    pub fn is_bipolar(self) -> bool {
        let (lo, hi) = self.y_bounds();
        lo < 0.0 && hi > 0.0
    }

    /// Clamps a Y value into `y_range`.
    #[must_use]
    pub fn clamp_y(self, y: f32) -> f32 {
        let (lo, hi) = self.y_bounds();
        if y.is_finite() { y.clamp(lo, hi) } else { lo }
    }

    /// Maps a normalized fraction `0.0..=1.0` into `y_range`.
    #[must_use]
    pub fn lerp_y(self, norm: f32) -> f32 {
        let (lo, hi) = self.y_bounds();
        lo + (hi - lo) * norm.clamp(0.0, 1.0)
    }
}

/// Exponential shaping function mapping segment phase `u` (`0.0..=1.0`) under tension `b`
/// (`-1.0..=1.0`). Evaluated in `f64` so `exp_m1` stays finite across the full range.
#[must_use]
pub fn shape(u: f32, b: f32) -> f32 {
    segment_shape(b)(u)
}

/// [`shape`] for many phases of one segment: works its divisor out once.
#[inline]
pub fn segment_shape(b: f32) -> impl Fn(f32) -> f32 {
    let k = f64::from(b.clamp(-1.0, 1.0)) * SHAPE_STEEP;
    let straight = k.abs() < 1e-3;
    let whole = if straight { 1.0 } else { k.exp_m1() };
    move |u| {
        let u = u.clamp(0.0, 1.0);
        if straight {
            u
        } else {
            ((k * f64::from(u)).exp_m1() / whole).clamp(0.0, 1.0) as f32
        }
    }
}

/// Inverse of [`shape`]: returns the phase `u` where `shape(u, b) == y`.
#[must_use]
pub fn unshape(y: f32, b: f32) -> f32 {
    let y = f64::from(y.clamp(0.0, 1.0));
    if y <= 0.0 {
        return 0.0;
    }
    if y >= 1.0 {
        return 1.0;
    }
    let k = f64::from(b.clamp(-1.0, 1.0)) * SHAPE_STEEP;
    if k.abs() < 1e-3 {
        y as f32
    } else {
        let arg = (y * k.exp_m1()).max(-1.0 + 1e-15);
        (arg.ln_1p() / k).clamp(0.0, 1.0) as f32
    }
}

/// Combined tension and horizontal skew shaping for `Smooth` segments.
#[must_use]
pub fn shape2(u: f32, tension: f32, skew: f32) -> f32 {
    shape(
        if skew.abs() < 1e-6 {
            u
        } else {
            unshape(u, skew)
        },
        tension,
    )
}

/// Half-cosine S-curve eased in phase by `tension`.
#[must_use]
pub fn half_cosine(u: f32, tension: f32) -> f32 {
    0.5 - 0.5 * (std::f32::consts::PI * shape(u, tension)).cos()
}

/// Solves for the tension in `-1.0..=1.0` that makes [`shape`]`(u, tension)` pass through `y`.
#[must_use]
pub fn bend_at(u: f32, y: f32) -> f32 {
    if !u.is_finite() || !y.is_finite() {
        return 0.0;
    }
    let (u, y) = (u.clamp(0.002, 0.998), y.clamp(0.002, 0.998));
    let (mut lo, mut hi) = (-1.0_f32, 1.0_f32);
    for _ in 0..30 {
        let mid = 0.5 * (lo + hi);
        if shape(u, mid) > y {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// Smooth odd cubic drag-tension curve (`[-1, 1] -> [-1, 1]`) giving fine `0.28` slope near zero
/// and reaching `±1.0` smoothly at full throw.
#[must_use]
pub fn tension_to_bend(tau: f32) -> f32 {
    let t = tau.clamp(-1.0, 1.0);
    let a = t.abs();
    t.signum() * (0.28 * a + 0.72 * a * a * a)
}

/// Exact 8-step Newton inverse of [`tension_to_bend`].
#[must_use]
pub fn bend_to_tension(bend: f32) -> f32 {
    let b = bend.clamp(-1.0, 1.0);
    if b.abs() < 1e-6 {
        return 0.0;
    }
    let target = b.abs();
    let mut x = target;
    for _ in 0..8 {
        let f = 0.28 * x + 0.72 * x * x * x - target;
        let df = 0.28 + 2.16 * x * x;
        x = (x - f / df).clamp(0.0, 1.0);
    }
    b.signum() * x
}

/// Error returned when parsing serialized clipboard curve text fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurveParseError {
    MissingHeader,
    InvalidKnotLine(usize),
    InvalidMode,
    TooFewKnots,
    TooManyKnots,
}

impl fmt::Display for CurveParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHeader => f.write_str("missing curve clipboard header"),
            Self::InvalidKnotLine(line) => write!(f, "invalid knot on line {line}"),
            Self::InvalidMode => f.write_str("unknown segment mode"),
            Self::TooFewKnots => f.write_str("curve clipboard contains fewer than two knots"),
            Self::TooManyKnots => f.write_str("curve clipboard exceeds maximum knot count"),
        }
    }
}

impl Error for CurveParseError {}

/// One atomic curve mutation suitable for binding directly to an external undo history.
#[derive(Debug, Clone, PartialEq)]
pub struct CurveEdit<T = ()> {
    pub before: CurveModel<T>,
    pub after: CurveModel<T>,
    pub label: &'static str,
}

/// Generic editable curve owning its knots, [`CurveConstraints`], and periodic phase offset.
#[derive(Debug, Clone, PartialEq)]
pub struct CurveModel<T = ()> {
    knots: Vec<Knot<T>>,
    constraints: CurveConstraints,
    phase_offset: f32,
}

impl<T: Tag> CurveModel<T> {
    /// Builds a sanitized curve model from `knots` and `constraints` with zero phase offset.
    #[must_use]
    pub fn new(knots: Vec<Knot<T>>, constraints: CurveConstraints) -> Self {
        let mut model = Self {
            knots,
            constraints,
            phase_offset: 0.0,
        };
        model.sanitize();
        model
    }

    /// The curve's knots.
    #[must_use]
    pub fn knots(&self) -> &[Knot<T>] {
        &self.knots
    }

    /// Number of knots currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.knots.len()
    }

    /// Whether the curve has no knots.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.knots.is_empty()
    }

    /// Active constraints governing this curve.
    #[must_use]
    pub const fn constraints(&self) -> CurveConstraints {
        self.constraints
    }

    /// Periodic phase offset wrapped to `[0.0, 1.0)`.
    #[must_use]
    pub const fn phase_offset(&self) -> f32 {
        self.phase_offset
    }

    /// Fluent builder setting the periodic phase offset wrapped to `[0.0, 1.0)`.
    #[must_use]
    pub fn with_phase_offset(mut self, offset: f32) -> Self {
        if offset.is_finite() {
            self.phase_offset = wrap_phase(offset);
        }
        self
    }

    fn sync_loop_endpoints(&mut self, prefer_last: bool) {
        if self.constraints.linked_loop_endpoints && self.knots.len() >= 2 {
            let last = self.knots.len() - 1;
            let y = if prefer_last {
                self.knots[last].y
            } else {
                self.knots[0].y
            };
            self.knots[0].y = y;
            self.knots[last].y = y;
        }
    }

    /// Restores all invariants (`y_range`, sorting/spacing, endpoints, knot budget).
    pub fn sanitize(&mut self) {
        let c = self.constraints;
        let max_k = c.max_knots.max(c.min_knots).max(2);
        let min_k = c.min_knots.max(2).min(max_k);
        let min_dx = c.effective_min_dx();

        for k in &mut self.knots {
            k.x = if k.x.is_finite() {
                k.x.clamp(0.0, 1.0)
            } else {
                0.0
            };
            k.y = c.clamp_y(k.y);
            k.tension = clamp_f32(k.tension, -1.0, 1.0);
            k.skew = clamp_f32(k.skew, -MAX_SKEW, MAX_SKEW);
        }

        if c.monotonic_x {
            self.knots.sort_by(|a, b| a.x.total_cmp(&b.x));
        }

        if self.knots.len() > max_k {
            self.knots.truncate(max_k);
        }

        if self.knots.is_empty() {
            let mid = c.y_mid();
            self.knots
                .push(Knot::new(0.0, mid, SegmentMode::Linear).tagged(T::default()));
            self.knots
                .push(Knot::new(1.0, mid, SegmentMode::Linear).tagged(T::default()));
        } else if self.knots.len() < min_k {
            let last_y = self.knots.last().map_or_else(|| c.y_mid(), |k| k.y);
            if self.knots.len() == 1 {
                self.knots[0].x = 0.0;
                self.knots
                    .push(Knot::new(1.0, last_y, SegmentMode::Linear).tagged(T::default()));
            }
            while self.knots.len() < min_k {
                let x = (self.knots.len() - 1) as f32 / (min_k - 1) as f32;
                let idx = self.knots.len() - 1;
                self.knots.insert(
                    idx,
                    Knot::new(x, last_y, SegmentMode::Linear).tagged(T::default()),
                );
            }
        }

        if c.pinned_endpoints && self.knots.len() >= 2 {
            self.knots[0].x = 0.0;
            let last = self.knots.len() - 1;
            self.knots[last].x = 1.0;
        }

        if c.monotonic_x && self.knots.len() >= 2 {
            let last = self.knots.len() - 1;
            for i in 1..self.knots.len() {
                let max_here = if c.pinned_endpoints {
                    1.0 - (last - i) as f32 * min_dx
                } else {
                    1.0
                };
                let min_here = (self.knots[i - 1].x + min_dx).min(max_here);
                if self.knots[i].x < min_here {
                    self.knots[i].x = min_here;
                }
            }
            for i in (0..last).rev() {
                let max_here = self.knots[i + 1].x - min_dx;
                if self.knots[i].x > max_here {
                    self.knots[i].x = max_here.max(if c.pinned_endpoints {
                        i as f32 * min_dx
                    } else {
                        0.0
                    });
                }
            }
            if c.pinned_endpoints {
                self.knots[0].x = 0.0;
                self.knots[last].x = 1.0;
            }
        }

        self.phase_offset = wrap_phase(self.phase_offset);
        self.sync_loop_endpoints(false);
    }

    /// Evaluates the curve at normalized position `x` (`0.0..=1.0`), applying `phase_offset`
    /// with `[0.0, 1.0)` wrap when non-zero.
    #[must_use]
    pub fn eval(&self, x: f32) -> f32 {
        if !x.is_finite() {
            return self.eval_raw(0.0);
        }
        if self.phase_offset > 0.0 {
            self.eval_raw(wrap_phase(x + self.phase_offset))
        } else {
            self.eval_raw(x)
        }
    }

    /// Evaluates the curve at unshifted normalized position `x` (`0.0..=1.0`), ignoring
    /// [`Self::phase_offset`].
    #[must_use]
    pub fn eval_raw(&self, x: f32) -> f32 {
        let c = self.constraints;
        let Some(first) = self.knots.first() else {
            return c.y_mid();
        };
        let Some(last) = self.knots.last() else {
            return c.y_mid();
        };
        if self.knots.len() == 1 || !x.is_finite() {
            return c.clamp_y(first.y);
        }
        let x = x.clamp(0.0, 1.0);
        if x <= first.x {
            return c.clamp_y(first.y);
        }
        if x >= last.x {
            return c.clamp_y(last.y);
        }
        let seg = self.segment_at(x);
        let a = self.knots[seg];
        let b = self.knots[seg + 1];
        let span = b.x - a.x;
        if span <= 1e-7 {
            return c.clamp_y(b.y);
        }
        let u = ((x - a.x) / span).clamp(0.0, 1.0);
        let u_skew = if a.skew.abs() < 1e-6 {
            u
        } else {
            unshape(u, a.skew)
        };
        let raw = match a.mode {
            SegmentMode::Linear => a.y + (b.y - a.y) * u,
            SegmentMode::Smooth => a.y + (b.y - a.y) * shape2(u, a.tension, a.skew),
            SegmentMode::Spline => self.spline(seg, shape2(u, a.tension, a.skew)),
            SegmentMode::SCurve => a.y + (b.y - a.y) * half_cosine(u_skew, a.tension),
            SegmentMode::Step => {
                if u >= 1.0 {
                    b.y
                } else {
                    a.y
                }
            }
            SegmentMode::Hold => a.y,
            SegmentMode::Stairs(n) => {
                let steps = f64::from(clamp_steps(n, 2));
                let last_step = steps - 1.0;
                let level = ((f64::from(u_skew) * steps).floor().min(last_step) / last_step) as f32;
                let shaped = if a.tension.abs() < 1e-6 {
                    level
                } else {
                    shape(level, a.tension)
                };
                a.y + (b.y - a.y) * shaped
            }
            SegmentMode::Pulse(n) => {
                let cycles = f64::from(clamp_steps(n, MIN_SEGMENT_STEPS));
                let duty = (0.5 - 0.45 * f64::from(a.tension)).clamp(0.05, 0.95);
                let phase = f64::from(u_skew) * cycles;
                let high = u_skew >= 1.0 || (phase - phase.floor()) >= duty;
                if high { b.y } else { a.y }
            }
            SegmentMode::Sine(n) => {
                let halves = f64::from(2 * u32::from(clamp_steps(n, MIN_SEGMENT_STEPS)) - 1);
                let wave =
                    (0.5 - 0.5 * (std::f64::consts::PI * halves * f64::from(u_skew)).cos()) as f32;
                let shaped = if a.tension.abs() < 1e-6 {
                    wave
                } else {
                    shape(wave, a.tension)
                };
                a.y + (b.y - a.y) * shaped
            }
            SegmentMode::Triangle(n) => {
                let halves = f64::from(u_skew)
                    * f64::from(2 * u32::from(clamp_steps(n, MIN_SEGMENT_STEPS)) - 1);
                let wave = if u_skew >= 1.0 {
                    1.0
                } else {
                    let half = halves.floor();
                    let rise = halves - half;
                    if half.rem_euclid(2.0) < 1.0 {
                        rise as f32
                    } else {
                        (1.0 - rise) as f32
                    }
                };
                let shaped = if a.tension.abs() < 1e-6 {
                    wave
                } else {
                    shape(wave, a.tension)
                };
                a.y + (b.y - a.y) * shaped
            }
            SegmentMode::Brush(brush) => {
                let level = brush.eval_unit(u_skew, a.tension);
                a.y + (b.y - a.y) * level
            }
        };
        c.clamp_y(raw)
    }

    /// Point `u` of the way along spline segment `seg`.
    fn spline(&self, seg: usize, u: f32) -> f32 {
        let (a, b) = (self.knots[seg], self.knots[seg + 1]);
        let span = b.x - a.x;
        let u2 = u * u;
        let blend = u2 * (3.0 - 2.0 * u);
        a.y + (b.y - a.y) * blend
            + span
                * u
                * (1.0 - u)
                * ((1.0 - u) * self.slope(seg, seg) - u * self.slope(seg + 1, seg))
    }

    /// Slope a spline has at `knot`, seen from segment `seg`: a weighted harmonic mean of the
    /// slopes either side (Fritsch-Butland), so it cannot overshoot. An end, or a knot shared
    /// with another kind of segment, takes the slope its own side is heading for.
    fn slope(&self, knot: usize, seg: usize) -> f32 {
        let run = |s: usize| -> Option<(f32, f32)> {
            let (a, b) = (self.knots.get(s)?, self.knots.get(s + 1)?);
            let span = b.x - a.x;
            (a.mode == SegmentMode::Spline && span > 1e-7).then_some((span, (b.y - a.y) / span))
        };
        let Some((h, d)) = run(seg) else { return 0.0 };
        let far = if knot == seg {
            seg.checked_sub(1).and_then(run)
        } else {
            run(seg + 1)
        };
        if let Some((g, e)) = far {
            if d * e <= 0.0 {
                return 0.0;
            }
            let (w, v) = (h + 2.0 * g, 2.0 * h + g);
            // The nearer (shorter) side weighs more.
            return (w + v) / (w / d + v / e);
        }
        // Three-point end slope from this segment and the one after it.
        let near = if knot == seg {
            run(seg + 1)
        } else {
            seg.checked_sub(1).and_then(run)
        };
        let Some((g, e)) = near else { return d };
        let end = ((2.0 * h + g) * d - h * e) / (h + g);
        if end * d <= 0.0 {
            0.0
        } else if end.abs() > 3.0 * d.abs() {
            3.0 * d
        } else {
            end
        }
    }

    /// Index of the segment spanning `x` (`0..knots.len() - 1`).
    #[must_use]
    pub fn segment_at(&self, x: f32) -> usize {
        if self.knots.len() <= 2 {
            return 0;
        }
        let last_seg = self.knots.len() - 2;
        let idx = self.knots.partition_point(|k| k.x <= x);
        idx.saturating_sub(1).min(last_seg)
    }

    /// Inserts a new knot at `(x, y)` (or evaluates the curve at `x` when `y` is `None`).
    /// Returns the inserted index, or `None` when the knot budget is full or spacing cannot fit.
    pub fn insert(&mut self, x: f32, y: Option<f32>, mode: SegmentMode) -> Option<usize> {
        let c = self.constraints;
        if !x.is_finite() || y.is_some_and(|v| !v.is_finite()) {
            return None;
        }
        if self.knots.len() >= c.max_knots.max(2) {
            return None;
        }
        let x = x.clamp(0.0, 1.0);
        let y = c.clamp_y(y.unwrap_or_else(|| self.eval(x)));
        let min_dx = c.effective_min_dx();

        if c.monotonic_x {
            let pos = self.knots.partition_point(|k| k.x <= x);
            let lo = if pos > 0 {
                self.knots[pos - 1].x + min_dx
            } else if c.pinned_endpoints {
                return None;
            } else {
                0.0
            };
            let hi = if pos < self.knots.len() {
                self.knots[pos].x - min_dx
            } else if c.pinned_endpoints {
                return None;
            } else {
                1.0
            };
            if lo > hi {
                return None;
            }
            let clamped_x = x.clamp(lo, hi);
            self.knots
                .insert(pos, Knot::new(clamped_x, y, mode).tagged(T::default()));
            self.sync_loop_endpoints(pos + 1 == self.knots.len());
            Some(pos)
        } else {
            let pos = self.knots.len();
            self.knots.push(Knot::new(x, y, mode).tagged(T::default()));
            Some(pos)
        }
    }

    /// Removes knot `idx` if permitted by `constraints`.
    pub fn remove(&mut self, idx: usize) -> bool {
        let c = self.constraints;
        if idx >= self.knots.len() || self.knots.len() <= c.min_knots.max(2) {
            return false;
        }
        if c.pinned_endpoints && (idx == 0 || idx + 1 == self.knots.len()) {
            return false;
        }
        self.knots.remove(idx);
        self.sync_loop_endpoints(false);
        true
    }

    /// Moves knot `idx` to `(x, y)` while preserving all curve constraints.
    pub fn move_knot(&mut self, idx: usize, x: f32, y: f32) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        let Some(prev) = self.knots.get(idx).copied() else {
            return false;
        };
        let c = self.constraints;
        let last = self.knots.len() - 1;
        let min_dx = c.effective_min_dx();

        let nx = if c.pinned_endpoints && idx == 0 {
            0.0
        } else if c.pinned_endpoints && idx == last {
            1.0
        } else if c.monotonic_x {
            let lo = if idx > 0 {
                self.knots[idx - 1].x + min_dx
            } else {
                0.0
            };
            let hi = if idx < last {
                self.knots[idx + 1].x - min_dx
            } else {
                1.0
            };
            x.clamp(lo, hi.max(lo))
        } else {
            x.clamp(0.0, 1.0)
        };
        let ny = c.clamp_y(y);
        self.knots[idx].x = nx;
        self.knots[idx].y = ny;
        self.sync_loop_endpoints(idx == last);
        (nx - prev.x).abs() > 1e-7 || (ny - prev.y).abs() > 1e-7
    }

    /// Moves a set of knot indices together by `(dx, dy)`, clamping the whole group so relative
    /// spacing stays intact under `monotonic_x` and `pinned_endpoints`.
    pub fn move_group(&mut self, base: &[Knot<T>], indices: &[usize], dx: f32, dy: f32) -> bool {
        if !dx.is_finite() || !dy.is_finite() || base.len() != self.knots.len() {
            return false;
        }
        let mut picked: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| i < base.len())
            .collect();
        if picked.is_empty() {
            return false;
        }
        picked.sort_unstable();
        picked.dedup();
        let c = self.constraints;
        let last = base.len() - 1;
        let (lo_y, hi_y) = c.y_bounds();
        let min_dx = c.effective_min_dx();
        let mut x_lim = [-1.0_f32, 1.0_f32];
        let mut y_lim = [-(hi_y - lo_y), hi_y - lo_y];

        for &i in &picked {
            let k = base[i];
            y_lim[0] = y_lim[0].max(lo_y - k.y);
            y_lim[1] = y_lim[1].min(hi_y - k.y);
            if c.pinned_endpoints && (i == 0 || i == last) {
                x_lim = [0.0, 0.0];
            } else if c.monotonic_x {
                if i == 0 {
                    x_lim[0] = x_lim[0].max(-k.x);
                } else if picked.binary_search(&(i - 1)).is_err() {
                    x_lim[0] = x_lim[0].max((base[i - 1].x - k.x + min_dx).min(0.0));
                }
                if i == last {
                    x_lim[1] = x_lim[1].min(1.0 - k.x);
                } else if picked.binary_search(&(i + 1)).is_err() {
                    x_lim[1] = x_lim[1].min((base[i + 1].x - k.x - min_dx).max(0.0));
                }
            } else {
                x_lim[0] = x_lim[0].max(-k.x);
                x_lim[1] = x_lim[1].min(1.0 - k.x);
            }
        }

        let cdx = dx.clamp(x_lim[0], x_lim[1].max(x_lim[0]));
        let cdy = dy.clamp(y_lim[0], y_lim[1].max(y_lim[0]));

        self.knots.clone_from_slice(base);
        let mut moved = false;
        for &i in &picked {
            let prev = self.knots[i];
            let nx = if c.pinned_endpoints && i == 0 {
                0.0
            } else if c.pinned_endpoints && i == last {
                1.0
            } else {
                (base[i].x + cdx).clamp(0.0, 1.0)
            };
            let ny = c.clamp_y(base[i].y + cdy);
            self.knots[i].x = nx;
            self.knots[i].y = ny;
            moved |= (nx - prev.x).abs() > 1e-7 || (ny - prev.y).abs() > 1e-7;
        }
        self.sync_loop_endpoints(
            picked.binary_search(&last).is_ok() && picked.binary_search(&0).is_err(),
        );
        moved
    }

    /// Sets tension on segment `seg_idx`.
    pub fn set_tension(&mut self, seg_idx: usize, tension: f32) -> bool {
        self.knots
            .get_mut(seg_idx)
            .is_some_and(|k| set_clamped(&mut k.tension, tension, 1.0))
    }

    /// Sets horizontal skew on segment `seg_idx`.
    pub fn set_skew(&mut self, seg_idx: usize, skew: f32) -> bool {
        self.knots
            .get_mut(seg_idx)
            .is_some_and(|k| set_clamped(&mut k.skew, skew, MAX_SKEW))
    }

    /// Sets interpolation mode on segment `seg_idx`.
    pub fn set_mode(&mut self, seg_idx: usize, mode: SegmentMode) -> bool {
        self.knots.get_mut(seg_idx).is_some_and(|k| {
            let changed = k.mode != mode;
            k.mode = mode;
            changed
        })
    }

    /// Resets tension and skew on segment `seg_idx` back to zero.
    pub fn straighten(&mut self, seg_idx: usize) -> bool {
        self.knots.get_mut(seg_idx).is_some_and(|k| {
            let changed = k.tension.abs() > 1e-6 || k.skew.abs() > 1e-6;
            (k.tension, k.skew) = (0.0, 0.0);
            changed
        })
    }

    /// Reflects all knot Y values around the vertical midpoint of `y_range`.
    /// Tension stays unchanged because reflecting Y already negates `b.y - a.y`.
    pub fn invert(&mut self) {
        let (lo, hi) = self.constraints.y_bounds();
        let sum = lo + hi;
        for k in &mut self.knots {
            k.y = self.constraints.clamp_y(sum - k.y);
        }
        self.sanitize();
    }

    /// Mirrors the curve horizontally around `x = 0.5`.
    pub fn reverse(&mut self) {
        if self.knots.is_empty() {
            return;
        }
        let old = self.knots.clone();
        let n = old.len();
        self.knots.clear();
        for i in (0..n).rev() {
            let src = old[i];
            let seg = if i > 0 { old[i - 1] } else { src };
            self.knots.push(Knot {
                x: (1.0 - src.x).clamp(0.0, 1.0),
                y: src.y,
                tension: -seg.tension,
                skew: -seg.skew,
                mode: seg.mode,
                tag: src.tag,
            });
        }
        self.sanitize();
    }
}

impl CurveModel {
    /// Serializes the curve into a deterministic plain-text clipboard format.
    #[must_use]
    pub fn to_clipboard_text(&self) -> String {
        let mut out = String::with_capacity(self.knots.len() * 48 + 48);
        out.push_str(CLIPBOARD_HEADER);
        out.push('\n');
        if self.phase_offset > 0.0 {
            out.push_str(&format!("# phase {:.6}\n", self.phase_offset));
        }
        for k in &self.knots {
            out.push_str(&format!(
                "{:.6} {:.6} {:.6} {:.6} {}\n",
                k.x, k.y, k.tension, k.skew, k.mode
            ));
        }
        out
    }

    /// Parses clipboard text produced by [`Self::to_clipboard_text`] under `constraints`.
    ///
    /// # Errors
    /// Returns [`CurveParseError`] if the header is missing, any knot line is malformed, or fewer
    /// than two knots are present.
    pub fn from_clipboard_text(
        text: &str,
        constraints: CurveConstraints,
    ) -> Result<Self, CurveParseError> {
        let mut lines = text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty());
        let Some((_, header)) = lines.next() else {
            return Err(CurveParseError::MissingHeader);
        };
        if header.trim() != CLIPBOARD_HEADER {
            return Err(CurveParseError::MissingHeader);
        }
        let max_k = constraints.max_knots.max(constraints.min_knots).max(2);
        let mut knots = Vec::new();
        let mut phase_offset = 0.0_f32;
        for (idx, line) in lines {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("# phase ") {
                let parsed = rest
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or(CurveParseError::InvalidKnotLine(idx + 1))?;
                phase_offset = wrap_phase(parsed);
                continue;
            }
            if knots.len() >= max_k {
                return Err(CurveParseError::TooManyKnots);
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() != 5 {
                return Err(CurveParseError::InvalidKnotLine(idx + 1));
            }
            let parse = |s: &str| {
                s.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or(CurveParseError::InvalidKnotLine(idx + 1))
            };
            let (x, y, tension, skew) = (
                parse(parts[0])?,
                parse(parts[1])?,
                parse(parts[2])?,
                parse(parts[3])?,
            );
            let mode = SegmentMode::from_str(parts[4])?;
            knots.push(Knot {
                x,
                y,
                tension,
                skew,
                mode,
                tag: (),
            });
        }
        if knots.len() < 2 {
            return Err(CurveParseError::TooFewKnots);
        }
        Ok(Self::new(knots, constraints).with_phase_offset(phase_offset))
    }
}

/// Simplifies a polyline using the iterative Douglas-Peucker algorithm while keeping endpoints.
#[must_use]
pub fn douglas_peucker(pts: &[[f32; 2]], tol: f32) -> Vec<[f32; 2]> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let tol = tol.max(0.0);
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;

    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = pts[start];
        let b = pts[end];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let seg_len = dx.hypot(dy);
        let mut max_dist = -1.0_f32;
        let mut split = start;
        for (i, &p) in pts.iter().enumerate().take(end).skip(start + 1) {
            let d = if seg_len <= 1e-7 {
                (p[0] - a[0]).hypot(p[1] - a[1])
            } else {
                ((dy * p[0] - dx * p[1] + b[0] * a[1] - b[1] * a[0]).abs()) / seg_len
            };
            if d > max_dist {
                max_dist = d;
                split = i;
            }
        }
        if max_dist > tol && split > start && split < end {
            keep[split] = true;
            stack.push((start, split));
            stack.push((split, end));
        }
    }

    pts.iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}
