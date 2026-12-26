//! Pure, zero-dependency Unified Design Plane data types and declarative surface resolver.
//!
//! Kept free of `morf` / platform dependencies so formal symbolic proofs (`#[cfg(kani)]`) verify
//! the exact production policy table exhaustively over every input combination.

#[cfg(kani_standalone)]
use super::plane::{Plane, PlaneRole};
#[cfg(not(kani_standalone))]
use morf::theme::{Plane, PlaneRole};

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
    /// Secondary accent colour role (from `AccentScope::Secondary`).
    Secondary,
    OnAccent,
    Success,
    Warning,
    Danger,
    Hairline,
}

impl Tone {
    /// The tone that names `plane`'s surface.
    #[inline]
    #[must_use]
    pub const fn of(plane: Plane) -> Self {
        match plane {
            Plane::Well => Self::Well,
            Plane::Page => Self::Canvas,
            Plane::Panel => Self::Surface,
            Plane::Raised => Self::Raised,
            Plane::Overlay => Self::Overlay,
        }
    }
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

impl Role {
    /// How this role moves from its parent's plane.
    #[inline]
    #[must_use]
    pub const fn plane_role(self) -> PlaneRole {
        match self {
            Self::Canvas => PlaneRole::Page,
            Self::Section | Self::Scrim => PlaneRole::Inherit,
            Self::Group | Self::Control => PlaneRole::Card,
            Self::Inset | Self::Field => PlaneRole::Well,
            Self::Floating | Self::Modal => PlaneRole::Overlay,
        }
    }

    /// The plane a surface of this role sits on when it stands directly on the page: what naming a
    /// parent by role alone can say about where that parent is.
    #[inline]
    #[must_use]
    pub const fn assumed_plane(self) -> Plane {
        match self {
            Self::Control => Plane::Raised,
            _ => Plane::Page.enter(self.plane_role()),
        }
    }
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

/// Whether a surface draws a boundary. There is no decorative edge: a line is either absent or meets
/// WCAG 1.4.11.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Edge {
    #[default]
    None,
    /// Interactive control boundary meeting WCAG 1.4.11 >= 3:1 non-text contrast.
    Control,
}

/// What separates one surface from the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub enum Separation {
    /// Lightness steps alone.
    #[default]
    Tonal,
    /// High-contrast mode: every boundary also draws an [`Edge::Control`].
    Edged,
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
    /// The plane this surface and its children sit on.
    pub plane: Plane,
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

/// The surface law: what a `role` on `parent` paints.
///
/// 1. A filled surface takes the plane [`Plane::enter`] gives it, so it never merges with its parent.
/// 2. Nothing is bordered at rest; only an explicit outline or [`Separation::Edged`] draws an edge.
/// 3. Focus is a ring, never an edge, and a disabled surface has neither ring nor state layers.
#[must_use]
pub const fn treat(role: Role, parent: Plane, e: Emphasis, s: State, sep: Separation) -> Treatment {
    let control = matches!(role, Role::Control);
    let accented = (control && (matches!(e, Emphasis::Ink) || s.has(State::SELECTED)))
        || (matches!(role, Role::Field) && s.has(State::SELECTED));
    // Resting outline and quiet controls show their parent through.
    let clear = matches!(role, Role::Section | Role::Scrim)
        || (control && !accented && matches!(e, Emphasis::Outline | Emphasis::Quiet));
    let plane = if clear {
        parent
    } else {
        parent.enter(role.plane_role())
    };
    let edged = matches!(sep, Separation::Edged)
        && !accented
        && !matches!(role, Role::Canvas | Role::Section | Role::Scrim)
        && !(control && matches!(e, Emphasis::Quiet));
    Treatment {
        plane,
        fill: if accented {
            Tone::Accent
        } else {
            Tone::of(plane)
        },
        edge: if edged || (control && matches!(e, Emphasis::Outline)) {
            Edge::Control
        } else {
            Edge::None
        },
        lift: if matches!(role, Role::Floating | Role::Modal) {
            Elevation::Floating
        } else {
            Elevation::Flat
        },
        opaque: !clear,
        ring: if s.has(State::FOCUS_VISIBLE) && !s.has(State::DISABLED) {
            Ring::Outset
        } else {
            Ring::None
        },
        ink: if accented { Tone::OnAccent } else { Tone::Ink },
    }
}

/// Gestalt spatial & semantic proximity rhythm derived from a base spacing unit `u`:
/// `pair < peer < group < section` (`0.5u`, `1u`, `2u`, `3u`: 4/8/16/24 on an 8 px grid).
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
            group: u * 2.0,
            section: u * 3.0,
        }
    }
}

/// The smallest radius a corner nested in a rounded parent takes.
pub const MIN_NESTED_RADIUS: f32 = 2.0;

/// Concentric corner radius `max(parent_r - pad, MIN_NESTED_RADIUS)`, never above `parent_r`: a
/// rounded parent never holds a square corner. Total on all IEEE-754 inputs: a square or non-finite
/// `parent_r` returns `0.0`; a non-finite or non-positive `pad` preserves `parent_r`.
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
    if r >= MIN_NESTED_RADIUS {
        r
    } else if parent_r < MIN_NESTED_RADIUS {
        parent_r
    } else {
        MIN_NESTED_RADIUS
    }
}
