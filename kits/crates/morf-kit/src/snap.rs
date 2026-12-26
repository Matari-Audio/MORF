//! Semantic snapping and soft detents for normalized `0..=1` controls.
//!
//! A [`SnapSpec`] separates soft resting detents (sticky landmarks while dragging normally) from
//! coarse snap grids (quantized musical/engineering stops while holding Ctrl/Cmd). Holding Alt or
//! Shift bypasses detents so fine values right beside a detent remain smoothly reachable.

use std::borrow::Cow;

use crate::value_core;

/// Default capture radius for resting detents in normalized `0..=1` travel (~2.4 px on a 160 px
/// knob throw: noticeable without trapping adjacent values).
pub const DEFAULT_CAPTURE_RADIUS: f64 = 0.015;

/// Maximum number of ticks [`coarse_ticks`] emits before treating a grid as too dense to paint
/// (accommodates `±24` semitones = 49 stops).
pub const MAX_COARSE_TICKS: usize = 64;

/// Coarse snap grid applied in plain or normalized space when holding the coarse modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SnapGrid {
    /// No coarse grid (only explicit detents snap when coarse is held).
    #[default]
    None,
    /// Evenly spaced divisions across the normalized `0..=1` range.
    LinearDivisions(u16),
    /// 1-2-5 per decade (`10, 20, 50, 100, ...`), odd-symmetric for signed ranges, suited for
    /// frequency and time controls.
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

    /// Preset for bipolar `[-1, 1]` pan controls (`Percent5` with a center `0.0` detent).
    #[must_use]
    pub const fn pan() -> Self {
        Self {
            detents: Cow::Borrowed(&[0.0]),
            grid: SnapGrid::Percent5,
            capture_radius: DEFAULT_CAPTURE_RADIUS,
        }
    }

    /// Preset for pan controls over an arbitrary `[min, max]` range (e.g. `[-1, 1]` -> `0.0`,
    /// `[0, 1]` -> `0.5`).
    #[must_use]
    pub fn pan_range(min: f64, max: f64) -> Self {
        let center = f64::midpoint(min, max);
        let detents = if center == 0.0 {
            Cow::Borrowed(&[0.0][..])
        } else if center.is_finite() {
            Cow::Owned(vec![center])
        } else {
            Cow::Borrowed(&[][..])
        };
        Self {
            detents,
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
            "ms" | "s" => Self::time().with_zero_detent_if_bipolar(min, max),
            "%" => Self::percent(min, max),
            "st" => Self::semitones(min, max),
            "ct" | "cents" => Self::cents(min, max),
            "pan" | "Pan" => Self::pan_range(min, max),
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
/// - `bypass_detents` (Alt or Shift): returns `Free` with no detent or grid applied.
/// - `coarse` (Ctrl/Cmd): evaluates bracketing grid candidates and all detents in the same
///   normalized-space distance metric (`|to_norm(cand) - norm|`), ensuring monotonic, idempotent
///   snapping even on logarithmic scales with custom detents.
/// - Otherwise: sticks to the nearest detent within its effective capture radius
///   (`spec.capture_radius`, capped at `0.25 * nearest_neighbor_dist` when two or more distinct
///   detents exist so adjacent detents never overlap), returning `Detent`, or passes through as
///   `Free`.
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
        let consider_norm = |candidate: f64, best: &mut Option<(f64, f64)>| {
            let candidate = value_core::snap(candidate, 0);
            let dist = (candidate - norm).abs();
            // Deterministic tie-break prefers the smaller normalized candidate so exact midpoints
            // remain monotonic.
            let better = best.is_none_or(|(prev, d)| {
                dist < d - 1e-12 || ((dist - d).abs() <= 1e-12 && candidate < prev)
            });
            if better {
                *best = Some((candidate, dist));
            }
        };

        let lo = to_plain(0.0);
        let hi = to_plain(1.0);
        let (min, max) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        let valid_bounds = min.is_finite() && max.is_finite() && max > min;
        let slack = if valid_bounds {
            (max - min) * 1e-9
        } else {
            0.0
        };

        if spec.grid != SnapGrid::None {
            match spec.grid {
                SnapGrid::LinearDivisions(0) | SnapGrid::None => {}
                SnapGrid::LinearDivisions(divs) => {
                    let d = f64::from(divs);
                    let scaled = norm * d;
                    let lo_n = (scaled.floor() / d).clamp(0.0, 1.0);
                    let hi_n = (scaled.ceil() / d).clamp(0.0, 1.0);
                    consider_norm(lo_n, &mut best);
                    consider_norm(hi_n, &mut best);
                }
                grid => {
                    let plain = to_plain(norm);
                    let mut buf = [0.0_f64; 16];
                    let count = grid_plain_candidates(plain, min, max, grid, &mut buf);
                    let mut any_in_range = false;
                    for &cand in &buf[..count] {
                        if !cand.is_finite() {
                            continue;
                        }
                        if !valid_bounds || (cand >= min - slack && cand <= max + slack) {
                            let clamped = if valid_bounds {
                                cand.clamp(min, max)
                            } else {
                                cand
                            };
                            consider_norm(to_norm(clamped), &mut best);
                            any_in_range = true;
                        }
                    }
                    if !any_in_range && valid_bounds {
                        for &cand in &buf[..count] {
                            if cand.is_finite() {
                                consider_norm(to_norm(cand.clamp(min, max)), &mut best);
                            }
                        }
                    }
                }
            }
        }

        for &detent in spec.detents.iter() {
            if !detent.is_finite() {
                continue;
            }
            if valid_bounds && (detent < min - slack || detent > max + slack) {
                continue;
            }
            let n = to_norm(detent);
            if n.is_finite() && (valid_bounds || (0.0..=1.0).contains(&n)) {
                consider_norm(n.clamp(0.0, 1.0), &mut best);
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
        let lo = to_plain(0.0);
        let hi = to_plain(1.0);
        let (min, max) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        let valid_bounds = min.is_finite() && max.is_finite() && max > min;
        let slack = if valid_bounds {
            (max - min) * 1e-9
        } else {
            0.0
        };
        let norm_of = |detent: f64| -> Option<f64> {
            if !detent.is_finite() {
                return None;
            }
            if valid_bounds && (detent < min - slack || detent > max + slack) {
                return None;
            }
            let n = to_norm(detent);
            if n.is_finite() && (valid_bounds || (0.0..=1.0).contains(&n)) {
                Some(n.clamp(0.0, 1.0))
            } else {
                None
            }
        };

        // Pass 1: any capturing detent (effective radius <= 0.25 * nearest neighbor gap) is
        // mathematically guaranteed to be the strictly nearest detent to `norm`.
        let mut nearest: Option<(f64, f64)> = None;
        for &detent in spec.detents.iter() {
            let Some(n) = norm_of(detent) else {
                continue;
            };
            let dist = (n - norm).abs();
            if nearest.is_none_or(|(_, d)| dist < d) {
                nearest = Some((n, dist));
            }
        }

        // Pass 2: find the nearest distinct neighbor to cap effective capture radius.
        if let Some((landed, dist)) = nearest {
            let mut nearest_neighbor: Option<f64> = None;
            for &detent in spec.detents.iter() {
                let Some(other) = norm_of(detent) else {
                    continue;
                };
                let gap = (other - landed).abs();
                if gap > 1e-9 && nearest_neighbor.is_none_or(|best_gap| gap < best_gap) {
                    nearest_neighbor = Some(gap);
                }
            }
            let effective_radius = match nearest_neighbor {
                Some(gap) => spec.capture_radius.min(0.25 * gap),
                None => spec.capture_radius,
            };
            if dist <= effective_radius + 1e-12 {
                return SnapOutcome {
                    norm: landed,
                    mode: SnapMode::Detent,
                };
            }
        }
    }

    SnapOutcome {
        norm,
        mode: SnapMode::Free,
    }
}

/// Normalized tick positions (`0.0..=1.0`, strictly ascending) that a coarse drag can land on.
///
/// Sampled directly through [`snap_norm`] with `coarse = true` (plus explicit detents), sorted
/// and deduplicated so no reachable tick is dropped and every painted tick is a fixed point of
/// the coarse snap grid. Returns an empty `Vec` when no coarse grid/detents exist or the grid
/// exceeds [`MAX_COARSE_TICKS`].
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
    let mut raw: Vec<f32> = Vec::with_capacity(64);
    for i in 0..=SAMPLES {
        let sample = f64::from(i) / f64::from(SAMPLES);
        let outcome = snap_norm(sample, &to_plain, &to_norm, spec, true, false);
        if outcome.mode == SnapMode::Grid {
            raw.push(outcome.norm.clamp(0.0, 1.0) as f32);
        }
    }
    for &detent in spec.detents.iter() {
        if detent.is_finite() {
            let n = to_norm(detent);
            if (0.0..=1.0).contains(&n) {
                let outcome = snap_norm(n, &to_plain, &to_norm, spec, true, false);
                if outcome.mode == SnapMode::Grid {
                    raw.push(outcome.norm.clamp(0.0, 1.0) as f32);
                }
            }
        }
    }
    raw.sort_by(f32::total_cmp);
    let mut ticks: Vec<f32> = Vec::with_capacity(raw.len().min(MAX_COARSE_TICKS + 1));
    for landed in raw {
        if ticks.last().is_none_or(|&last| landed - last > 1e-3) {
            ticks.push(landed);
            if ticks.len() > MAX_COARSE_TICKS {
                return Vec::new();
            }
        }
    }
    ticks
}

/// Writes bracketing plain-space grid candidates for `value` into `out` and returns the count.
fn grid_plain_candidates(
    value: f64,
    min: f64,
    max: f64,
    grid: SnapGrid,
    out: &mut [f64; 16],
) -> usize {
    if !value.is_finite() {
        return 0;
    }
    match grid {
        SnapGrid::None | SnapGrid::LinearDivisions(_) => 0,
        SnapGrid::Decades125 => push_125_candidates(value, min, max, out),
        SnapGrid::CutoffThirdOctave if value > 0.0 => {
            let k = 3.0 * (value / 1_000.0).log2();
            out[0] = 1_000.0 * 2.0_f64.powf(k.floor() / 3.0);
            out[1] = 1_000.0 * 2.0_f64.powf(k.ceil() / 3.0);
            2
        }
        SnapGrid::CutoffThirdOctave => {
            out[0] = value;
            1
        }
        SnapGrid::FilterQ => copy_slice(&[0.5, 0.707, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0], out),
        SnapGrid::Db3 => push_step_bracket(value, 3.0, out),
        SnapGrid::LinearGain3Db if value > 0.0 => {
            let k = (20.0 * value.log10()) / 3.0;
            out[0] = 0.0;
            out[1] = 10.0_f64.powf((k.floor() * 3.0) / 20.0);
            out[2] = 10.0_f64.powf((k.ceil() * 3.0) / 20.0);
            3
        }
        SnapGrid::LinearGain3Db => {
            out[0] = 0.0;
            1
        }
        SnapGrid::PitchLandmarks => {
            let base_octave = (value / 12.0).round();
            let mut idx = 0;
            for oct_offset in [-1.0, 0.0, 1.0] {
                let octave = base_octave + oct_offset;
                for semi in [0.0, 5.0, 7.0] {
                    out[idx] = octave * 12.0 + semi;
                    idx += 1;
                }
            }
            idx
        }
        SnapGrid::Semitones => push_step_bracket(value, 1.0, out),
        SnapGrid::Cents10 => push_step_bracket(value, 10.0, out),
        SnapGrid::Phase24 => push_step_bracket(value, 1.0 / 24.0, out),
        SnapGrid::Degrees15 => push_step_bracket(value, 15.0, out),
        SnapGrid::Slope6Db => push_step_bracket(value, 6.0, out),
        SnapGrid::PowersOfTwo => copy_slice(
            &[
                0.0, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1_024.0,
            ],
            out,
        ),
        SnapGrid::Voices => copy_slice(
            &[
                1.0, 2.0, 3.0, 4.0, 5.0, 7.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0, 64.0,
            ],
            out,
        ),
        SnapGrid::Percent5 => {
            let step = if (max - min).abs() <= 2.5 { 0.05 } else { 5.0 };
            push_step_bracket(value, step, out)
        }
    }
}

fn push_step_bracket(value: f64, step: f64, out: &mut [f64; 16]) -> usize {
    let q = value / step;
    out[0] = q.floor() * step;
    out[1] = q.ceil() * step;
    2
}

/// Odd-symmetric 1-2-5 per decade bracketing candidates, plus `0.0` when the range crosses zero.
fn push_125_candidates(value: f64, min: f64, max: f64, out: &mut [f64; 16]) -> usize {
    let mut n = 0;
    if min <= 0.0 && max >= 0.0 {
        out[n] = 0.0;
        n += 1;
    }
    if value == 0.0 {
        // Offer the smallest positive/negative decade stop if non-zero range exists.
        return n.max(1);
    }
    let sign = value.signum();
    let mag = value.abs();
    let scale = 10.0_f64.powf(mag.log10().floor());
    for mult in [1.0, 2.0, 5.0, 10.0] {
        out[n] = sign * scale * mult;
        n += 1;
    }
    n
}

fn copy_slice(src: &[f64], out: &mut [f64; 16]) -> usize {
    let len = src.len().min(out.len());
    out[..len].copy_from_slice(&src[..len]);
    len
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

        let near = snap_norm(0.51, &to_plain, &to_norm, &spec, false, false);
        assert_eq!(near.mode, SnapMode::Detent);
        assert!((near.norm - 0.5).abs() < 1e-9);

        let bypassed = snap_norm(0.51, &to_plain, &to_norm, &spec, false, true);
        assert_eq!(bypassed.mode, SnapMode::Free);
        assert!((bypassed.norm - 0.51).abs() < 1e-9);

        // Outside the tightened 0.015 default capture radius is free travel.
        let just_outside = snap_norm(0.52, &to_plain, &to_norm, &spec, false, false);
        assert_eq!(just_outside.mode, SnapMode::Free);
        assert!((just_outside.norm - 0.52).abs() < 1e-9);

        let outside = snap_norm(0.60, &to_plain, &to_norm, &spec, false, false);
        assert_eq!(outside.mode, SnapMode::Free);
        assert!((outside.norm - 0.60).abs() < 1e-9);
    }

    #[test]
    fn adjacent_detents_cap_capture_radius_to_quarter_gap_with_half_free_travel() {
        let (to_plain, to_norm) = lin(0.0, 1.0);
        // Gap = 0.048 -> effective radius <= 0.25 * 0.048 = 0.012 (< DEFAULT_CAPTURE_RADIUS 0.015).
        let spec = SnapSpec::default().detents(&[0.349, 0.301][..]);

        // Inside 0.012 of each detent captures cleanly.
        let cap_lo = snap_norm(0.301 + 0.011, &to_plain, &to_norm, &spec, false, false);
        assert_eq!(cap_lo.mode, SnapMode::Detent);
        assert!((cap_lo.norm - 0.301).abs() < 1e-9);

        let cap_hi = snap_norm(0.349 - 0.011, &to_plain, &to_norm, &spec, false, false);
        assert_eq!(cap_hi.mode, SnapMode::Detent);
        assert!((cap_hi.norm - 0.349).abs() < 1e-9);

        // Beyond 0.012 from either detent: >= 50% of the gap (0.313..0.337) is smooth free travel.
        let mut free_samples = 0usize;
        let total = 48usize;
        for i in 1..total {
            let n = 0.301 + (0.349 - 0.301) * (i as f64 / total as f64);
            let out = snap_norm(n, &to_plain, &to_norm, &spec, false, false);
            if out.mode == SnapMode::Free {
                free_samples += 1;
            }
            if n > 0.3135 && n < 0.3365 {
                assert_eq!(
                    out.mode,
                    SnapMode::Free,
                    "center half of gap must remain smooth free travel at {n}"
                );
            }
        }
        assert!(
            free_samples * 2 >= total - 2,
            "expected at least ~50% free travel in gap, got {free_samples}/{total}"
        );

        // Duplicate detents must not collapse the capture radius to zero.
        let dup_spec = SnapSpec::default().detents(&[0.5, 0.5][..]);
        let dup_cap = snap_norm(0.51, &to_plain, &to_norm, &dup_spec, false, false);
        assert_eq!(dup_cap.mode, SnapMode::Detent);
        assert!((dup_cap.norm - 0.5).abs() < 1e-9);

        // Mixed gaps: isolated detent keeps full DEFAULT_CAPTURE_RADIUS while close pair shrinks.
        let mixed = SnapSpec::default().detents(&[0.10, 0.50, 0.52][..]);
        assert_eq!(
            snap_norm(0.114, &to_plain, &to_norm, &mixed, false, false).mode,
            SnapMode::Detent
        );
        assert_eq!(
            snap_norm(0.504, &to_plain, &to_norm, &mixed, false, false).mode,
            SnapMode::Detent
        );
        assert_eq!(
            snap_norm(0.506, &to_plain, &to_norm, &mixed, false, false).mode,
            SnapMode::Free
        );

        // Endpoint rounding overshoot (1.0 + 1e-12) must clamp to 1.0 rather than dropping the detent.
        let overshoot_spec = SnapSpec::default().detents(&[1.0][..]);
        let overshoot = snap_norm(
            0.995,
            |n| n,
            |p| {
                if (p - 1.0).abs() < 1e-12 {
                    1.0 + 1e-12
                } else {
                    p
                }
            },
            &overshoot_spec,
            false,
            false,
        );
        assert_eq!(overshoot.mode, SnapMode::Detent);
        assert_eq!(overshoot.norm, 1.0);
    }

    /// Law: every tick emitted by `coarse_ticks` is a fixed point of `snap_norm(..., coarse=true)`,
    /// every coarse drag lands on one of those ticks, and coarse snap is monotonically non-decreasing.
    #[test]
    fn coarse_ticks_are_exact_fixed_points_and_monotonic() {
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
                    "semitones_49_stops",
                    Box::new(p),
                    Box::new(n),
                    SnapSpec::semitones(-24.0, 24.0),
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

            let mut prev = -1.0_f64;
            for i in 0..=200 {
                let sample = f64::from(i) / 200.0;
                let landed = snap_norm(sample, &*to_plain, &*to_norm, &spec, true, false).norm;
                assert!(
                    landed >= prev - 1e-9,
                    "{label}: non-monotonic snap at sample {sample}: {landed} < {prev}"
                );
                prev = landed;
                let landed_f32 = landed as f32;
                assert!(
                    ticks.iter().any(|&t| (t - landed_f32).abs() < 1e-3),
                    "{label}: sample {sample} landed off-tick at {landed_f32} (ticks={ticks:?})"
                );
            }
        }
    }

    #[test]
    fn log_decades125_with_custom_detent_is_strictly_monotonic_and_complete() {
        let (to_plain, to_norm) = log_map(20.0, 20_000.0);
        let spec = SnapSpec::hz().detents(&[60.0][..]);
        let ticks = coarse_ticks(&to_plain, &to_norm, &spec);
        let detent_60 = to_norm(60.0) as f32;
        assert!(
            ticks.iter().any(|&t| (t - detent_60).abs() < 1e-3),
            "60 Hz detent must appear in coarse_ticks: {ticks:?}"
        );

        let mut prev = -1.0_f64;
        for i in 0..=500 {
            let n = f64::from(i) / 500.0;
            let landed = snap_norm(n, &to_plain, &to_norm, &spec, true, false).norm;
            assert!(
                landed >= prev - 1e-9,
                "backward jump at norm {n} ({} Hz): {landed} < {prev}",
                to_plain(n)
            );
            prev = landed;
        }
    }

    #[test]
    fn signed_decades125_is_odd_symmetric_and_bipolar_time_has_zero_detent() {
        let (to_plain, to_norm) = lin(-100.0, 100.0);
        let spec = SnapSpec::from_unit("ms", -100.0, 100.0);
        assert_eq!(spec.grid, SnapGrid::Decades125);
        assert_eq!(spec.detents.as_ref(), &[0.0]);

        let pos = to_plain(snap_norm(to_norm(18.0), &to_plain, &to_norm, &spec, true, false).norm);
        let neg = to_plain(snap_norm(to_norm(-18.0), &to_plain, &to_norm, &spec, true, false).norm);
        assert!((pos - 20.0).abs() < 1e-6, "expected 20.0, got {pos}");
        assert!((neg - (-20.0)).abs() < 1e-6, "expected -20.0, got {neg}");
    }

    #[test]
    fn from_unit_covers_common_audio_units_pan_ranges_and_bipolar_unitless() {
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
        let pan_bipolar = SnapSpec::from_unit("pan", -1.0, 1.0);
        assert_eq!(pan_bipolar.detents.as_ref(), &[0.0]);
        let pan_unit = SnapSpec::from_unit("pan", 0.0, 1.0);
        assert_eq!(pan_unit.detents.as_ref(), &[0.5]);
        let bipolar = SnapSpec::from_unit("", -1.0, 1.0);
        assert_eq!(bipolar.grid, SnapGrid::LinearDivisions(20));
        assert_eq!(bipolar.detents.as_ref(), &[0.0]);
    }
}
