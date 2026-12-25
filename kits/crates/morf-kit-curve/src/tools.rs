//! Editing tools, brush shapes, the author grid and freehand strokes.

use std::fmt;
use std::str::FromStr;

use crate::model::{CurveModel, CurveParseError, Knot, SegmentMode, Tag, douglas_peucker, shape};

/// Preset horizontal grid divisions (`0` disables X grid/snap).
pub const GRID_X_PRESETS: [u16; 9] = [0, 2, 3, 4, 6, 8, 12, 16, 32];

/// Preset vertical grid divisions (`0` disables Y grid/snap).
pub const GRID_Y_PRESETS: [u16; 8] = [0, 2, 3, 4, 6, 8, 12, 16];

/// Active interaction tool in the curve editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CurveTool {
    /// Select, drag, marquee, bend segments, and double-click to add/delete knots.
    #[default]
    Points,
    /// Freehand drawing with Douglas-Peucker simplification on release.
    Pen,
}

/// Cell-level brush shape painted across one horizontal grid span `[a, b)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BrushShape {
    /// Flat held plateau at pointer height.
    #[default]
    Flat,
    /// Linear ramp rising from baseline to height.
    RampUp,
    /// Linear ramp falling from height to baseline.
    RampDown,
    /// Rising then falling peak centered in the cell.
    Triangle,
    /// One full smooth sine cycle.
    Sine,
    /// Smooth half-sine arch from baseline to height and back.
    HalfSine,
    /// Exponentially curved rise from baseline to height.
    Exp,
    /// Logarithmic fast-attack rise from baseline to height.
    Log,
    /// Deterministic pseudo-random held step per cell and stroke seed.
    RandomHold,
    /// Deterministic pseudo-random smooth knot per cell and stroke seed.
    SmoothRandom,
}

impl BrushShape {
    /// Short display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        const LABELS: [&str; 10] = [
            "Flat",
            "Ramp Up",
            "Ramp Down",
            "Triangle",
            "Sine",
            "Half Sine",
            "Exp",
            "Log",
            "Random Hold",
            "Smooth Random",
        ];
        LABELS[self as usize]
    }

    /// Stable lowercase identifier used for serialization and clipboard text.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        const SLUGS: [&str; 10] = [
            "flat",
            "ramp_up",
            "ramp_down",
            "triangle",
            "sine",
            "half_sine",
            "exp",
            "log",
            "random_hold",
            "smooth_random",
        ];
        SLUGS[self as usize]
    }

    /// Converts a compact numeric index (`0..10`) to a [`BrushShape`], falling back to
    /// [`Self::Flat`].
    #[must_use]
    pub const fn from_index(index: u8) -> Self {
        match index {
            1 => Self::RampUp,
            2 => Self::RampDown,
            3 => Self::Triangle,
            4 => Self::Sine,
            5 => Self::HalfSine,
            6 => Self::Exp,
            7 => Self::Log,
            8 => Self::RandomHold,
            9 => Self::SmoothRandom,
            _ => Self::Flat,
        }
    }

    /// Compact numeric index matching [`Self::from_index`].
    #[must_use]
    pub const fn to_index(self) -> u8 {
        self as u8
    }

    /// Evaluates this brush shape deterministically on normalized phase `u` (`0.0..=1.0`),
    /// returning a normalized progress value in `0.0..=1.0`.
    ///
    /// For non-random shapes, `tension` (`-1.0..=1.0`) optionally shapes the curvature; for
    /// random shapes, quantized `tension` selects a deterministic seed.
    #[must_use]
    pub fn eval_unit(self, u: f32, tension: f32) -> f32 {
        use std::f32::consts::{PI, TAU};
        let u = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let t = if tension.is_finite() {
            tension.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let seed_base = ((t * 1000.0).round() as i64 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let raw = match self {
            Self::Flat => 0.0,
            Self::RampUp => u,
            Self::RampDown => 1.0 - u,
            Self::Triangle => 1.0 - (2.0 * u - 1.0).abs(),
            Self::Sine => 0.5 + 0.5 * (TAU * u).sin(),
            Self::HalfSine => (PI * u).sin(),
            Self::Exp => shape(u, 0.55),
            Self::Log => shape(u, -0.55),
            Self::RandomHold => {
                let bucket = ((u * 4.0).floor() as u64).min(3);
                unit_hash(seed_base ^ bucket)
            }
            Self::SmoothRandom => {
                let scaled = u * 4.0;
                let idx = (scaled.floor() as u64).min(3);
                let frac = (scaled - scaled.floor()).clamp(0.0, 1.0);
                let a = unit_hash(seed_base ^ idx);
                let b = unit_hash(seed_base ^ (idx + 1));
                let blend = 0.5 - 0.5 * (PI * frac).cos();
                a + (b - a) * blend
            }
        };
        let out = if matches!(self, Self::Flat | Self::RandomHold | Self::SmoothRandom)
            || t.abs() < 1e-6
        {
            raw
        } else {
            shape(raw, t)
        };
        out.clamp(0.0, 1.0)
    }
}

impl fmt::Display for BrushShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.slug())
    }
}

impl FromStr for BrushShape {
    type Err = CurveParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "flat" => Ok(Self::Flat),
            "ramp_up" | "rampup" | "ramp-up" => Ok(Self::RampUp),
            "ramp_down" | "rampdown" | "ramp-down" => Ok(Self::RampDown),
            "triangle" | "tri" => Ok(Self::Triangle),
            "sine" => Ok(Self::Sine),
            "half_sine" | "halfsine" | "half-sine" => Ok(Self::HalfSine),
            "exp" => Ok(Self::Exp),
            "log" => Ok(Self::Log),
            "random_hold" | "randomhold" | "random-hold" => Ok(Self::RandomHold),
            "smooth_random" | "smoothrandom" | "smooth-random" => Ok(Self::SmoothRandom),
            _ => Err(CurveParseError::InvalidMode),
        }
    }
}

/// Deterministic SplitMix64 hash mapped to `0.0..=1.0`.
#[must_use]
const fn unit_hash(mut x: u64) -> f32 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    ((x >> 40) as f64 / ((1u64 << 24) as f64)) as f32
}

/// Authoring grid divisions and snap toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GridSpec {
    /// Number of horizontal grid cells (`0` disables vertical lines and X snapping).
    pub x_divs: u16,
    /// Number of vertical grid rows (`0` disables horizontal lines and Y snapping).
    pub y_divs: u16,
    /// Enables snapping to `x_divs` during drags.
    pub snap_x: bool,
    /// Enables snapping to `y_divs` during drags.
    pub snap_y: bool,
}

impl Default for GridSpec {
    fn default() -> Self {
        Self {
            x_divs: 8,
            y_divs: 4,
            snap_x: true,
            snap_y: false,
        }
    }
}

impl GridSpec {
    /// Creates a grid with snapping disabled on both axes.
    #[must_use]
    pub const fn visual_only(x_divs: u16, y_divs: u16) -> Self {
        Self {
            x_divs,
            y_divs,
            snap_x: false,
            snap_y: false,
        }
    }

    /// Snaps point `[x, y]` to this grid. Passing `bypass = true` leaves it where it is.
    #[must_use]
    pub fn snap(self, [x, y]: [f32; 2], y_range: [f32; 2], bypass: bool) -> [f32; 2] {
        let lo = y_range[0].min(y_range[1]);
        let hi = y_range[0].max(y_range[1]).max(lo + 1e-6);
        let to = |at: f32, on: bool, divs: u16| {
            if bypass || !on || divs == 0 {
                return at;
            }
            let divs = f32::from(divs);
            ((at * divs).round() / divs).clamp(0.0, 1.0)
        };
        let y = y.clamp(lo, hi);
        let snapped = to((y - lo) / (hi - lo), self.snap_y, self.y_divs);
        let free = bypass || !self.snap_y || self.y_divs == 0;
        [
            to(x.clamp(0.0, 1.0), self.snap_x, self.x_divs),
            if free { y } else { lo + (hi - lo) * snapped },
        ]
    }

    /// Number of horizontal painting cells (falls back to `8` when `x_divs == 0`).
    #[must_use]
    pub const fn paint_cells(self) -> usize {
        if self.x_divs == 0 {
            8
        } else {
            self.x_divs as usize
        }
    }
}

/// Simplifies a recorded freehand pen stroke with Douglas-Peucker and splices it into `initial`
/// over the stroke's X span while respecting `initial.constraints()`.
#[must_use]
pub(crate) fn fit_pen_stroke<T: Tag>(
    initial: &CurveModel<T>,
    raw_points: &[[f32; 2]],
    tolerance: f32,
) -> CurveModel<T> {
    let c = initial.constraints();
    let mut pts: Vec<[f32; 2]> = raw_points
        .iter()
        .copied()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .map(|[x, y]| [x.clamp(0.0, 1.0), c.clamp_y(y)])
        .collect();
    if pts.is_empty() {
        return initial.clone();
    }
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]));

    let mut dedup: Vec<[f32; 2]> = Vec::with_capacity(pts.len());
    let eps = c.effective_min_dx();
    for p in pts {
        if let Some(last) = dedup.last_mut()
            && (p[0] - last[0]).abs() < eps
        {
            *last = p;
            continue;
        }
        dedup.push(p);
    }

    let simplified = douglas_peucker(&dedup, tolerance);
    let Some(first) = simplified.first().copied() else {
        return initial.clone();
    };
    let last = simplified.last().copied().unwrap_or(first);

    let outside: Vec<Knot<T>> = initial
        .knots()
        .iter()
        .copied()
        .filter(|k| k.x < first[0] || k.x > last[0])
        .collect();
    let budget = c.max_knots.max(2).saturating_sub(outside.len());
    if budget == 0 {
        return initial.clone();
    }
    let sampled: Vec<[f32; 2]> = if simplified.len() > budget {
        if budget == 1 {
            vec![simplified[0]]
        } else {
            (0..budget)
                .map(|i| simplified[i * (simplified.len() - 1) / (budget - 1)])
                .collect()
        }
    } else {
        simplified
    };

    let mut next_knots = outside;
    for [x, y] in sampled {
        next_knots.push(Knot::new(x, y, SegmentMode::Linear).tagged(T::default()));
    }
    next_knots.sort_by(|a, b| a.x.total_cmp(&b.x));
    CurveModel::new(next_knots, c)
}
