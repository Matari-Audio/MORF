//! The scale of a plot's axis: from a value to its place and back, with ticks and value text.

/// How values lie along one edge of a plot. A place is `0..=1` from its start to its end.
///
/// `from` may be above `to`: a dB axis that starts at the top is `linear(12.0, -60.0)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AxisScale {
    Linear {
        from: f64,
        to: f64,
    },
    /// Equal ratios are equally wide. Both ends are above 0.
    Log {
        from: f64,
        to: f64,
    },
}

impl Default for AxisScale {
    fn default() -> Self {
        Self::UNIT
    }
}

impl AxisScale {
    /// `0..=1` as it is.
    pub const UNIT: Self = Self::linear(0.0, 1.0);
    /// All that can be heard, in Hz.
    pub const AUDIO: Self = Self::Log {
        from: 20.0,
        to: 20_000.0,
    };

    #[must_use]
    pub const fn linear(from: f64, to: f64) -> Self {
        Self::Linear { from, to }
    }

    /// Both ends must be above 0. Another range is all that can be heard.
    #[must_use]
    pub const fn log(from: f64, to: f64) -> Self {
        if from > 0.0 && to > 0.0 && from.is_finite() && to.is_finite() {
            Self::Log { from, to }
        } else {
            Self::AUDIO
        }
    }

    const fn ends(self) -> (f64, f64) {
        match self {
            Self::Linear { from, to } | Self::Log { from, to } => (from, to),
        }
    }

    /// Where `value` is, also outside the plot. What is not a number is at the lower end.
    #[must_use]
    pub fn place(self, value: impl Into<f64>) -> f64 {
        let value: f64 = value.into();
        let (from, to) = self.ends();
        if from == to {
            return 0.0;
        }
        if value.is_nan() {
            return f64::from(u8::from(from > to));
        }
        match self {
            Self::Linear { .. } => (value - from) / (to - from),
            Self::Log { .. } => (value.max(f64::MIN_POSITIVE) / from).ln() / (to / from).ln(),
        }
    }

    /// Where `value` is, or the end of the plot that is closest to it.
    #[must_use]
    pub fn place_in(self, value: impl Into<f64>) -> f64 {
        self.place(value).clamp(0.0, 1.0)
    }

    /// The value at `place`, also outside the plot.
    #[must_use]
    pub fn value(self, place: impl Into<f64>) -> f64 {
        let place: f64 = place.into();
        let place = if place.is_nan() { 0.0 } else { place };
        match self {
            Self::Linear { from, to } => from + place * (to - from),
            Self::Log { from, to } => from * (to / from).powf(place),
        }
    }

    /// The value at `place`, or at the end of the plot that is closest to it.
    #[must_use]
    pub fn value_in(self, place: impl Into<f64>) -> f64 {
        let place: f64 = place.into();
        self.value(place.clamp(0.0, 1.0))
    }

    /// `value` as a tick shows it: `-20`, `0.25`, and `2.5k` for a frequency.
    #[must_use]
    pub fn text(self, value: impl Into<f64>) -> String {
        let value: f64 = value.into();
        let (value, unit) = if value.abs() >= 1000.0 && !matches!(self, Self::Linear { .. }) {
            (value / 1000.0, "k")
        } else {
            (value, "")
        };
        let digits = if (value - value.round()).abs() < 0.005 {
            0
        } else {
            1 + usize::from((10.0 * value - (10.0 * value).round()).abs() > 0.05)
        };
        format!("{:.digits$}{unit}", value + 0.0)
    }

    /// Places of the lines behind the plot: `parts` equal ones on a linear axis, and every
    /// leading digit of a frequency. The ends have none.
    #[must_use]
    pub fn grid(self, parts: u16) -> Vec<f32> {
        let places: Vec<f64> = match self {
            Self::Linear { .. } => (1..parts)
                .map(|i| f64::from(i) / f64::from(parts))
                .collect(),
            _ => (1..10)
                .flat_map(|digit| self.decades(digit))
                .map(|hz| self.place(hz))
                .collect(),
        };
        let mut inside: Vec<f32> = places
            .into_iter()
            .filter(|x| (1e-6..1.0 - 1e-6).contains(x))
            .map(|x| x as f32)
            .collect();
        inside.sort_by(f32::total_cmp);
        inside
    }

    /// Places and names of the ticks: five on a linear axis, and 1, 2 and 5 of each decade of a
    /// frequency.
    #[must_use]
    pub fn ticks(self) -> Vec<(f32, String)> {
        let values: Vec<f64> = match self {
            Self::Linear { .. } => (0..=4).map(|i| self.value(0.25 * f64::from(i))).collect(),
            _ => [1, 2, 5]
                .into_iter()
                .flat_map(|digit| self.decades(digit))
                .collect(),
        };
        let mut ticks: Vec<(f32, String)> = values
            .into_iter()
            .map(|value| (self.place(value) as f32, self.text(value)))
            .filter(|(x, _)| (-1e-6..=1.0 + 1e-6).contains(x))
            .collect();
        ticks.sort_by(|a, b| a.0.total_cmp(&b.0));
        ticks
    }

    fn decades(self, digit: i32) -> impl Iterator<Item = f64> {
        let (from, to) = self.ends();
        let low = from.min(to).max(1.0).log10().floor() as i32;
        let high = from.max(to).max(1.0).log10().ceil() as i32;
        (low..=high).map(move |decade| f64::from(digit) * 10_f64.powi(decade))
    }
}
