//! From the bins of a transform to the levels of a drawn spectrum.

use std::sync::Mutex;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use morf_kit::AxisScale;

use crate::db;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BinMapKey {
    bin_count: usize,
    cols: usize,
    spacing_bits: u32,
    axis_bits: (u8, u64, u64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ColumnBins {
    low: usize,
    frac: f32,
    inside_start: usize,
    inside_end: usize,
}

#[derive(Debug, Clone)]
struct BinMapCache {
    key: BinMapKey,
    cols: Vec<ColumnBins>,
}

fn axis_bits(axis: AxisScale) -> (u8, u64, u64) {
    match axis {
        AxisScale::Linear { from, to } => (0, from.to_bits(), to.to_bits()),
        AxisScale::Log { from, to } => (1, from.to_bits(), to.to_bits()),
    }
}

/// The levels of a spectrum at even steps over a frequency axis. They rise at once and fall
/// smoothly, at any frame rate.
#[derive(Debug)]
pub struct SpectrumView {
    axis: AxisScale,
    floor: f32,
    fall: f32,
    levels: Vec<f32>,
    bin_map: Mutex<Option<BinMapCache>>,
    #[cfg(test)]
    cache_builds: AtomicUsize,
}

impl Clone for SpectrumView {
    fn clone(&self) -> Self {
        let cached = self
            .bin_map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Self {
            axis: self.axis,
            floor: self.floor,
            fall: self.fall,
            levels: self.levels.clone(),
            bin_map: Mutex::new(cached),
            #[cfg(test)]
            cache_builds: AtomicUsize::new(0),
        }
    }
}

impl SpectrumView {
    /// `columns` levels over `axis` in Hz, that stop at `floor` dB. A level gets closer to a
    /// lower one by 63 % in `fall` seconds, and at once for 0.
    #[must_use]
    pub fn new(axis: AxisScale, columns: usize, floor: f32, fall: f32) -> Self {
        Self {
            axis,
            floor,
            fall,
            levels: vec![floor; columns],
            bin_map: Mutex::new(None),
            #[cfg(test)]
            cache_builds: AtomicUsize::new(0),
        }
    }

    /// The shown levels, dB.
    #[must_use]
    pub fn levels(&self) -> &[f32] {
        &self.levels
    }

    /// The loudest of `bins` in each column. Where bins are wider than columns, the value is
    /// between two of them. Bin `i` is at `i * spacing` Hz.
    #[must_use]
    pub fn columns(&self, bins: &[f32], spacing: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.levels.len());
        self.columns_into(bins, spacing, &mut out);
        out
    }

    /// Writes the loudest of `bins` in each column into reusable storage `out`, replacing its
    /// contents. Bin `i` is at `i * spacing` Hz. Caches the frequency-axis bin mapping for
    /// `(bins.len(), columns, spacing, axis)` so steady-state frames avoid repeating logarithmic
    /// axis evaluations.
    pub fn columns_into(&self, bins: &[f32], spacing: f32, out: &mut Vec<f32>) {
        let columns = self.levels.len();
        out.clear();
        if columns < 2 || bins.len() < 3 || !spacing.is_finite() || spacing <= 0.0 {
            out.resize(columns, 0.0);
            return;
        }
        let key = BinMapKey {
            bin_count: bins.len(),
            cols: columns,
            spacing_bits: spacing.to_bits(),
            axis_bits: axis_bits(self.axis),
        };
        let mut guard = self
            .bin_map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cache = match guard.as_ref() {
            Some(c) if c.key == key => c,
            _ => {
                let bin = |column: f64| {
                    let hz = self.axis.value(column / (columns - 1) as f64) as f32;
                    (hz / spacing).clamp(1.0, (bins.len() - 2) as f32)
                };
                let mapped: Vec<ColumnBins> = (0..columns)
                    .map(|column| {
                        let column = column as f64;
                        let (from, at, to) = (bin(column - 0.5), bin(column), bin(column + 0.5));
                        let low = (at as usize).min(bins.len() - 2);
                        let inside_start = (from.ceil() as usize).min(bins.len() - 1);
                        let inside_end = (to as usize + 1).max(inside_start).min(bins.len());
                        ColumnBins {
                            low,
                            frac: at.fract(),
                            inside_start,
                            inside_end,
                        }
                    })
                    .collect();
                #[cfg(test)]
                self.cache_builds.fetch_add(1, Ordering::Relaxed);
                *guard = Some(BinMapCache { key, cols: mapped });
                guard.as_ref().expect("bin map cache just populated")
            }
        };
        out.reserve(columns);
        for col in &cache.cols {
            let between = bins[col.low] + col.frac * (bins[col.low + 1] - bins[col.low]);
            let peak = bins[col.inside_start..col.inside_end]
                .iter()
                .fold(between, |a, b| a.max(*b));
            out.push(peak);
        }
    }

    /// Updates the exponential fall time constant in seconds (clamped to at least `1e-3`).
    pub fn set_fall(&mut self, fall: f32) {
        self.fall = fall.max(1e-3);
    }

    /// Takes the [`Self::columns`] of new sound, `dt` seconds after the ones before. An amplitude
    /// of `full` is 0 dB.
    pub fn feed(&mut self, columns: &[f32], full: f32, dt: f32) {
        let part = if self.fall > 0.0 {
            1.0 - (-dt / self.fall).exp()
        } else {
            1.0
        };
        for (level, column) in self.levels.iter_mut().zip(columns) {
            let new = db(column / full).max(self.floor);
            *level = new.max(*level + part * (new - *level));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_fall_clamps_minimum_and_changes_decay_rate() {
        let axis = AxisScale::log(20.0, 20_000.0);
        let mut fast = SpectrumView::new(axis, 4, -90.0, 0.5);
        let mut slow = SpectrumView::new(axis, 4, -90.0, 0.5);

        fast.set_fall(0.05);
        slow.set_fall(1.0);

        let peak = [1.0_f32; 4];
        let silence = [0.0_f32; 4];
        fast.feed(&peak, 1.0, 0.016);
        slow.feed(&peak, 1.0, 0.016);
        fast.feed(&silence, 1.0, 0.05);
        slow.feed(&silence, 1.0, 0.05);

        assert!(
            fast.levels()[0] < slow.levels()[0] - 10.0,
            "smaller fall time must decay faster: fast={} slow={}",
            fast.levels()[0],
            slow.levels()[0]
        );

        // Zero, negative, and NaN fall values clamp safely to 1e-3 without NaN levels.
        for bad in [0.0, -5.0, f32::NAN] {
            fast.set_fall(bad);
            assert!(
                (fast.fall - 1e-3).abs() < 1e-9,
                "bad={bad} -> {}",
                fast.fall
            );
            fast.feed(&peak, 1.0, 0.016);
            fast.feed(&silence, 1.0, 0.016);
            assert!(fast.levels().iter().all(|v| v.is_finite()));
        }
    }

    fn reference_columns(axis: AxisScale, columns: usize, bins: &[f32], spacing: f32) -> Vec<f32> {
        if columns < 2 || bins.len() < 3 {
            return vec![0.0; columns];
        }
        let bin = |column: f64| {
            let hz = axis.value(column / (columns - 1) as f64) as f32;
            (hz / spacing).clamp(1.0, (bins.len() - 2) as f32)
        };
        (0..columns)
            .map(|column| {
                let column = column as f64;
                let (from, at, to) = (bin(column - 0.5), bin(column), bin(column + 0.5));
                let low = at as usize;
                let between = bins[low] + at.fract() * (bins[low + 1] - bins[low]);
                let inside = from.ceil() as usize..(to as usize + 1).max(from.ceil() as usize);
                bins[inside].iter().fold(between, |a, b| a.max(*b))
            })
            .collect()
    }

    #[test]
    fn columns_matches_reference_across_linear_and_log_axes() {
        let bins: Vec<f32> = (0..4096)
            .map(|i| {
                let x = i as f32;
                (x * 0.037).sin().abs() * (1.0 / (1.0 + x * 0.002))
            })
            .collect();
        let spacing = 48_000.0_f32 / 8192.0;

        for axis in [
            AxisScale::linear(0.0, 22_050.0),
            AxisScale::log(20.0, 20_000.0),
        ] {
            let view = SpectrumView::new(axis, 256, -90.0, 0.2);
            let expected = reference_columns(axis, 256, &bins, spacing);
            let got = view.columns(&bins, spacing);
            assert_eq!(got.len(), expected.len());
            for (i, (&g, &e)) in got.iter().zip(&expected).enumerate() {
                assert_eq!(
                    g.to_bits(),
                    e.to_bits(),
                    "column {i} mismatch on {axis:?}: got={g} expected={e}"
                );
            }
        }
    }

    #[test]
    fn columns_caches_mapping_invalidates_on_param_change_and_reuses_buffer() {
        let axis = AxisScale::log(20.0, 20_000.0);
        let view = SpectrumView::new(axis, 128, -90.0, 0.2);
        let bins_a: Vec<f32> = (0..1024).map(|i| (i as f32 * 0.05).sin().abs()).collect();
        let bins_b: Vec<f32> = (0..2048).map(|i| (i as f32 * 0.03).cos().abs()).collect();

        let mut out = Vec::with_capacity(256);
        let ptr = out.as_ptr();
        let cap = out.capacity();

        // First call builds cache once; repeated calls with identical params reuse it without rebuilds.
        view.columns_into(&bins_a, 46.875, &mut out);
        assert_eq!(view.cache_builds.load(Ordering::Relaxed), 1);
        assert_eq!(out, reference_columns(axis, 128, &bins_a, 46.875));

        for _ in 0..10 {
            view.columns_into(&bins_a, 46.875, &mut out);
        }
        assert_eq!(
            view.cache_builds.load(Ordering::Relaxed),
            1,
            "cache must hit on repeated calls with unchanged bin count and spacing"
        );
        assert_eq!(out.as_ptr(), ptr, "columns_into must reuse buffer pointer");
        assert_eq!(
            out.capacity(),
            cap,
            "columns_into must reuse buffer capacity"
        );

        // Changing spacing invalidates and rebuilds cache cleanly.
        view.columns_into(&bins_a, 23.4375, &mut out);
        assert_eq!(view.cache_builds.load(Ordering::Relaxed), 2);
        assert_eq!(out, reference_columns(axis, 128, &bins_a, 23.4375));

        // Changing bin count invalidates and rebuilds cache cleanly.
        view.columns_into(&bins_b, 23.4375, &mut out);
        assert_eq!(view.cache_builds.load(Ordering::Relaxed), 3);
        assert_eq!(out, reference_columns(axis, 128, &bins_b, 23.4375));

        // Capacity and pointer remained untouched across all calls.
        assert_eq!(out.as_ptr(), ptr);
        assert_eq!(out.capacity(), cap);
    }

    #[test]
    fn columns_zero_fills_on_non_finite_or_non_positive_spacing() {
        let axis = AxisScale::log(20.0, 20_000.0);
        let view = SpectrumView::new(axis, 16, -90.0, 0.2);
        let bins: Vec<f32> = (0..64).map(|i| 1.0 + i as f32).collect();
        let mut out = vec![99.0; 16];

        for bad_spacing in [0.0, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            view.columns_into(&bins, bad_spacing, &mut out);
            assert_eq!(
                out,
                vec![0.0; 16],
                "spacing={bad_spacing} must zero-fill columns instead of repeating bins"
            );
            assert_eq!(view.columns(&bins, bad_spacing), vec![0.0; 16]);
        }
        assert_eq!(
            view.cache_builds.load(Ordering::Relaxed),
            0,
            "invalid spacing must not populate bin map cache"
        );

        // Valid spacing afterward populates cache and computes accurate results.
        let valid = view.columns(&bins, 46.875);
        assert_eq!(view.cache_builds.load(Ordering::Relaxed), 1);
        assert_eq!(valid, reference_columns(axis, 16, &bins, 46.875));
    }
}
