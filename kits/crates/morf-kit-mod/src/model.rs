//! Domain-agnostic data model for modulation routing graphs.

use std::fmt;

use morf_kit::{ModReach, Polarity};

/// Opaque identifier for a modulation source provided by the host plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct ModSourceId(pub u64);

impl ModSourceId {
    /// Creates a new source identifier from a raw integer key.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw integer key.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for ModSourceId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<u32> for ModSourceId {
    fn from(value: u32) -> Self {
        Self(u64::from(value))
    }
}

impl fmt::Display for ModSourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "src:{}", self.0)
    }
}

/// Opaque identifier for a modulation target provided by the host plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct ModTargetId(pub u64);

impl ModTargetId {
    /// Creates a new target identifier from a raw integer key.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw integer key.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for ModTargetId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<u32> for ModTargetId {
    fn from(value: u32) -> Self {
        Self(u64::from(value))
    }
}

impl fmt::Display for ModTargetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "dst:{}", self.0)
    }
}

/// Stable identifier for an individual route inside a modulation graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct ModRouteId(pub u64);

impl ModRouteId {
    /// Creates a new route identifier.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw integer key.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for ModRouteId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl fmt::Display for ModRouteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "route:{}", self.0)
    }
}

/// Whether a route's depth applies on one side (`0..=1`) or both sides (`-1..=1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ModPolarity {
    /// Depth is clamped to `[0.0, 1.0]`.
    #[default]
    Unipolar,
    /// Depth is clamped to `[-1.0, 1.0]`.
    Bipolar,
}

impl ModPolarity {
    /// Switches between [`Self::Unipolar`] and [`Self::Bipolar`].
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Unipolar => Self::Bipolar,
            Self::Bipolar => Self::Unipolar,
        }
    }

    /// Short uppercase tag suitable for compact inspector badges.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Unipolar => "UNI",
            Self::Bipolar => "BI",
        }
    }

    /// Clamps `depth` to this polarity's legal range, mapping non-finite values to `0.0`.
    #[must_use]
    pub fn clamp_depth(self, depth: f32) -> f32 {
        if !depth.is_finite() {
            return 0.0;
        }
        match self {
            Self::Unipolar => depth.clamp(0.0, 1.0),
            Self::Bipolar => depth.clamp(-1.0, 1.0),
        }
    }

    /// Neutral origin in normalized control space (`0.0` unipolar, `0.5` bipolar).
    #[must_use]
    pub const fn origin(self) -> f32 {
        match self {
            Self::Unipolar => 0.0,
            Self::Bipolar => 0.5,
        }
    }

    /// Returns the legal `(min, max)` depth bounds for this polarity.
    #[must_use]
    pub const fn bounds(self) -> (f32, f32) {
        match self {
            Self::Unipolar => (0.0, 1.0),
            Self::Bipolar => (-1.0, 1.0),
        }
    }
}

impl From<ModPolarity> for Polarity {
    fn from(value: ModPolarity) -> Self {
        match value {
            ModPolarity::Unipolar => Self::Unipolar,
            ModPolarity::Bipolar => Self::Bipolar,
        }
    }
}

impl From<Polarity> for ModPolarity {
    fn from(value: Polarity) -> Self {
        match value {
            Polarity::Unipolar => Self::Unipolar,
            Polarity::Bipolar => Self::Bipolar,
        }
    }
}

/// How a modulation route combines its shaped signal with a target parameter's base value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ModMode {
    /// Adds `depth * signal` to the target's base value (default).
    #[default]
    Add,
    /// Scales the target's base value multiplicatively.
    Multiply,
}

impl ModMode {
    /// Switches between [`Self::Add`] and [`Self::Multiply`].
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Add => Self::Multiply,
            Self::Multiply => Self::Add,
        }
    }

    /// Short uppercase tag suitable for compact inspector chips.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Add => "ADD",
            Self::Multiply => "MUL",
        }
    }

    /// Human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Add => "Add",
            Self::Multiply => "Multiply",
        }
    }
}

/// Optional input/output range remapping and exponential curvature applied to a route's source
/// signal before depth scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModRemap {
    /// Lower bound of the input window.
    pub in_min: f32,
    /// Upper bound of the input window.
    pub in_max: f32,
    /// Output value mapped from `in_min`.
    pub out_min: f32,
    /// Output value mapped from `in_max`.
    pub out_max: f32,
    /// Exponential curvature in `-1.0..=1.0` (`0.0` is linear).
    pub curve: f32,
}

impl Default for ModRemap {
    fn default() -> Self {
        Self::identity()
    }
}

impl ModRemap {
    /// Steepness factor for exponential curvature (`curve` in `-1.0..=1.0`).
    const CURVE_STEEP: f64 = 8.0;

    /// Constructs a sanitized [`ModRemap`], clamping `curve` to `-1.0..=1.0` and replacing any
    /// non-finite endpoints with safe finite defaults.
    #[must_use]
    pub fn new(in_min: f32, in_max: f32, out_min: f32, out_max: f32, curve: f32) -> Self {
        Self {
            in_min: if in_min.is_finite() { in_min } else { 0.0 },
            in_max: if in_max.is_finite() { in_max } else { 1.0 },
            out_min: if out_min.is_finite() { out_min } else { 0.0 },
            out_max: if out_max.is_finite() { out_max } else { 1.0 },
            curve: if curve.is_finite() {
                curve.clamp(-1.0, 1.0)
            } else {
                0.0
            },
        }
    }

    /// Unipolar identity remap (`0.0..=1.0 -> 0.0..=1.0`, linear).
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            in_min: 0.0,
            in_max: 1.0,
            out_min: 0.0,
            out_max: 1.0,
            curve: 0.0,
        }
    }

    /// Bipolar identity remap (`-1.0..=1.0 -> -1.0..=1.0`, linear).
    #[must_use]
    pub const fn bipolar_identity() -> Self {
        Self {
            in_min: -1.0,
            in_max: 1.0,
            out_min: -1.0,
            out_max: 1.0,
            curve: 0.0,
        }
    }

    /// Identity remap matching `polarity`'s natural signal domain.
    #[must_use]
    pub const fn for_polarity(polarity: ModPolarity) -> Self {
        match polarity {
            ModPolarity::Unipolar => Self::identity(),
            ModPolarity::Bipolar => Self::bipolar_identity(),
        }
    }

    /// Returns a copy of this remap with `curve` clamped to `-1.0..=1.0`.
    #[must_use]
    pub fn with_curve(mut self, curve: f32) -> Self {
        self.curve = if curve.is_finite() {
            curve.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        self
    }

    /// Returns `true` when this remap is linear and passes `[in_min, in_max]` through unchanged.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.curve.abs() <= 1e-6
            && (self.in_min - self.out_min).abs() <= 1e-6
            && (self.in_max - self.out_max).abs() <= 1e-6
    }

    /// Evaluates this remap deterministically at `input`, mapping `[in_min, in_max]` through the
    /// curvature transfer into `[out_min, out_max]` (supports inverted input or output ranges).
    #[must_use]
    pub fn eval(&self, input: f32) -> f32 {
        let out_min = if self.out_min.is_finite() {
            self.out_min
        } else {
            0.0
        };
        let out_max = if self.out_max.is_finite() {
            self.out_max
        } else {
            1.0
        };
        if !input.is_finite() || !self.in_min.is_finite() || !self.in_max.is_finite() {
            return out_min;
        }
        let span = f64::from(self.in_max) - f64::from(self.in_min);
        if span.abs() <= 1e-7 {
            return out_min;
        }
        let t = ((f64::from(input) - f64::from(self.in_min)) / span).clamp(0.0, 1.0);
        let k = if self.curve.is_finite() {
            f64::from(self.curve.clamp(-1.0, 1.0)) * Self::CURVE_STEEP
        } else {
            0.0
        };
        let shaped = if k.abs() < 1e-4 {
            t
        } else {
            ((k * t).exp_m1() / k.exp_m1()).clamp(0.0, 1.0)
        };
        (f64::from(out_min) + (f64::from(out_max) - f64::from(out_min)) * shaped) as f32
    }
}

/// Whether a candidate source-to-target connection is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModConnectionStatus {
    Allowed,
    Rejected,
}

/// Plugin-supplied predicate deciding whether a source may connect to a target.
pub trait ModLegality {
    /// Returns `true` when `source` is legally allowed to modulate `target`.
    fn can_connect(&self, source: ModSourceId, target: ModTargetId) -> bool;

    /// Returns the structured connection status for `(source, target)`.
    fn legality(&self, source: ModSourceId, target: ModTargetId) -> ModConnectionStatus {
        if self.can_connect(source, target) {
            ModConnectionStatus::Allowed
        } else {
            ModConnectionStatus::Rejected
        }
    }
}

/// Wrapper implementing [`ModLegality`] from any closure.
#[derive(Debug, Clone, Copy)]
pub struct FnLegality<F>(pub F);

impl<F: Fn(ModSourceId, ModTargetId) -> bool> ModLegality for FnLegality<F> {
    fn can_connect(&self, source: ModSourceId, target: ModTargetId) -> bool {
        (self.0)(source, target)
    }
}

/// Convenience legality policy that permits every source-to-target pair.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAllLegality;

impl ModLegality for AllowAllLegality {
    fn can_connect(&self, _source: ModSourceId, _target: ModTargetId) -> bool {
        true
    }
}

/// Display metadata supplied by a plugin for a source or target port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModPortDesc<Id> {
    pub id: Id,
    pub label: String,
    /// Optional index into `Tokens::color.series(slot)` for consistent cable and badge colour.
    pub accent_slot: Option<u8>,
}

impl<Id> ModPortDesc<Id> {
    /// Creates a new port descriptor with an optional palette series slot.
    #[must_use]
    pub fn new(id: Id, label: impl Into<String>, accent_slot: Option<u8>) -> Self {
        Self {
            id,
            label: label.into(),
            accent_slot,
        }
    }
}

/// A single directed modulation route from a source to a target.
#[derive(Debug, Clone, PartialEq)]
pub struct ModRoute {
    pub id: ModRouteId,
    pub source: ModSourceId,
    pub target: ModTargetId,
    /// Normalized modulation depth: `[0.0, 1.0]` unipolar, `[-1.0, 1.0]` bipolar.
    pub depth: f32,
    pub polarity: ModPolarity,
    /// Combination mode: additive (`Add`) or multiplicative (`Multiply`).
    pub mode: ModMode,
    /// Optional input/output range remap and curvature applied to the source signal.
    pub remap: Option<ModRemap>,
    pub bypassed: bool,
    pub solo: bool,
    /// Optional custom label overriding the `source → target` inspector caption.
    pub label: Option<String>,
}

impl ModRoute {
    /// Creates a route with `depth` clamped to `polarity`, additive mode, and no remap.
    #[must_use]
    pub fn new(
        id: ModRouteId,
        source: ModSourceId,
        target: ModTargetId,
        depth: f32,
        polarity: ModPolarity,
    ) -> Self {
        Self {
            id,
            source,
            target,
            depth: polarity.clamp_depth(depth),
            polarity,
            mode: ModMode::Add,
            remap: None,
            bypassed: false,
            solo: false,
            label: None,
        }
    }

    /// Sets the route combination mode ([`ModMode::Add`] or [`ModMode::Multiply`]).
    #[must_use]
    pub const fn with_mode(mut self, mode: ModMode) -> Self {
        self.mode = mode;
        self
    }

    /// Sets an optional signal [`ModRemap`] on this route.
    #[must_use]
    pub const fn with_remap(mut self, remap: Option<ModRemap>) -> Self {
        self.remap = remap;
        self
    }

    /// Shapes a raw source value through [`Self::remap`] if configured.
    #[must_use]
    pub fn shape_signal(&self, source_value: f32) -> f32 {
        let clean = if source_value.is_finite() {
            source_value
        } else {
            0.0
        };
        match self.remap {
            Some(remap) => remap.eval(clean),
            None => clean,
        }
    }

    /// Evaluates the modulated target parameter value in `0.0..=1.0` for `base_norm` and
    /// `source_value` (`0.0..=1.0` unipolar, `-1.0..=1.0` bipolar, or custom input range when
    /// [`Self::remap`] is present).
    ///
    /// - [`ModMode::Add`]: `(base + eff_depth * shaped).clamp(0.0, 1.0)`.
    /// - [`ModMode::Multiply`]:
    ///   - unipolar: `base * (1.0 - eff_depth + eff_depth * shaped)` (depth `0` is identity,
    ///     depth `1` scales directly by `shaped`);
    ///   - bipolar: `base * (1.0 + eff_depth * shaped).max(0.0)` (depth `0` or signal `0` is
    ///     identity, `+1` boosts up to `2×`, `-1` attenuates to `0`).
    #[must_use]
    pub fn apply(
        &self,
        base_norm: f32,
        source_value: f32,
        audition_offset: f32,
        any_solo: bool,
    ) -> f32 {
        let base = if base_norm.is_finite() {
            base_norm.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if !self.is_audible(any_solo) {
            return base;
        }
        let eff = self.effective_depth(audition_offset, any_solo);
        let shaped = self.shape_signal(source_value);
        let out = match self.mode {
            ModMode::Add => base + eff * shaped,
            ModMode::Multiply => match self.polarity {
                ModPolarity::Unipolar => base * (1.0 - eff + eff * shaped).max(0.0),
                ModPolarity::Bipolar => base * (1.0 + eff * shaped).max(0.0),
            },
        };
        if out.is_finite() {
            out.clamp(0.0, 1.0)
        } else {
            base
        }
    }

    /// Returns `true` if this route contributes signal given whether any route is soloed.
    #[must_use]
    pub const fn is_audible(&self, any_solo: bool) -> bool {
        !self.bypassed && (!any_solo || self.solo)
    }

    /// Effective modulation depth including an optional hover-audition offset and solo/bypass gate.
    #[must_use]
    pub fn effective_depth(&self, audition_offset: f32, any_solo: bool) -> f32 {
        if !self.is_audible(any_solo) {
            return 0.0;
        }
        let offset = if audition_offset.is_finite() {
            audition_offset
        } else {
            0.0
        };
        self.polarity.clamp_depth(self.depth + offset)
    }

    /// Converts this route into a [`ModReach`] overlay for a knob at `base_norm`.
    #[must_use]
    pub fn to_mod_reach(
        &self,
        base_norm: f32,
        live_value: Option<f32>,
        audition_offset: f32,
        any_solo: bool,
    ) -> ModReach {
        let base = if base_norm.is_finite() {
            base_norm.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (lo, hi) = if self.mode == ModMode::Add && self.remap.is_none() {
            let eff = self.effective_depth(audition_offset, any_solo);
            match self.polarity {
                ModPolarity::Unipolar => {
                    let end = (base + eff).clamp(0.0, 1.0);
                    (base.min(end), base.max(end))
                }
                ModPolarity::Bipolar => {
                    let span = eff.abs();
                    let lo = (base - span).clamp(0.0, 1.0);
                    let hi = (base + span).clamp(0.0, 1.0);
                    (lo, hi)
                }
            }
        } else {
            let (sig_lo, sig_hi) = match self.remap {
                Some(r) => (r.in_min, r.in_max),
                None => self.polarity.bounds(),
            };
            let a = self.apply(base, sig_lo, audition_offset, any_solo);
            let b = self.apply(base, sig_hi, audition_offset, any_solo);
            (a.min(b), a.max(b))
        };
        let live = live_value
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0));
        ModReach::new(lo, hi).with_live(live)
    }
}

/// Atomic change applied to a modulation graph, suitable for undo/redo `History` integration.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ModRouteDelta {
    Connect {
        route: ModRoute,
    },
    SetDepth {
        route: ModRouteId,
        prev_depth: f32,
        prev_polarity: ModPolarity,
        depth: f32,
        polarity: ModPolarity,
    },
    TogglePolarity {
        route: ModRouteId,
        prev_polarity: ModPolarity,
        prev_depth: f32,
        polarity: ModPolarity,
        depth: f32,
    },
    SetMode {
        route: ModRouteId,
        prev_mode: ModMode,
        mode: ModMode,
    },
    SetRemap {
        route: ModRouteId,
        prev_remap: Option<ModRemap>,
        remap: Option<ModRemap>,
    },
    SetBypass {
        route: ModRouteId,
        bypassed: bool,
    },
    SetSolo {
        route: ModRouteId,
        solo: bool,
    },
    Delete {
        removed: ModRoute,
    },
}

/// Gesture-bracket edit emitted by [`crate::ModGraphState`] for `History` integration.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ModEdit {
    Begin { label: &'static str },
    Preview(ModRouteDelta),
    Commit(ModRouteDelta),
    Cancel,
}

impl ModEdit {
    /// Returns `true` for gesture-terminating events (`Commit` or `Cancel`).
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Commit(_) | Self::Cancel)
    }
}

/// Compact, domain-agnostic view model for one row of the borderless tonal route inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteInspectorRow {
    pub id: ModRouteId,
    pub source: ModSourceId,
    pub target: ModTargetId,
    pub source_label: String,
    pub target_label: String,
    pub caption: Option<String>,
    pub depth: f32,
    pub depth_text: String,
    pub polarity: ModPolarity,
    pub mode: ModMode,
    pub remap: Option<ModRemap>,
    pub has_remap: bool,
    pub bypassed: bool,
    pub solo: bool,
    pub audible: bool,
    pub selected: bool,
    pub auditioning: bool,
    pub accent_slot: Option<u8>,
}

/// Formats normalized modulation depth as a concise percentage readout (e.g. `+45%`, `-20%`).
#[must_use]
pub fn format_depth_percent(depth: f32, polarity: ModPolarity) -> String {
    let clamped = polarity.clamp_depth(depth);
    let pct = (clamped * 100.0).round() as i32;
    match polarity {
        ModPolarity::Bipolar if pct > 0 => format!("+{pct}%"),
        _ => format!("{pct}%"),
    }
}
