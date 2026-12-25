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
