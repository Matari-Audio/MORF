//! From the bins of a transform to the levels of a drawn spectrum.

use morf_kit::AxisScale;

use crate::db;

/// The levels of a spectrum at even steps over a frequency axis. They rise at once and fall
/// smoothly, at any frame rate.
#[derive(Debug, Clone)]
pub struct SpectrumView {
    axis: AxisScale,
    floor: f32,
    fall: f32,
    levels: Vec<f32>,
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
        let columns = self.levels.len();
        if columns < 2 || bins.len() < 3 {
            return vec![0.0; columns];
        }
        let bin = |column: f64| {
            let hz = self.axis.value(column / (columns - 1) as f64) as f32;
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
}
