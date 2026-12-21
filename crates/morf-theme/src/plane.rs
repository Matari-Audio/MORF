//! The five tonal planes and how a subtree steps between them.
//!
//! Dependency-free so the kit's formal proofs can compile this file on its own.

/// One rung of the tonal ladder, darkest-to-lightest on a dark ground and mirrored on a light one.
/// Depth is a lightness step, never a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
#[repr(u8)]
pub enum Plane {
    /// Recessed: plots, lanes, text fields.
    Well,
    /// The window ground.
    #[default]
    Page,
    /// Cards, bars, inspectors.
    Panel,
    /// A card in a card, a resting tonal control.
    Raised,
    /// Menus, popovers, dialogs.
    Overlay,
}

impl Plane {
    /// Every plane in ladder order.
    pub const ALL: [Self; 5] = [
        Self::Well,
        Self::Page,
        Self::Panel,
        Self::Raised,
        Self::Overlay,
    ];

    /// The plane a child with `role` sits on when its parent sits on `self`.
    ///
    /// A card or a well never lands on its parent's plane: a card steps one rung up (and folds back
    /// from the top of the ladder), a well drops to [`Plane::Well`], and a well inside a well
    /// returns to the adjacent [`Plane::Page`].
    #[inline]
    #[must_use]
    pub const fn enter(self, role: PlaneRole) -> Self {
        match role {
            PlaneRole::Inherit => self,
            PlaneRole::Page => Self::Page,
            PlaneRole::Well => match self {
                Self::Well => Self::Page,
                _ => Self::Well,
            },
            PlaneRole::Card => match self {
                Self::Well => Self::Page,
                Self::Page => Self::Panel,
                Self::Panel | Self::Overlay => Self::Raised,
                Self::Raised => Self::Overlay,
            },
            PlaneRole::Overlay => Self::Overlay,
        }
    }
}

/// What an element does to the plane it inherits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum PlaneRole {
    /// Stays on the parent's plane and paints no surface of its own.
    #[default]
    Inherit,
    /// Drops into a recessed ground.
    Well,
    /// Returns to the window ground.
    Page,
    /// Steps one plane up from the parent.
    Card,
    /// Floats above everything.
    Overlay,
}

/// Which accent a subtree's controls and readouts use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum AccentScope {
    #[default]
    Primary,
    Secondary,
    Tertiary,
    /// The ink itself: a section with no hue of its own.
    Neutral,
    /// Modulation sources and depths.
    Modulation,
    Positive,
    Warn,
    Danger,
    Info,
}

impl AccentScope {
    /// Every scope, in the order [`crate::ColorTokens`] stores them.
    pub const ALL: [Self; 9] = [
        Self::Primary,
        Self::Secondary,
        Self::Tertiary,
        Self::Neutral,
        Self::Modulation,
        Self::Positive,
        Self::Warn,
        Self::Danger,
        Self::Info,
    ];
}

/// The inherited drawing context: the plane an element sits on and its accent scope, resolved
/// top-down while the tree is emitted. A cached drawing is valid only for the context it was made in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PlaneContext {
    pub plane: Plane,
    /// `None` until an ancestor sets a scope; reads as [`AccentScope::Primary`].
    pub accent: Option<AccentScope>,
}

impl PlaneContext {
    /// The context inside an element with `role` and an optional accent override.
    #[inline]
    #[must_use]
    pub const fn enter(self, role: PlaneRole, accent: Option<AccentScope>) -> Self {
        Self {
            plane: self.plane.enter(role),
            accent: match accent {
                Some(_) => accent,
                None => self.accent,
            },
        }
    }

    /// The accent scope in force.
    #[inline]
    #[must_use]
    pub const fn scope(self) -> AccentScope {
        match self.accent {
            Some(scope) => scope,
            None => AccentScope::Primary,
        }
    }

    /// A distinct value per `(plane, accent)` pair, for cache keys.
    #[inline]
    #[must_use]
    pub const fn key(self) -> u64 {
        let accent = match self.accent {
            Some(scope) => scope as u64 + 1,
            None => 0,
        };
        (self.plane as u64) << 8 | accent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_and_wells_never_land_on_their_parents_plane() {
        for parent in Plane::ALL {
            for role in [PlaneRole::Card, PlaneRole::Well] {
                assert_ne!(parent.enter(role), parent, "{role:?} in {parent:?} merges");
            }
            let gap = (parent.enter(PlaneRole::Card) as i8 - parent as i8).abs();
            assert_eq!(gap, 1, "a card in {parent:?} must take an adjacent plane");
            assert_eq!(parent.enter(PlaneRole::Inherit), parent);
        }
        assert_eq!(Plane::Well.enter(PlaneRole::Well), Plane::Page);
    }

    #[test]
    fn context_keys_are_unique_and_accents_inherit() {
        let mut keys = std::collections::HashSet::new();
        for plane in Plane::ALL {
            for accent in std::iter::once(None).chain(AccentScope::ALL.map(Some)) {
                let ctx = PlaneContext { plane, accent };
                assert!(keys.insert(ctx.key()), "{ctx:?} shares a key");
                assert_eq!(ctx.enter(PlaneRole::Card, None).accent, accent);
            }
        }
        for (i, scope) in AccentScope::ALL.into_iter().enumerate() {
            assert_eq!(scope as usize, i, "{scope:?} is stored out of order");
        }
    }
}
