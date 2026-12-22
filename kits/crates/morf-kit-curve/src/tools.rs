//! Editing tools (`POINTS | PEN | BRUSH | STEP`), cell brushes, author grid, active snap guides,
//! and freehand pen stroke simplification.

use std::fmt;
use std::str::FromStr;

use crate::model::{CurveModel, CurveParseError, Knot, SegmentMode, douglas_peucker, shape};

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
    /// Paint a [`BrushShape`] into crossed horizontal grid cells.
    Brush,
    /// Paint flat step plateaus into crossed horizontal grid cells.
    Step,
}

impl CurveTool {
    /// Short display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Points => "Points",
            Self::Pen => "Pen",
            Self::Brush => "Brush",
            Self::Step => "Step",
        }
    }

    const fn flag(self) -> u8 {
        1 << (self as u8)
    }
}

/// Bitflag set declaring which tools an editor instance enables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tools(u8);

impl Tools {
    /// Point and segment manipulation tool.
    pub const POINTS: Self = Self(1 << 0);
    /// Freehand pen drawing tool.
    pub const PEN: Self = Self(1 << 1);
    /// Grid cell brush painting tool.
    pub const BRUSH: Self = Self(1 << 2);
    /// Grid step painting tool.
    pub const STEP: Self = Self(1 << 3);

    /// All four tools enabled.
    #[must_use]
    pub const fn all() -> Self {
        Self(Self::POINTS.0 | Self::PEN.0 | Self::BRUSH.0 | Self::STEP.0)
    }

    /// Combines two tool sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether `tool` is enabled in this set.
    #[must_use]
    pub const fn contains(self, tool: CurveTool) -> bool {
        (self.0 & tool.flag()) != 0
    }

    /// Returns the enabled tools in canonical order.
    #[must_use]
    pub fn iter(self) -> Vec<CurveTool> {
        use CurveTool::*;
        [Points, Pen, Brush, Step]
            .into_iter()
            .filter(|&t| self.contains(t))
            .collect()
    }
}

impl Default for Tools {
    fn default() -> Self {
        Self::all()
    }
}

impl std::ops::BitOr for Tools {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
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
    /// All brush shapes in display order.
    pub const ALL: [Self; 10] = [
        Self::Flat,
        Self::RampUp,
        Self::RampDown,
        Self::Triangle,
        Self::Sine,
        Self::HalfSine,
        Self::Exp,
        Self::Log,
        Self::RandomHold,
        Self::SmoothRandom,
    ];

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

    /// Generates knots representing this brush shape across cell `[a, b)` between `base` and
    /// `height`. `seed` drives deterministic variation for random brushes.
    #[must_use]
    pub fn cell_knots(self, [a, b]: [f32; 2], base: f32, height: f32, seed: u64) -> Vec<Knot> {
        let span = (b - a).max(1e-4);
        let at = |frac: f32| a + span * frac;
        let rand_y = || base + (height - base) * unit_hash(seed);
        use SegmentMode::{Hold, Linear, SCurve, Smooth};
        let k = Knot::new;
        match self {
            Self::Flat => vec![k(a, height, Hold)],
            Self::RampUp => vec![k(a, base, Linear), k(at(0.99), height, Hold)],
            Self::RampDown => vec![k(a, height, Linear), k(at(0.99), base, Hold)],
            Self::Triangle => vec![
                k(a, base, Linear),
                k(at(0.5), height, Linear),
                k(at(0.99), base, Hold),
            ],
            Self::Sine => {
                let mid = 0.5 * (base + height);
                vec![
                    k(a, mid, SCurve),
                    k(at(0.25), height, SCurve),
                    k(at(0.75), base, SCurve),
                    k(at(0.99), mid, Hold),
                ]
            }
            Self::HalfSine => vec![
                k(a, base, SCurve),
                k(at(0.5), height, SCurve),
                k(at(0.99), base, Hold),
            ],
            Self::Exp => vec![
                k(a, base, Smooth).with_tension(0.55),
                k(at(0.99), height, Hold),
            ],
            Self::Log => vec![
                k(a, base, Smooth).with_tension(-0.55),
                k(at(0.99), height, Hold),
            ],
            Self::RandomHold => vec![k(a, rand_y(), Hold)],
            Self::SmoothRandom => vec![k(a, rand_y(), SCurve)],
        }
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

/// Active snap guide coordinates emitted while a gesture snaps to the grid.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SnapGuides {
    /// Snapped normalized X line, if active.
    pub x: Option<f32>,
    /// Snapped Y line in `y_range`, if active.
    pub y: Option<f32>,
}

impl SnapGuides {
    /// Whether either axis guide is visible.
    #[must_use]
    pub const fn is_active(self) -> bool {
        self.x.is_some() || self.y.is_some()
    }

    /// Clears both active guides.
    pub const fn clear(&mut self) {
        self.x = None;
        self.y = None;
    }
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

    /// Snaps point `[x, y]` against this grid, returning the snapped coordinate and any active
    /// [`SnapGuides`]. Passing `bypass = true` disables snapping for this call.
    #[must_use]
    pub fn snap(self, [x, y]: [f32; 2], y_range: [f32; 2], bypass: bool) -> ([f32; 2], SnapGuides) {
        let lo = y_range[0].min(y_range[1]);
        let hi = y_range[0].max(y_range[1]).max(lo + 1e-6);
        let mut out_x = x.clamp(0.0, 1.0);
        let mut out_y = y.clamp(lo, hi);
        let mut guides = SnapGuides::default();

        if !bypass && self.snap_x && self.x_divs > 0 {
            let divs = f32::from(self.x_divs);
            out_x = ((out_x * divs).round() / divs).clamp(0.0, 1.0);
            guides.x = Some(out_x);
        }
        if !bypass && self.snap_y && self.y_divs > 0 {
            let divs = f32::from(self.y_divs);
            let norm = ((out_y - lo) / (hi - lo)).clamp(0.0, 1.0);
            let snapped_norm = ((norm * divs).round() / divs).clamp(0.0, 1.0);
            out_y = lo + (hi - lo) * snapped_norm;
            guides.y = Some(out_y);
        }
        ([out_x, out_y], guides)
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

    /// Span `[start_x, end_x]` of horizontal cell `cell_idx`.
    #[must_use]
    pub fn cell_bounds(self, cell_idx: usize) -> [f32; 2] {
        let n = self.paint_cells() as f32;
        let i = (cell_idx.min(self.paint_cells().saturating_sub(1))) as f32;
        [i / n, (i + 1.0) / n]
    }
}

/// Paints each occupied cell in `cells` onto `initial`, preserving knots outside the painted
/// cells and adding edge anchors so untouched preceding segments never slide across the boundary.
/// Returns `None` if the resulting knot count exceeds `initial.constraints().max_knots`.
#[must_use]
pub fn paint_cells(
    initial: &CurveModel,
    cells: &[Option<(BrushShape, f32, u64)>],
    grid: GridSpec,
    base_y: f32,
) -> Option<CurveModel> {
    let c = initial.constraints();
    let n_cells = grid.paint_cells();
    let mut painted = vec![false; n_cells];
    for (i, slot) in cells.iter().enumerate().take(n_cells) {
        painted[i] = slot.is_some();
    }
    if !painted.iter().any(|&p| p) {
        return Some(initial.clone());
    }

    let is_painted_x = |x: f32| {
        for (i, &p) in painted.iter().enumerate() {
            if p {
                let [a, b] = grid.cell_bounds(i);
                if x >= a && (x < b || (i + 1 == n_cells && x <= 1.0)) {
                    return true;
                }
            }
        }
        false
    };

    let mut knots: Vec<Knot> = initial
        .knots()
        .iter()
        .copied()
        .filter(|k| !is_painted_x(k.x))
        .collect();

    let last_cell_painted = painted.last().copied().unwrap_or(false);
    let mut last_value = base_y;

    for (i, &cell) in cells.iter().enumerate().take(n_cells) {
        let Some((shape, height, seed)) = cell else {
            continue;
        };
        let [a, b] = grid.cell_bounds(i);
        let prev_painted = i > 0 && painted[i - 1];
        if a > 0.0 && !prev_painted {
            let edge_x = (a - c.effective_min_dx() * 2.0).max(0.0);
            knots.push(Knot::new(edge_x, initial.eval(edge_x), SegmentMode::Hold));
        }
        let cell_knots = shape.cell_knots([a, b], base_y, c.clamp_y(height), seed);
        if let Some(last) = cell_knots.last() {
            last_value = last.y;
        }
        knots.extend(cell_knots);
        let next_painted = i + 1 < n_cells && painted[i + 1];
        if b < 1.0 && !next_painted {
            knots.push(Knot::new(b, initial.eval(b), SegmentMode::Linear));
        }
    }

    if c.pinned_endpoints {
        if !knots.iter().any(|k| k.x <= 1e-6) {
            let y0 = if painted[0] {
                knots
                    .iter()
                    .min_by(|a, b| a.x.total_cmp(&b.x))
                    .map_or(base_y, |k| k.y)
            } else {
                initial.eval(0.0)
            };
            knots.push(Knot::new(0.0, y0, SegmentMode::Linear));
        }
        if !knots.iter().any(|k| k.x >= 1.0 - 1e-6) {
            let y1 = if last_cell_painted {
                last_value
            } else {
                initial.eval(1.0)
            };
            knots.push(Knot::new(1.0, y1, SegmentMode::Linear));
        }
    }

    knots.sort_by(|a, b| a.x.total_cmp(&b.x));
    if knots.len() > c.max_knots.max(2) {
        return None;
    }
    Some(CurveModel::new(knots, c))
}

/// Simplifies a recorded freehand pen stroke with Douglas-Peucker and splices it into `initial`
/// over the stroke's X span while respecting `initial.constraints()`.
#[must_use]
pub fn fit_pen_stroke(initial: &CurveModel, raw_points: &[[f32; 2]], tolerance: f32) -> CurveModel {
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

    let outside: Vec<Knot> = initial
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
        next_knots.push(Knot::new(x, y, SegmentMode::Linear));
    }
    next_knots.sort_by(|a, b| a.x.total_cmp(&b.x));
    CurveModel::new(next_knots, c)
}
