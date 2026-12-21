//! Pure, zero-dependency Unified Design Plane data types and declarative surface resolver.
//!
//! Kept free of `morf` / platform dependencies so formal symbolic proofs (`#[cfg(kani)]`) verify
//! the exact production policy table exhaustively over every input combination.

/// A colour role. Components name a tone; the palette gives its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Tone {
    Canvas,
    Surface,
    Raised,
    /// Floating surface rung above [`Tone::Raised`] for menus, popovers, and modals
    /// (`Well -> Canvas -> Surface -> Raised -> Overlay`).
    Overlay,
    Field,
    Well,
    Ink,
    Dim,
    Accent,
    OnAccent,
    Success,
    Warning,
    Danger,
    Hairline,
}

/// Structural surface role in the Unified Design Plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Role {
    #[default]
    Canvas,
    Section,
    Group,
    Inset,
    Control,
    Field,
    Floating,
    Modal,
    Scrim,
}

/// Visual emphasis within a layer (`Ink` = primary action).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Emphasis {
    /// Primary filled action; filled shape is the affordance (`Edge::None`).
    Ink,
    /// Secondary tonal fill.
    #[default]
    Tonal,
    /// Transparent fill with explicit interactive control boundary.
    Outline,
    /// Borderless, transparent at rest; responds via state layers.
    Quiet,
}

/// Packed interaction-state bitflags (`Copy`, zero-allocation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct State(pub u8);

impl State {
    pub const NONE: Self = Self(0);
    pub const HOVER: Self = Self(1 << 0);
    pub const PRESS: Self = Self(1 << 1);
    pub const FOCUS_VISIBLE: Self = Self(1 << 2);
    pub const SELECTED: Self = Self(1 << 3);
    pub const DISABLED: Self = Self(1 << 4);
    pub const OPEN: Self = Self(1 << 5);
    pub const DRAG: Self = Self(1 << 6);

    #[inline]
    #[must_use]
    pub const fn has(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0 && flag.0 != 0
    }

    #[inline]
    #[must_use]
    pub const fn with(self, flag: Self) -> Self {
        Self(self.0 | flag.0)
    }

    #[inline]
    #[must_use]
    pub const fn without(self, flag: Self) -> Self {
        Self(self.0 & !flag.0)
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Packs the four common interactive control flags into a [`State`].
    #[inline]
    #[must_use]
    pub const fn interactive(hover: bool, press: bool, focus: bool, selected: bool) -> Self {
        let mut s = 0u8;
        if hover {
            s |= Self::HOVER.0;
        }
        if press {
            s |= Self::PRESS.0;
        }
        if focus {
            s |= Self::FOCUS_VISIBLE.0;
        }
        if selected {
            s |= Self::SELECTED.0;
        }
        Self(s)
    }
}

/// Boundary stroke taxonomy: passive structural hairline vs. WCAG 1.4.11 >=3:1 control edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Edge {
    #[default]
    None,
    /// Quiet passive divider (~14-15% contrast).
    Hairline,
    /// Interactive control boundary meeting WCAG 1.4.11 >= 3:1 non-text contrast.
    Control,
}

/// Surface separation strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Separation {
    #[default]
    Tonal,
    Hairline,
}

/// Accent fill rendering mode.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum AccentFill {
    #[default]
    Flat,
    Ramp {
        tail: f32,
    },
}

/// Focus-ring placement rendered via blur-0 spread shadow (never overwrites `.stroke()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Ring {
    #[default]
    None,
    Inset,
    Outset,
}

/// Elevation shadow tier resolved by [`treat`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Elevation {
    #[default]
    Flat,
    Raised,
    Floating,
}

/// Discrete surface treatment produced by [`treat`] and formally verified by Kani.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Treatment {
    pub fill: Tone,
    pub edge: Edge,
    pub lift: Elevation,
    pub opaque: bool,
    pub ring: Ring,
    pub ink: Tone,
}

/// Whether hover and press/drag state layers are active for `s`.
/// Disabled controls always suppress hover/press state layers.
#[inline]
#[must_use]
pub const fn active_layers(s: State) -> (bool, bool) {
    if s.has(State::DISABLED) {
        (false, false)
    } else {
        (
            s.has(State::HOVER),
            s.has(State::PRESS) || s.has(State::DRAG),
        )
    }
}

/// Pure, first-principles Unified Design Plane decision table.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "pure exhaustive policy decision table verified directly by Kani"
)]
pub const fn treat(
    role: Role,
    parent: Role,
    e: Emphasis,
    s: State,
    sep: Separation,
    dark: bool,
    tonal_gap: bool,
    fill_clears_3_1: bool,
) -> Treatment {
    let disabled = s.has(State::DISABLED);
    let selected = s.has(State::SELECTED);
    let ring = if s.has(State::FOCUS_VISIBLE) && !disabled {
        Ring::Outset
    } else {
        Ring::None
    };

    match role {
        Role::Canvas | Role::Section => Treatment {
            fill: Tone::Canvas,
            edge: Edge::None,
            lift: Elevation::Flat,
            opaque: true,
            ring,
            ink: Tone::Ink,
        },
        Role::Scrim => Treatment {
            fill: Tone::Well,
            edge: Edge::None,
            lift: Elevation::Flat,
            opaque: false,
            ring,
            ink: Tone::Ink,
        },
        Role::Group => {
            let nested = matches!(parent, Role::Group | Role::Inset);
            let edge = if !nested && (!tonal_gap || matches!(sep, Separation::Hairline)) {
                Edge::Hairline
            } else {
                Edge::None
            };
            Treatment {
                fill: Tone::Surface,
                edge,
                lift: Elevation::Flat,
                opaque: true,
                ring,
                ink: Tone::Ink,
            }
        }
        Role::Inset => {
            let nested = matches!(parent, Role::Group | Role::Inset);
            let edge = if !nested && (!tonal_gap || matches!(sep, Separation::Hairline)) {
                Edge::Hairline
            } else {
                Edge::None
            };
            Treatment {
                fill: Tone::Well,
                edge,
                lift: Elevation::Flat,
                opaque: true,
                ring,
                ink: Tone::Ink,
            }
        }
        Role::Control => match e {
            Emphasis::Ink => Treatment {
                fill: Tone::Accent,
                edge: Edge::None,
                lift: if !dark {
                    Elevation::Raised
                } else {
                    Elevation::Flat
                },
                opaque: true,
                ring,
                ink: Tone::OnAccent,
            },
            Emphasis::Tonal => {
                let (fill, ink) = if selected {
                    (Tone::Accent, Tone::OnAccent)
                } else {
                    (Tone::Field, Tone::Ink)
                };
                Treatment {
                    fill,
                    edge: if !fill_clears_3_1 {
                        Edge::Control
                    } else {
                        Edge::None
                    },
                    lift: Elevation::Flat,
                    opaque: true,
                    ring,
                    ink,
                }
            }
            Emphasis::Outline => {
                let (fill, ink, opaque) = if selected {
                    (Tone::Accent, Tone::OnAccent, true)
                } else {
                    (Tone::Field, Tone::Ink, false)
                };
                Treatment {
                    fill,
                    edge: Edge::Control,
                    lift: Elevation::Flat,
                    opaque,
                    ring,
                    ink,
                }
            }
            Emphasis::Quiet => {
                let (fill, ink, opaque) = if selected {
                    (Tone::Accent, Tone::OnAccent, true)
                } else {
                    (Tone::Field, Tone::Ink, false)
                };
                Treatment {
                    fill,
                    edge: Edge::None,
                    lift: Elevation::Flat,
                    opaque,
                    ring,
                    ink,
                }
            }
        },
        Role::Field => {
            let (fill, ink) = if selected {
                (Tone::Accent, Tone::OnAccent)
            } else {
                (Tone::Field, Tone::Ink)
            };
            Treatment {
                fill,
                edge: if !fill_clears_3_1 {
                    Edge::Control
                } else {
                    Edge::None
                },
                lift: Elevation::Flat,
                opaque: true,
                ring,
                ink,
            }
        }
        Role::Floating | Role::Modal => Treatment {
            fill: Tone::Overlay,
            edge: if dark || matches!(sep, Separation::Hairline) {
                Edge::Hairline
            } else {
                Edge::None
            },
            lift: Elevation::Floating,
            opaque: true,
            ring,
            ink: Tone::Ink,
        },
    }
}

/// Gestalt spatial & semantic proximity rhythm derived from a base spacing unit `u`:
/// `pair < peer < group < section` (`0.5u`, `1.0u`, `1.75u`, `3.0u`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rhythm {
    /// Tight semantic coupling (title <-> subtitle, label <-> value).
    pub pair: f32,
    /// Sibling controls within a group.
    pub peer: f32,
    /// Breathing room after a heading pair and inner group padding.
    pub group: f32,
    /// Separation between distinct semantic sections (replaces box borders).
    pub section: f32,
}

impl Rhythm {
    /// Derives a sanitized, strictly ordered Gestalt rhythm from base spacing `unit` (clamped
    /// into `[1.0, 64.0]`; non-finite inputs fall back to `8.0`).
    #[inline]
    #[must_use]
    pub const fn from_unit(unit: f32) -> Self {
        let u = if !unit.is_finite() {
            8.0
        } else if unit < 1.0 {
            1.0
        } else if unit > 64.0 {
            64.0
        } else {
            unit
        };
        Self {
            pair: u * 0.5,
            peer: u,
            group: u * 1.75,
            section: u * 3.0,
        }
    }
}

/// Concentric corner radius `max(0, parent_r - pad)`. Total on all IEEE-754 inputs: non-finite
/// or non-positive `parent_r` returns `0.0`; non-finite or non-positive `pad` preserves `parent_r`.
#[inline]
#[must_use]
pub const fn concentric(parent_r: f32, pad: f32) -> f32 {
    if !parent_r.is_finite() || parent_r <= 0.0 {
        return 0.0;
    }
    if !pad.is_finite() || pad <= 0.0 {
        return parent_r;
    }
    let r = parent_r - pad;
    if r > 0.0 { r } else { 0.0 }
}
