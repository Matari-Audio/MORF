//! Modulation route data models, target range aggregation, and readout formatting.

use std::fmt;

use morf_kit::{ModReach, Tokens, Tone};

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
    /// Short uppercase tag suitable for compact inspector chips.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Add => "ADD",
            Self::Multiply => "MUL",
        }
    }
}

/// One modulation route's sample targeting a parameter, used by [`ModTargetSummary::from_routes`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModRouteSample {
    /// Signed route depth (`-1.0..=1.0`; positive or negative one-sided for unipolar routes).
    pub depth: f32,
    /// Current real-time signed offset contributed by this route in normalized target space.
    pub live_offset: f32,
    pub polarity: ModPolarity,
    pub mode: ModMode,
    /// Palette series slot identifying the modulation source's colour tint.
    pub tone_slot: u8,
    /// Whether this route is active (not bypassed or muted).
    pub enabled: bool,
}

impl Default for ModRouteSample {
    fn default() -> Self {
        Self {
            depth: 0.0,
            live_offset: 0.0,
            polarity: ModPolarity::Unipolar,
            mode: ModMode::Add,
            tone_slot: 0,
            enabled: true,
        }
    }
}

/// Aggregated modulation bounds, live position, net depth, and dominant source tone for one target.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ModTargetSummary {
    /// Lower reachable bound in normalized `0.0..=1.0` parameter space.
    pub lo: f32,
    /// Upper reachable bound in normalized `0.0..=1.0` parameter space.
    pub hi: f32,
    /// Current live modulated position in normalized `0.0..=1.0` parameter space.
    pub live_norm: f32,
    /// Summed signed depth across enabled routes, clamped to `[-1.0, 1.0]`.
    pub net_delta: f32,
    /// Palette series slot of the enabled route with the largest absolute depth.
    pub primary_tone_slot: Option<u8>,
    /// Number of enabled routes targeting this parameter.
    pub active_count: usize,
}

impl ModTargetSummary {
    /// Aggregates all enabled routes targeting a parameter at `base_norm` (clamped to `0.0..=1.0`).
    ///
    /// Disabled routes (`enabled == false`) are ignored. [`ModMode::Multiply`] scales a route's
    /// effective reach by `base_norm`, and `primary_tone_slot` selects the enabled route with the
    /// largest effective reach (tie-breaking on raw `depth.abs()`). Non-finite inputs are treated
    /// as `0.0`, and per-route live offsets are bounded so finite extremes cannot overflow.
    #[must_use]
    pub fn from_routes(base_norm: f32, routes: &[ModRouteSample]) -> Self {
        let base = if base_norm.is_finite() {
            base_norm.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut lo_delta = 0.0_f64;
        let mut hi_delta = 0.0_f64;
        let mut live_sum = 0.0_f64;
        let mut depth_sum = 0.0_f64;
        let mut active_count = 0_usize;
        let mut primary_tone_slot = None;
        let mut strongest: Option<(f32, f32)> = None;

        for route in routes {
            if !route.enabled {
                continue;
            }
            active_count += 1;
            let depth = if route.depth.is_finite() {
                route.depth.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let live = if route.live_offset.is_finite() {
                route.live_offset.clamp(-2.0, 2.0)
            } else {
                0.0
            };
            let effective = match route.mode {
                ModMode::Add => depth,
                ModMode::Multiply => depth * base,
            };
            match route.polarity {
                ModPolarity::Bipolar => {
                    let mag = f64::from(effective.abs());
                    lo_delta -= mag;
                    hi_delta += mag;
                }
                ModPolarity::Unipolar => {
                    if effective >= 0.0 {
                        hi_delta += f64::from(effective);
                    } else {
                        lo_delta += f64::from(effective);
                    }
                }
            }
            live_sum += f64::from(live);
            depth_sum += f64::from(depth);

            let rank = (effective.abs(), depth.abs());
            if strongest.is_none_or(|best| rank > best) {
                strongest = Some(rank);
                primary_tone_slot = Some(route.tone_slot);
            }
        }

        let base_f64 = f64::from(base);
        let lo = (base_f64 + lo_delta).clamp(0.0, 1.0) as f32;
        let hi = (base_f64 + hi_delta).clamp(0.0, 1.0) as f32;
        let raw_live = base_f64 + live_sum;
        let live_norm = if raw_live.is_finite() {
            raw_live.clamp(0.0, 1.0) as f32
        } else {
            base
        };
        let net_delta = depth_sum.clamp(-1.0, 1.0) as f32;

        Self {
            lo: lo.min(hi),
            hi: hi.max(lo),
            live_norm,
            net_delta,
            primary_tone_slot,
            active_count,
        }
    }

    /// Returns `true` when at least one enabled route targets this parameter.
    #[must_use]
    pub const fn is_modulated(&self) -> bool {
        self.active_count > 0
    }

    /// Converts this summary into a [`ModReach`] for controls that draw modulation ranges, or
    /// `None` if no enabled routes are present.
    #[must_use]
    pub fn to_mod_reach(&self, t: &Tokens) -> Option<ModReach> {
        if self.active_count == 0 {
            return None;
        }
        let color = match self.primary_tone_slot {
            Some(slot) => t.color.series(slot),
            None => t.tone(Tone::Accent),
        };
        Some(
            ModReach::new(self.lo, self.hi)
                .with_live(Some(self.live_norm))
                .with_color(color),
        )
    }
}

/// Informative modulated-value readout pairing base text with optional live and delta readouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModReadout<'a> {
    /// Base (unmodulated) value readout (e.g. `"440 Hz"`).
    pub base: &'a str,
    /// Optional live modulated value readout (e.g. `"880 Hz"`).
    pub live: Option<&'a str>,
    /// Optional formatted modulation delta (e.g. `"+50%"`).
    pub delta: Option<&'a str>,
}

impl<'a> ModReadout<'a> {
    /// Creates a readout with only the base value populated.
    #[must_use]
    pub const fn new(base: &'a str) -> Self {
        Self {
            base,
            live: None,
            delta: None,
        }
    }

    /// Attaches a live modulated value string.
    #[must_use]
    pub const fn with_live(mut self, live: &'a str) -> Self {
        self.live = Some(live);
        self
    }

    /// Attaches a formatted modulation delta string.
    #[must_use]
    pub const fn with_delta(mut self, delta: &'a str) -> Self {
        self.delta = Some(delta);
        self
    }

    /// Formats a single compact line (e.g. `"440 Hz → 880 Hz (+50%)"`).
    #[must_use]
    pub fn format_compact(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for ModReadout<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.base)?;
        if let Some(live) = self.live.filter(|s| !s.is_empty()) {
            write!(f, " → {live}")?;
        }
        if let Some(delta) = self.delta.filter(|s| !s.is_empty()) {
            write!(f, " ({delta})")?;
        }
        Ok(())
    }
}

/// Compact, domain-agnostic view model for one row of the borderless tonal route inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteInspectorRow {
    pub id: ModRouteId,
    pub source_label: String,
    pub target_label: String,
    pub depth: f32,
    pub depth_text: String,
    pub polarity: ModPolarity,
    pub mode: ModMode,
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
