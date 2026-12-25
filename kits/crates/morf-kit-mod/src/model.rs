//! What the route drawings show.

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
