//! Semantic snapping and soft detents for normalized `0..=1` controls.
//!
//! A [`SnapSpec`] separates soft resting detents (sticky landmarks while dragging normally) from
//! coarse snap grids (quantized musical/engineering stops while holding Ctrl/Cmd). Holding Alt
//! bypasses both so fine values right beside a detent remain reachable.

use std::borrow::Cow;

use crate::value_core;

/// Default capture radius for resting detents in normalized `0..=1` travel (~5 px on a 160 px
/// knob throw: noticeable without trapping adjacent values).
pub const DEFAULT_CAPTURE_RADIUS: f64 = 0.04;

/// Maximum number of ticks [`coarse_ticks`] emits before treating a grid as too dense to paint.
pub const MAX_COARSE_TICKS: usize = 48;

/// Coarse snap grid applied in plain or normalized space when holding the coarse modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SnapGrid {
    /// No coarse grid (only explicit detents snap when coarse is held).
    #[default]
    None,
    /// Evenly spaced divisions across the normalized `0..=1` range.
    LinearDivisions(u16),
    /// 1-2-5 per decade (`10, 20, 50, 100, ...`), suited for frequency and time controls.
    Decades125,
    /// Third-octave frequency steps anchored at `1 kHz`.
    CutoffThirdOctave,
    /// Musical filter resonance landmarks (`0.5, 0.707, 1, 2, 4, 8, 16, 32`).
    FilterQ,
    /// 3 dB increments (`..., -6, -3, 0, +3, +6, ...`).
    Db3,
    /// 3 dB increments mapped into linear amplitude (`0.0` preserved).
    LinearGain3Db,
    /// Musical pitch landmarks: octaves, fourths, and fifths (`0, 5, 7` semitones per octave).
    PitchLandmarks,
    /// Whole semitones (`1 st` increments).
    Semitones,
    /// Ten-cent increments (`10 ct`).
    Cents10,
    /// 1/24-cycle phase increments (`15°` over `0..=1`).
    Phase24,
    /// 15-degree angle increments.
    Degrees15,
    /// 6 dB/oct filter slope increments.
    Slope6Db,
    /// Powers of two (`0, 1, 2, 4, ..., 1024`), suited for ratios and divisors.
    PowersOfTwo,
    /// Standard polyphony / unison voice counts (`1..=64`).
    Voices,
    /// 5% increments (`0.05` on normalized `0..=1` / `-1..=1` ranges, `5.0` on `0..=100` ranges).
    Percent5,
}

/// Static detents and coarse grid attached to a control.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapSpec {
    /// Plain-space landmarks that attract the pointer at rest and serve as coarse snap stops.
    pub detents: Cow<'static, [f64]>,
    /// Coarse snap grid active when holding Ctrl/Cmd.
    pub grid: SnapGrid,
    /// Resting capture half-width in normalized `0..=1` space.
    pub capture_radius: f64,
}

impl Default for SnapSpec {
    fn default() -> Self {
        Self {
            detents: Cow::Borrowed(&[]),
            grid: SnapGrid::None,
            capture_radius: DEFAULT_CAPTURE_RADIUS,
        }
    }
}

impl SnapSpec {
    /// Creates a spec with `grid`, no resting detents, and [`DEFAULT_CAPTURE_RADIUS`].
    #[must_use]
    pub const fn new(grid: SnapGrid) -> Self {
        Self {
            detents: Cow::Borrowed(&[]),
            grid,
            capture_radius: DEFAULT_CAPTURE_RADIUS,
        }
    }

    /// Replaces the plain-space resting detents.
    #[must_use]
    pub fn detents(mut self, detents: impl Into<Cow<'static, [f64]>>) -> Self {
        self.detents = detents.into();
        self
    }

    /// Overrides the normalized capture radius for resting detents.
    #[must_use]
    pub const fn capture_radius(mut self, radius: f64) -> Self {
        self.capture_radius = radius;
        self
    }

    /// Preset for decibel controls (`Db3` grid, plus a `0 dB` detent when `0` is strictly inside
    /// the range).
    #[must_use]
    pub fn db(min: f64, max: f64) -> Self {
        Self::new(SnapGrid::Db3).with_zero_detent_if_bipolar(min, max)
    }

    /// Preset for frequency controls (`Decades125`).
    #[must_use]
    pub const fn hz() -> Self {
        Self::new(SnapGrid::Decades125)
    }

    /// Preset for filter cutoff controls (`CutoffThirdOctave`).
    #[must_use]
    pub const fn cutoff() -> Self {
        Self::new(SnapGrid::CutoffThirdOctave)
    }

    /// Preset for time (`ms` / `s`) controls (`Decades125`).
    #[must_use]
    pub const fn time() -> Self {
        Self::new(SnapGrid::Decades125)
    }

    /// Preset for percentage controls (`Percent5`, with a `0` detent when bipolar).
    #[must_use]
    pub fn percent(min: f64, max: f64) -> Self {
        Self::new(SnapGrid::Percent5).with_zero_detent_if_bipolar(min, max)
    }

    /// Preset for pan controls (`Percent5` with a center `0.0` detent).
    #[must_use]
    pub const fn pan() -> Self {
        Self {
            detents: Cow::Borrowed(&[0.0]),
            grid: SnapGrid::Percent5,
            capture_radius: DEFAULT_CAPTURE_RADIUS,
        }
    }

    /// Preset for bipolar unitless ranges such as `[-1, 1]` (`LinearDivisions(20)` with a `0.0`
    /// center detent).
    #[must_use]
    pub const fn bipolar_unit() -> Self {
        Self {
            detents: Cow::Borrowed(&[0.0]),
            grid: SnapGrid::LinearDivisions(20),
            capture_radius: DEFAULT_CAPTURE_RADIUS,
        }
    }

    /// Preset for semitone controls (`Semitones`, with a `0 st` detent when bipolar).
    #[must_use]
    pub fn semitones(min: f64, max: f64) -> Self {
        Self::new(SnapGrid::Semitones).with_zero_detent_if_bipolar(min, max)
    }

    /// Preset for cent controls (`Cents10`, with a `0 ct` detent when bipolar).
    #[must_use]
    pub fn cents(min: f64, max: f64) -> Self {
        Self::new(SnapGrid::Cents10).with_zero_detent_if_bipolar(min, max)
    }

    /// Infers a sensible [`SnapSpec`] from a unit string (`"dB"`, `"Hz"`, `"ms"`, `"s"`, `"%"`,
    /// `"st"`, `"ct"`, `"pan"`, `"deg"`, `"°"`, `"dB/oct"`, `":1"`, `"phase"`, or `""`) and plain
    /// bounds `[min, max]`.
    #[must_use]
    pub fn from_unit(unit: &str, min: f64, max: f64) -> Self {
        match unit.trim() {
            "dB" | "db" | "Db" => Self::db(min, max),
            "Hz" | "hz" => Self::hz(),
            "ms" | "s" => Self::time(),
            "%" => Self::percent(min, max),
            "st" => Self::semitones(min, max),
            "ct" | "cents" => Self::cents(min, max),
            "pan" | "Pan" => Self::pan(),
            "deg" | "°" => Self::new(SnapGrid::Degrees15).with_zero_detent_if_bipolar(min, max),
            "dB/oct" => Self::new(SnapGrid::Slope6Db),
            ":1" => Self::new(SnapGrid::PowersOfTwo),
            "phase" => Self::new(SnapGrid::Phase24).with_zero_detent_if_bipolar(min, max),
            _ if min < 0.0 && max > 0.0 => Self::bipolar_unit(),
            _ => Self::new(SnapGrid::LinearDivisions(12)),
        }
    }

    fn with_zero_detent_if_bipolar(mut self, min: f64, max: f64) -> Self {
        if min < 0.0 && max > 0.0 {
            self.detents = Cow::Borrowed(&[0.0]);
        }
        self
    }
}

/// How [`snap_norm`] resolved the pointer's normalized position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SnapMode {
    /// Free continuous motion (or detents bypassed via Alt).
    #[default]
    Free,
    /// Captured by a resting detent within [`SnapSpec::capture_radius`].
    Detent,
    /// Quantized to the coarse snap grid or coarse detent set (Ctrl/Cmd held).
    Grid,
}

/// Output of [`snap_norm`]: the landed normalized value and which mode produced it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapOutcome {
    pub norm: f64,
    pub mode: SnapMode,
}

/// Resolves snapping for normalized `norm` given plain/norm conversions and `spec`.
///
/// - `bypass_detents` (Alt): returns `Free` with no detent or grid applied.
/// - `coarse` (Ctrl/Cmd): snaps to `spec.grid` and/or `spec.detents`, returning `Grid`.
/// - Otherwise: sticks to the nearest detent within `spec.capture_radius`, returning `Detent`,
///   or passes through as `Free`.
#[must_use]
pub fn snap_norm(
    norm: f64,
    to_plain: impl Fn(f64) -> f64,
    to_norm: impl Fn(f64) -> f64,
    spec: &SnapSpec,
    coarse: bool,
    bypass_detents: bool,
) -> SnapOutcome {
    let norm = value_core::snap(norm, 0);
    if bypass_detents {
        return SnapOutcome {
            norm,
            mode: SnapMode::Free,
        };
    }

    if coarse {
        let mut best: Option<(f64, f64)> = None;
        let consider = |candidate: f64, best: &mut Option<(f64, f64)>| {
            let candidate = value_core::snap(candidate, 0);
            let dist = (candidate - norm).abs();
            if best.is_none_or(|(_, d)| dist < d) {
                *best = Some((candidate, dist));
            }
        };

        if spec.grid != SnapGrid::None {
            let lo = to_plain(0.0);
            let hi = to_plain(1.0);
            let grid_norm = match spec.grid {
                SnapGrid::LinearDivisions(0) => None,
                SnapGrid::LinearDivisions(divs) => {
                    let d = f64::from(divs);
                    Some(((norm * d).round() / d).clamp(0.0, 1.0))
                }
                grid => {
                    let plain = to_plain(norm);
                    let snapped_plain = snap_plain_grid(plain, lo, hi, grid);
                    Some(value_core::snap(to_norm(snapped_plain), 0))
                }
            };
            if let Some(n) = grid_norm {
                consider(n, &mut best);
            }
        }

        for &detent in spec.detents.iter() {
            if detent.is_finite() {
                let n = to_norm(detent);
                if (0.0..=1.0).contains(&n) {
                    consider(n, &mut best);
                }
            }
        }

        return match best {
            Some((landed, _)) => SnapOutcome {
                norm: landed,
                mode: SnapMode::Grid,
            },
            None => SnapOutcome {
                norm,
                mode: SnapMode::Free,
            },
        };
    }

    if !spec.detents.is_empty() && spec.capture_radius.is_finite() && spec.capture_radius > 0.0 {
        let mut nearest_detent: Option<(f64, f64)> = None;
        for &detent in spec.detents.iter() {
            if !detent.is_finite() {
                continue;
            }
            let n = to_norm(detent);
            if !(0.0..=1.0).contains(&n) {
                continue;
            }
            let dist = (n - norm).abs();
            if dist <= spec.capture_radius && nearest_detent.is_none_or(|(_, d)| dist < d) {
                nearest_detent = Some((n, dist));
            }
        }
        if let Some((landed, _)) = nearest_detent {
            return SnapOutcome {
                norm: landed,
                mode: SnapMode::Detent,
            };
        }
    }

    SnapOutcome {
        norm,
        mode: SnapMode::Free,
    }
}

/// Normalized tick positions (`0.0..=1.0`, strictly ascending) that a coarse drag can land on.
///
/// Sampled directly through [`snap_norm`] with `coarse = true`, guaranteeing every painted tick
/// is a fixed point of the coarse snap grid. Returns an empty `Vec` when no coarse grid/detents
/// exist or the grid exceeds [`MAX_COARSE_TICKS`].
#[must_use]
pub fn coarse_ticks(
    to_plain: impl Fn(f64) -> f64,
    to_norm: impl Fn(f64) -> f64,
    spec: &SnapSpec,
) -> Vec<f32> {
    const SAMPLES: u16 = 1024;
    if spec.grid == SnapGrid::None && spec.detents.is_empty() {
        return Vec::new();
    }
    let mut ticks: Vec<f32> = Vec::new();
    for i in 0..=SAMPLES {
        let sample = f64::from(i) / f64::from(SAMPLES);
        let outcome = snap_norm(sample, &to_plain, &to_norm, spec, true, false);
        if outcome.mode != SnapMode::Grid {
            continue;
        }
        let landed = outcome.norm.clamp(0.0, 1.0) as f32;
        if ticks.last().is_none_or(|&last| landed - last > 1e-3) {
            ticks.push(landed);
            if ticks.len() > MAX_COARSE_TICKS {
                return Vec::new();
            }
        }
    }
    ticks
}

fn snap_plain_grid(value: f64, lo: f64, hi: f64, grid: SnapGrid) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let (min, max) = if lo <= hi { (lo, hi) } else { (hi, lo) };
    let snapped = match grid {
        SnapGrid::None | SnapGrid::LinearDivisions(_) => value,
        SnapGrid::Decades125 => snap_125(value),
        SnapGrid::CutoffThirdOctave if value > 0.0 => {
            1_000.0 * 2.0_f64.powf((3.0 * (value / 1_000.0).log2()).round() / 3.0)
        }
        SnapGrid::CutoffThirdOctave => value,
        SnapGrid::FilterQ => nearest(value, &[0.5, 0.707, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0]),
        SnapGrid::Db3 => snap_step(value, 3.0),
        SnapGrid::LinearGain3Db if value > 0.0 => {
            10.0_f64.powf(snap_step(20.0 * value.log10(), 3.0) / 20.0)
        }
        SnapGrid::LinearGain3Db => 0.0,
        SnapGrid::PitchLandmarks => snap_pitch_landmark(value),
        SnapGrid::Semitones => value.round(),
        SnapGrid::Cents10 => snap_step(value, 10.0),
        SnapGrid::Phase24 => snap_step(value, 1.0 / 24.0),
        SnapGrid::Degrees15 => snap_step(value, 15.0),
        SnapGrid::Slope6Db => snap_step(value, 6.0),
        SnapGrid::PowersOfTwo => nearest(
            value,
            &[
                0.0, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1_024.0,
            ],
        ),
        SnapGrid::Voices => nearest(
            value,
            &[
                1.0, 2.0, 3.0, 4.0, 5.0, 7.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0, 64.0,
            ],
        ),
        SnapGrid::Percent5 => {
            let step = if (max - min).abs() <= 2.5 { 0.05 } else { 5.0 };
            snap_step(value, step)
        }
    };
    if min.is_finite() && max.is_finite() && max > min {
        snapped.clamp(min, max)
    } else {
        snapped
    }
}

fn snap_step(value: f64, step: f64) -> f64 {
    (value / step).round() * step
}

fn snap_pitch_landmark(value: f64) -> f64 {
    let base_octave = (value / 12.0).round();
    let mut points = [0.0; 9];
    let mut idx = 0;
    for oct_offset in [-1.0, 0.0, 1.0] {
        let octave = base_octave + oct_offset;
        for semi in [0.0, 5.0, 7.0] {
            points[idx] = octave * 12.0 + semi;
            idx += 1;
        }
    }
    nearest(value, &points)
}

fn snap_125(value: f64) -> f64 {
    if value <= 0.0 {
        return value;
    }
    let scale = 10.0_f64.powf(value.log10().floor());
    nearest(value, &[scale, scale * 2.0, scale * 5.0, scale * 10.0])
}

fn nearest(value: f64, points: &[f64]) -> f64 {
    let Some((&first, rest)) = points.split_first() else {
        return value;
    };
    rest.iter().copied().fold(first, |best, point| {
        if (value - point).abs() < (value - best).abs() {
            point
        } else {
            best
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lin(min: f64, max: f64) -> (impl Fn(f64) -> f64, impl Fn(f64) -> f64) {
        (
            move |n: f64| min + n.clamp(0.0, 1.0) * (max - min),
            move |p: f64| ((p - min) / (max - min)).clamp(0.0, 1.0),
        )
    }

    fn log_map(min: f64, max: f64) -> (impl Fn(f64) -> f64, impl Fn(f64) -> f64) {
        (
            move |n: f64| min * (max / min).powf(n.clamp(0.0, 1.0)),
            move |p: f64| (p.clamp(min, max) / min).ln() / (max / min).ln(),
        )
    }

    #[test]
    fn resting_detent_captures_within_radius_and_alt_bypasses() {
        let (to_plain, to_norm) = lin(-1.0, 1.0);
        let spec = SnapSpec::bipolar_unit();

        let near = snap_norm(0.52, &to_plain, &to_norm, &spec, false, false);
        assert_eq!(near.mode, SnapMode::Detent);
        assert!((near.norm - 0.5).abs() < 1e-9);

        let bypassed = snap_norm(0.52, &to_plain, &to_norm, &spec, false, true);
        assert_eq!(bypassed.mode, SnapMode::Free);
        assert!((bypassed.norm - 0.52).abs() < 1e-9);

        let outside = snap_norm(0.60, &to_plain, &to_norm, &spec, false, false);
        assert_eq!(outside.mode, SnapMode::Free);
        assert!((outside.norm - 0.60).abs() < 1e-9);
    }

    /// Law: every tick emitted by `coarse_ticks` is a fixed point of `snap_norm(..., coarse=true)`,
    /// and every coarse drag lands on one of those ticks.
    #[test]
    fn coarse_ticks_are_exact_fixed_points_of_snap_norm() {
        type MapFn = Box<dyn Fn(f64) -> f64>;
        let cases: Vec<(&str, MapFn, MapFn, SnapSpec)> = vec![
            {
                let (p, n) = lin(0.0, 1.0);
                (
                    "percent_unit",
                    Box::new(p),
                    Box::new(n),
                    SnapSpec::percent(0.0, 1.0),
                )
            },
            {
                let (p, n) = lin(0.0, 100.0);
                (
                    "percent_100",
                    Box::new(p),
                    Box::new(n),
                    SnapSpec::percent(0.0, 100.0),
                )
            },
            {
                let (p, n) = lin(-24.0, 24.0);
                ("db", Box::new(p), Box::new(n), SnapSpec::db(-24.0, 24.0))
            },
            {
                let (p, n) = log_map(20.0, 20_000.0);
                ("cutoff", Box::new(p), Box::new(n), SnapSpec::cutoff())
            },
            {
                let (p, n) = log_map(1.0, 10_000.0);
                ("time_ms", Box::new(p), Box::new(n), SnapSpec::time())
            },
            {
                let (p, n) = log_map(0.5, 32.0);
                (
                    "filter_q",
                    Box::new(p),
                    Box::new(n),
                    SnapSpec::new(SnapGrid::FilterQ),
                )
            },
            {
                let (p, n) = lin(-24.0, 24.0);
                (
                    "pitch_landmarks",
                    Box::new(p),
                    Box::new(n),
                    SnapSpec::new(SnapGrid::PitchLandmarks),
                )
            },
            {
                let (p, n) = lin(-1.0, 1.0);
                (
                    "bipolar_unit",
                    Box::new(p),
                    Box::new(n),
                    SnapSpec::bipolar_unit(),
                )
            },
            {
                let (p, n) = lin(0.0, 360.0);
                (
                    "degrees15",
                    Box::new(p),
                    Box::new(n),
                    SnapSpec::new(SnapGrid::Degrees15),
                )
            },
            {
                let (p, n) = lin(1.0, 64.0);
                (
                    "voices",
                    Box::new(p),
                    Box::new(n),
                    SnapSpec::new(SnapGrid::Voices),
                )
            },
        ];

        for (label, to_plain, to_norm, spec) in cases {
            let ticks = coarse_ticks(&*to_plain, &*to_norm, &spec);
            assert!(ticks.len() >= 2, "{label}: expected at least 2 ticks");
            assert!(
                ticks.len() <= MAX_COARSE_TICKS,
                "{label}: exceeded MAX_COARSE_TICKS"
            );
            assert!(
                ticks.windows(2).all(|w| w[0] < w[1]),
                "{label}: ticks must be strictly ascending"
            );

            for &tick in &ticks {
                let out = snap_norm(f64::from(tick), &*to_plain, &*to_norm, &spec, true, false);
                assert_eq!(out.mode, SnapMode::Grid, "{label}: tick {tick} mode");
                assert!(
                    (out.norm as f32 - tick).abs() < 1e-3,
                    "{label}: tick {tick} drifted to {}",
                    out.norm
                );
            }

            for i in 0..=97 {
                let sample = f64::from(i) / 97.0;
                let landed =
                    snap_norm(sample, &*to_plain, &*to_norm, &spec, true, false).norm as f32;
                assert!(
                    ticks.iter().any(|&t| (t - landed).abs() < 1e-3),
                    "{label}: sample {sample} landed off-tick at {landed} (ticks={ticks:?})"
                );
            }
        }
    }

    #[test]
    fn from_unit_covers_common_audio_units_and_bipolar_unitless() {
        assert_eq!(SnapSpec::from_unit("dB", -24.0, 12.0).grid, SnapGrid::Db3);
        assert_eq!(
            SnapSpec::from_unit("dB", -24.0, 12.0).detents.as_ref(),
            &[0.0]
        );
        assert_eq!(
            SnapSpec::from_unit("ms", 1.0, 2000.0).grid,
            SnapGrid::Decades125
        );
        assert_eq!(
            SnapSpec::from_unit("Hz", 20.0, 20_000.0).grid,
            SnapGrid::Decades125
        );
        assert_eq!(SnapSpec::from_unit("%", 0.0, 1.0).grid, SnapGrid::Percent5);
        assert_eq!(
            SnapSpec::from_unit("st", -12.0, 12.0).grid,
            SnapGrid::Semitones
        );
        assert_eq!(
            SnapSpec::from_unit("ct", -100.0, 100.0).grid,
            SnapGrid::Cents10
        );
        let bipolar = SnapSpec::from_unit("", -1.0, 1.0);
        assert_eq!(bipolar.grid, SnapGrid::LinearDivisions(20));
        assert_eq!(bipolar.detents.as_ref(), &[0.0]);
    }
}
