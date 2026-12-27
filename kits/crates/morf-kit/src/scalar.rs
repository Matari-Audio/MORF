//! Reusable [`Value`] adapter for plain `f64` editor/model state with taper, snapping, and
//! customizable formatting/parsing.

use std::borrow::Cow;
use std::ops::RangeInclusive;

use morf::Id;
use morf::prelude::Mods;

use crate::snap::{SnapMode, SnapSpec, coarse_ticks, snap_norm};
use crate::value::Value;
use crate::value_core;

/// Normalization curve mapping between plain `[min, max]` and normalized `0..=1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Taper {
    /// Uniform linear interpolation.
    #[default]
    Linear,
    /// Logarithmic curve (`min > 0` and `max > min`; falls back to linear otherwise).
    Log,
    /// Cube-root curve (`norm = ((plain - min) / (max - min))^(1/3)`), giving fine resolution
    /// near `min` while allowing `min == 0`.
    CubeRoot,
}

type FormatClosure<'a> = Box<dyn Fn(f64) -> String + 'a>;
type ParseClosure<'a> = Box<dyn Fn(&str) -> Option<f64> + 'a>;

enum Formatter<'a> {
    Unit(&'static str),
    Fn(fn(f64) -> String),
    Closure(FormatClosure<'a>),
}

impl Formatter<'_> {
    fn format(&self, plain: f64) -> String {
        match self {
            Self::Unit(unit) => format!("{plain:.2}{unit}"),
            Self::Fn(f) => f(plain),
            Self::Closure(f) => f(plain),
        }
    }
}

enum Parser<'a> {
    Default,
    Disabled,
    Fn(fn(&str) -> Option<f64>),
    Closure(ParseClosure<'a>),
}

/// A plain `f64` bound to a control as a [`Value`], with configurable taper, discrete steps,
/// bipolarity, semantic snapping, formatting, and parsing.
pub struct ScalarValue<'a> {
    id: Id,
    label: Cow<'static, str>,
    description: Cow<'static, str>,
    value: &'a mut f64,
    min: f64,
    max: f64,
    default: f64,
    taper: Taper,
    steps: Option<u32>,
    bipolar: Option<bool>,
    snap: Option<SnapSpec>,
    widest_text: Option<Cow<'static, str>>,
    unit: &'static str,
    formatter: Formatter<'a>,
    parser: Parser<'a>,
    changed: bool,
}

impl std::fmt::Debug for ScalarValue<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScalarValue")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("value", &*self.value)
            .field("min", &self.min)
            .field("max", &self.max)
            .field("default", &self.default)
            .field("taper", &self.taper)
            .field("steps", &self.steps)
            .field("bipolar", &self.bipolar)
            .field("changed", &self.changed)
            .finish_non_exhaustive()
    }
}

impl<'a> ScalarValue<'a> {
    /// Creates a new scalar adapter over `range`, defaulting to `Taper::Linear` and `default = min`.
    #[must_use]
    pub fn new(id: impl Into<Id>, value: &'a mut f64, range: RangeInclusive<f64>) -> Self {
        let id = id.into();
        let (min, max) = (*range.start(), *range.end());
        Self {
            label: Cow::Borrowed(id.as_str()),
            description: Cow::Borrowed(""),
            id,
            value,
            min,
            max,
            default: min,
            taper: Taper::Linear,
            steps: None,
            bipolar: None,
            snap: None,
            widest_text: None,
            unit: "",
            formatter: Formatter::Unit(""),
            parser: Parser::Default,
            changed: false,
        }
    }

    /// Sets the display and accessible label.
    #[must_use]
    pub fn label(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.label = label.into();
        self
    }

    /// Sets a human-readable description shown in tooltips or status strips.
    #[must_use]
    pub fn description(mut self, desc: impl Into<Cow<'static, str>>) -> Self {
        self.description = desc.into();
        self
    }

    /// Sets the reset value (in plain units) for double-click and Alt-click.
    #[must_use]
    pub const fn default(mut self, plain: f64) -> Self {
        self.default = plain;
        self
    }

    /// Sets the normalization taper curve.
    #[must_use]
    pub const fn taper(mut self, taper: Taper) -> Self {
        self.taper = taper;
        self
    }

    /// Sets discrete step count past the first (`0` is continuous).
    #[must_use]
    pub const fn steps(mut self, steps: u32) -> Self {
        self.steps = Some(steps);
        self
    }

    /// Explicitly marks the control as bipolar or unipolar.
    #[must_use]
    pub const fn bipolar(mut self, bipolar: bool) -> Self {
        self.bipolar = Some(bipolar);
        self
    }

    /// Attaches a unit suffix for default formatting and parsing (e.g. `" dB"`, `" Hz"`, `"%"`).
    #[must_use]
    pub fn unit(mut self, unit: &'static str) -> Self {
        self.unit = unit;
        if matches!(self.formatter, Formatter::Unit(_)) {
            self.formatter = Formatter::Unit(unit);
        }
        self
    }

    /// Attaches a [`SnapSpec`] for resting detents and Ctrl/Cmd coarse snapping.
    #[must_use]
    pub fn snap(mut self, spec: SnapSpec) -> Self {
        self.snap = Some(spec);
        self
    }

    /// Sets a layout-reservation sample string for dynamic readouts.
    #[must_use]
    pub fn widest_text(mut self, sample: impl Into<Cow<'static, str>>) -> Self {
        self.widest_text = Some(sample.into());
        self
    }

    /// Sets a plain-value formatter function pointer (zero allocation).
    #[must_use]
    pub fn format(mut self, f: fn(f64) -> String) -> Self {
        self.formatter = Formatter::Fn(f);
        self
    }

    /// Sets a plain-value formatter closure.
    #[must_use]
    pub fn format_with(mut self, f: impl Fn(f64) -> String + 'a) -> Self {
        self.formatter = Formatter::Closure(Box::new(f));
        self
    }

    /// Sets a plain-value parser function pointer (returns plain value, which is normalized).
    #[must_use]
    pub fn parse(mut self, f: fn(&str) -> Option<f64>) -> Self {
        self.parser = Parser::Fn(f);
        self
    }

    /// Sets a plain-value parser closure (returns plain value, which is normalized).
    #[must_use]
    pub fn parse_with(mut self, f: impl Fn(&str) -> Option<f64> + 'a) -> Self {
        self.parser = Parser::Closure(Box::new(f));
        self
    }

    /// Marks this value as non-editable via text entry (`Value::can_parse` returns `false`).
    #[must_use]
    pub fn no_parse(mut self) -> Self {
        self.parser = Parser::Disabled;
        self
    }

    /// Whether [`Value::set`] modified the underlying value during this adapter's lifetime.
    #[must_use]
    pub const fn changed(&self) -> bool {
        self.changed
    }

    /// Maps a plain value in `[min, max]` into normalized `[0.0, 1.0]`.
    #[must_use]
    pub fn to_norm(&self, plain: f64) -> f64 {
        if !self.min.is_finite() || !self.max.is_finite() || self.max <= self.min {
            return 0.0;
        }
        if !plain.is_finite() {
            return if plain.is_infinite() && plain.is_sign_positive() {
                1.0
            } else {
                0.0
            };
        }
        let clamped = plain.clamp(self.min, self.max);
        let n = match self.taper {
            Taper::Linear => (clamped - self.min) / (self.max - self.min),
            Taper::Log if self.min > 0.0 => (clamped / self.min).ln() / (self.max / self.min).ln(),
            Taper::Log => (clamped - self.min) / (self.max - self.min),
            Taper::CubeRoot => ((clamped - self.min) / (self.max - self.min)).cbrt(),
        };
        value_core::snap(n, 0)
    }

    /// Maps a normalized `[0.0, 1.0]` value into plain `[min, max]`.
    #[must_use]
    pub fn to_plain(&self, norm: f64) -> f64 {
        if !self.min.is_finite() || !self.max.is_finite() || self.max <= self.min {
            return self.min;
        }
        let n = value_core::snap(norm, 0);
        match self.taper {
            Taper::Linear => self.min + n * (self.max - self.min),
            Taper::Log if self.min > 0.0 => self.min * (self.max / self.min).powf(n),
            Taper::Log => self.min + n * (self.max - self.min),
            Taper::CubeRoot => self.min + (n * n * n) * (self.max - self.min),
        }
    }

    fn parse_default(&self, text: &str) -> Option<f64> {
        let trimmed = text.trim();
        let normalized_sign = trimmed.replace('\u{2212}', "-");
        let unit = self.unit.trim();
        let stripped = if !unit.is_empty() {
            normalized_sign
                .strip_suffix(unit)
                .or_else(|| {
                    let lower = normalized_sign.to_ascii_lowercase();
                    let unit_lower = unit.to_ascii_lowercase();
                    lower
                        .ends_with(&unit_lower)
                        .then(|| &normalized_sign[..normalized_sign.len() - unit_lower.len()])
                })
                .unwrap_or(&normalized_sign)
        } else {
            &normalized_sign
        };
        let plain: f64 = normalize_decimal_separators(stripped.trim()).parse().ok()?;
        plain.is_finite().then_some(plain)
    }
}

fn normalize_decimal_separators(s: &str) -> String {
    let has_comma = s.contains(',');
    let has_dot = s.contains('.');
    match (has_comma, has_dot) {
        (true, true) => {
            let last_comma = s.rfind(',').unwrap_or(0);
            let last_dot = s.rfind('.').unwrap_or(0);
            if last_comma < last_dot {
                s.replace(',', "")
            } else {
                s.replace('.', "").replace(',', ".")
            }
        }
        (true, false) => {
            if s.matches(',').count() > 1 {
                s.replace(',', "")
            } else {
                s.replace(',', ".")
            }
        }
        _ => s.to_owned(),
    }
}

impl Value for ScalarValue<'_> {
    fn id(&self) -> String {
        self.id.into()
    }

    fn name(&self) -> String {
        self.label.clone().into_owned()
    }

    fn hit_id(&self) -> Id {
        self.id
    }

    fn label(&self) -> Cow<'static, str> {
        self.label.clone()
    }

    fn description(&self) -> Cow<'static, str> {
        self.description.clone()
    }

    fn norm(&self) -> f64 {
        self.to_norm(*self.value)
    }

    fn default_norm(&self) -> f64 {
        self.to_norm(self.default)
    }

    fn bipolar(&self) -> bool {
        self.bipolar.unwrap_or(self.min < 0.0 && self.max > 0.0)
    }

    fn steps(&self) -> usize {
        self.steps.map_or(0, |s| s as usize)
    }

    fn text(&self) -> String {
        self.formatter.format(*self.value)
    }

    fn format_at(&self, norm: f64) -> Option<String> {
        Some(self.formatter.format(self.to_plain(norm)))
    }

    fn widest_text(&self) -> Option<Cow<'static, str>> {
        self.widest_text.clone()
    }

    fn snap_ticks(&self) -> Option<Cow<'_, [f32]>> {
        let spec = self.snap.as_ref()?;
        let ticks = coarse_ticks(|n| self.to_plain(n), |p| self.to_norm(p), spec);
        (!ticks.is_empty()).then_some(Cow::Owned(ticks))
    }

    fn detents(&self) -> Option<Cow<'_, [f32]>> {
        let spec = self.snap.as_ref()?;
        if spec.detents.is_empty() {
            return None;
        }
        let mut out: Vec<f32> = spec
            .detents
            .iter()
            .copied()
            .filter(|d| d.is_finite() && *d >= self.min && *d <= self.max)
            .map(|d| self.to_norm(d) as f32)
            .collect();
        out.sort_by(f32::total_cmp);
        out.dedup_by(|a, b| (*a - *b).abs() <= 1e-6);
        (!out.is_empty()).then_some(Cow::Owned(out))
    }

    fn can_parse(&self) -> bool {
        !matches!(self.parser, Parser::Disabled)
    }

    fn parse(&self, text: &str) -> Option<f64> {
        let plain = match &self.parser {
            Parser::Default => self.parse_default(text)?,
            Parser::Disabled => return None,
            Parser::Fn(f) => f(text)?,
            Parser::Closure(f) => f(text)?,
        };
        plain.is_finite().then(|| self.to_norm(plain))
    }

    fn snapped(&self, norm: f64, mods: Mods) -> Option<f64> {
        self.snapped_detail(norm, mods).map(|(n, _)| n)
    }

    fn snapped_detail(&self, norm: f64, mods: Mods) -> Option<(f64, SnapMode)> {
        let spec = self.snap.as_ref()?;
        let outcome = snap_norm(
            norm,
            |n| self.to_plain(n),
            |p| self.to_norm(p),
            spec,
            mods.command(),
            mods.alt || (mods.shift && !mods.command()),
        );
        match outcome.mode {
            SnapMode::Free => None,
            mode => Some((outcome.norm, mode)),
        }
    }

    fn begin(&mut self) {}

    fn set(&mut self, norm: f64) {
        if !self.min.is_finite() || !self.max.is_finite() || self.max <= self.min {
            return;
        }
        let n = value_core::snap(norm, self.steps());
        let next = self.to_plain(n);
        if next.to_bits() != self.value.to_bits() {
            *self.value = next;
            self.changed = true;
        }
    }

    fn end(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snap::SnapGrid;

    #[test]
    fn tapers_round_trip_accurately() {
        for (taper, range) in [
            (Taper::Linear, -12.0..=12.0),
            (Taper::Log, 20.0..=20_000.0),
            (Taper::CubeRoot, 0.0..=5_000.0),
        ] {
            let mut v = *range.start();
            let adapter = ScalarValue::new("p", &mut v, range).taper(taper);
            for i in 0..=20 {
                let n = f64::from(i) / 20.0;
                let back = adapter.to_norm(adapter.to_plain(n));
                assert!((back - n).abs() < 1e-9, "{taper:?} at {n} -> {back}");
            }
        }
    }

    #[test]
    fn scalar_value_tracks_change_snap_and_parse() {
        let mut gain = 0.0_f64;
        let mut s = ScalarValue::new("gain", &mut gain, -24.0..=24.0)
            .label("Gain")
            .description("Output gain")
            .default(0.0)
            .unit(" dB")
            .widest_text("-24.00 dB")
            .snap(SnapSpec::db(-24.0, 24.0));

        assert!(Value::bipolar(&s));
        assert_eq!(Value::description(&s).as_ref(), "Output gain");
        assert_eq!(Value::widest_text(&s).as_deref(), Some("-24.00 dB"));
        assert!(Value::can_parse(&s));
        assert!(!s.changed());

        let parsed = Value::parse(&s, "−6,5 dB").expect("parses unicode minus and comma");
        assert!((s.to_plain(parsed) - (-6.5)).abs() < 1e-9);

        let mut hz = 440.0_f64;
        let s_hz = ScalarValue::new("hz", &mut hz, 20.0..=20_000.0).unit(" Hz");
        let p_thousands = Value::parse(&s_hz, "1,234.5 Hz").expect("parses thousands separator");
        assert!((s_hz.to_plain(p_thousands) - 1_234.5).abs() < 1e-6);

        let mut d = 0.0_f64;
        let s_dup = ScalarValue::new("dup", &mut d, -1.0..=1.0)
            .snap(SnapSpec::default().detents(&[0.0, 0.0, 0.5][..]));
        assert_eq!(
            Value::detents(&s_dup).as_deref(),
            Some(&[0.5_f32, 0.75][..])
        );

        let mods_cmd = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };
        let (snapped, mode) = Value::snapped_detail(&s, 0.6, mods_cmd).expect("grid snap");
        assert_eq!(mode, SnapMode::Grid);
        let plain = s.to_plain(snapped);
        assert!(
            (plain % 3.0).abs() < 1e-9,
            "expected 3 dB step, got {plain}"
        );

        assert!(Value::snap_ticks(&s).is_some());
        assert_eq!(Value::detents(&s).as_deref(), Some(&[0.5_f32][..]));

        Value::set(&mut s, parsed);
        assert!(s.changed());
        assert!((s.to_plain(Value::norm(&s)) - (-6.5)).abs() < 1e-9);
        assert_eq!(Value::format_at(&s, 0.5).as_deref(), Some("0.00 dB"));

        let mut ro = 1.0_f64;
        let s_ro = ScalarValue::new("ro", &mut ro, 0.0..=1.0)
            .snap(SnapSpec::new(SnapGrid::Percent5))
            .no_parse();
        assert!(!Value::can_parse(&s_ro));
        assert_eq!(Value::parse(&s_ro, "0.5"), None);

        // Shift fine-drag bypasses resting detents (returns None / Free) just like Alt.
        let mods_shift = Mods {
            shift: true,
            ..Mods::default()
        };
        assert!(
            Value::snapped_detail(&s, 0.505, Mods::default()).is_some(),
            "plain drag within 0.015 captures 0 dB detent"
        );
        assert_eq!(
            Value::snapped_detail(&s, 0.505, mods_shift),
            None,
            "Shift must bypass resting detent"
        );
        // Command+Shift keeps CoarseSnap active so ticks and snapping stay in sync.
        let mods_cmd_shift = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            shift: true,
            ..Mods::default()
        };
        assert_eq!(
            Value::snapped_detail(&s, 0.6, mods_cmd_shift).map(|(_, m)| m),
            Some(SnapMode::Grid),
            "Command+Shift must still coarse-snap"
        );
    }
}
