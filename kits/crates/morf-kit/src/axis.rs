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

/// Formats `t_sec` at the precision dictated by `step_sec`.
///
/// Rounds to the displayed decimal resolution before splitting hours, minutes, seconds, and
/// fractional digits so values like `60.96` roll over cleanly to `"01:01.0"`.
#[must_use]
pub fn format_seconds(t_sec: f64, step_sec: f64) -> String {
    let t = if t_sec.is_finite() {
        t_sec.max(0.0)
    } else {
        0.0
    };
    let step = if step_sec.is_finite() && step_sec > 0.0 {
        step_sec
    } else {
        1.0
    };
    if step < 0.001 {
        let decimals = decimal_places(step).clamp(3, 6);
        return format!("{t:.decimals$}s");
    }
    let decimals = if step < 1.0 {
        decimal_places(step).clamp(1, 3)
    } else {
        0
    };
    let scale = 10_u64.pow(decimals as u32);
    let scaled = (t * scale as f64).round().max(0.0) as u64;
    let total = scaled / scale;
    let frac = scaled % scale;

    if total >= 3600 || step >= 3600.0 {
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        if decimals > 0 {
            format!("{h:02}:{m:02}:{s:02}.{frac:0decimals$}")
        } else {
            format!("{h:02}:{m:02}:{s:02}")
        }
    } else if total >= 60 || step >= 60.0 {
        let m = total / 60;
        let s = total % 60;
        if decimals > 0 {
            format!("{m:02}:{s:02}.{frac:0decimals$}")
        } else {
            format!("{m:02}:{s:02}")
        }
    } else if decimals > 0 {
        format!("{total}.{frac:0decimals$}s")
    } else {
        format!("{total}s")
    }
}

/// Formats an exact sample index.
#[must_use]
pub fn format_samples(samples: f64) -> String {
    let n = if samples.is_finite() {
        samples.round().max(0.0) as u64
    } else {
        0
    };
    format!("{n} smp")
}

/// Formats a beat offset as `bar`, `bar.beat`, or `bar.beat.sub`.
#[must_use]
pub fn format_beats(beats: f64, beats_per_bar: u32, major_beats: f64) -> String {
    let bpb = f64::from(beats_per_bar.max(1));
    let safe_beats = if beats.is_finite() {
        beats.max(0.0) + 1e-9
    } else {
        1e-9
    };
    let bar = ((safe_beats / bpb).floor() as u64).saturating_add(1);
    if major_beats >= bpb - 1e-9 {
        return format!("{bar}");
    }
    let beat_in_bar = ((safe_beats % bpb).floor() as u64).saturating_add(1);
    if major_beats >= 1.0 - 1e-9 {
        return format!("{bar}.{beat_in_bar}");
    }
    let frac = safe_beats - safe_beats.floor();
    if major_beats >= 0.25 - 1e-9 {
        let sixteenth = ((frac * 4.0).floor() as u64).saturating_add(1);
        format!("{bar}.{beat_in_bar}.{sixteenth}")
    } else if major_beats >= 0.0625 - 1e-9 {
        let sub = ((frac * 16.0).floor() as u64).saturating_add(1);
        format!("{bar}.{beat_in_bar}.{sub}")
    } else {
        let sub = ((frac * 64.0).floor() as u64).saturating_add(1);
        format!("{bar}.{beat_in_bar}.{sub}")
    }
}

fn decimal_places(step: f64) -> usize {
    let s = step.abs().max(1e-6);
    (-s.log10()).ceil().max(0.0) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_seconds_rolls_over_cleanly_at_boundaries() {
        assert_eq!(format_seconds(60.96, 0.1), "01:01.0");
        assert_eq!(format_seconds(59.96, 0.1), "01:00.0");
        assert_eq!(format_seconds(3599.96, 0.1), "01:00:00.0");
        assert_eq!(format_seconds(0.9999, 0.001), "1.000s");
        assert_eq!(format_seconds(12.0, 1.0), "12s");
        assert_eq!(format_seconds(125.0, 1.0), "02:05");
        assert_eq!(format_seconds(3661.0, 1.0), "01:01:01");
        assert_eq!(format_seconds(0.0005, 0.0001), "0.0005s");
        assert_eq!(format_seconds(f64::NAN, 0.1), "0.0s");
        assert_eq!(format_seconds(-5.0, 0.0), "0s");
    }

    #[test]
    fn format_samples_handles_normal_and_non_finite_values() {
        assert_eq!(format_samples(0.0), "0 smp");
        assert_eq!(format_samples(44_100.4), "44100 smp");
        assert_eq!(format_samples(44_100.6), "44101 smp");
        assert_eq!(format_samples(-10.0), "0 smp");
        assert_eq!(format_samples(f64::NAN), "0 smp");
        assert_eq!(format_samples(f64::INFINITY), "0 smp");
    }

    #[test]
    fn format_beats_covers_bars_beats_subdivisions_and_odd_meters() {
        assert_eq!(format_beats(0.0, 4, 4.0), "1");
        assert_eq!(format_beats(4.0, 4, 4.0), "2");
        assert_eq!(format_beats(5.0, 4, 1.0), "2.2");
        assert_eq!(format_beats(1.5, 4, 0.25), "1.2.3");
        assert_eq!(format_beats(0.125, 4, 0.0625), "1.1.3");
        assert_eq!(format_beats(0.03125, 4, 0.015625), "1.1.3");
        // Odd meters: 3/4, 5/4, 7/4
        assert_eq!(format_beats(3.0, 3, 1.0), "2.1");
        assert_eq!(format_beats(5.0, 5, 1.0), "2.1");
        assert_eq!(format_beats(6.0, 7, 1.0), "1.7");
        assert_eq!(format_beats(f64::NAN, 0, 1.0), "1");
        assert_eq!(format_beats(f64::NAN, 4, 1.0), "1.1");
    }
}
