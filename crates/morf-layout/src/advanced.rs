#![forbid(unsafe_code)]
//! Layout primitives: host shortage scaling and pinned overlay positioning (`Pin`, `PinAnchor`).

use std::fmt;

use morf_core::{Rect, Size};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InsufficientSpace {
    pub needs: (f32, f32),
    pub offered: (f32, f32),
}

impl InsufficientSpace {
    pub fn check(needs: Size, offered: Size) -> Result<(), Self> {
        if offered.w + 1e-3 >= needs.w && offered.h + 1e-3 >= needs.h {
            Ok(())
        } else {
            Err(Self::new(needs, offered))
        }
    }

    pub const fn new(needs: Size, offered: Size) -> Self {
        Self {
            needs: (needs.w, needs.h),
            offered: (offered.w, offered.h),
        }
    }

    #[must_use]
    pub fn host_scale_factor(self) -> f32 {
        let axis = |needs: f32, offered: f32| -> f32 {
            if needs.is_nan() || needs <= 1e-6 {
                1.0
            } else if offered.is_nan() || offered <= 0.0 {
                0.0
            } else if !needs.is_finite() {
                if offered.is_infinite() { 1.0 } else { 0.0 }
            } else if !offered.is_finite() || offered >= needs {
                1.0
            } else {
                (offered / needs).clamp(0.0, 1.0)
            }
        };
        axis(self.needs.0, self.offered.0)
            .min(axis(self.needs.1, self.offered.1))
            .clamp(0.0, 1.0)
    }
}

impl fmt::Display for InsufficientSpace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "insufficient space: needs ({:.1}x{:.1}), offered ({:.1}x{:.1}), scale={:.3}",
            self.needs.0,
            self.needs.1,
            self.offered.0,
            self.offered.1,
            self.host_scale_factor()
        )
    }
}

/// Primary edge on which a pinned popover sits relative to its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PinEdge {
    Top,
    Bottom,
    Left,
    Right,
}

impl PinEdge {
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Cross-axis alignment of a pinned popover against its anchor trigger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PinAlign {
    #[default]
    Start,
    Center,
    End,
}

/// Anchor target for a pinned popover or context menu.
#[derive(Debug, Clone, PartialEq)]
pub enum PinAnchor {
    /// Anchor to the laid-out rect of the element with this ID.
    Id(String),
    /// Anchor directly to an explicit layout-space rectangle (e.g. a cursor point or selection bounds).
    Rect(Rect),
}

/// Anchoring specification for a popover/menu overlay (`Pin::to(id).below().align_end()`,
/// `Pin::at(pos)`, or `Pin::at_rect(rect)`).
#[derive(Debug, Clone, PartialEq)]
pub struct Pin {
    pub anchor: PinAnchor,
    pub edge: PinEdge,
    pub align: PinAlign,
    pub gap: f32,
    pub match_width: bool,
}

impl Pin {
    /// Pin relative to a named element ID (`gap = 2.0` by default).
    #[must_use]
    pub fn to(anchor: impl Into<String>) -> Self {
        Self {
            anchor: PinAnchor::Id(anchor.into()),
            edge: PinEdge::Bottom,
            align: PinAlign::Start,
            gap: 2.0,
            match_width: false,
        }
    }

    /// Pin directly to a layout-space point (e.g. cursor position for a context menu), with zero gap
    /// so the menu opens flush at the point and flips/clamps cleanly inside the viewport.
    #[must_use]
    pub fn at(pos: impl Into<(f32, f32)>) -> Self {
        let (x, y) = pos.into();
        let x = if x.is_finite() { x } else { 0.0 };
        let y = if y.is_finite() { y } else { 0.0 };
        Self {
            anchor: PinAnchor::Rect(Rect::new(x, y, 0.0, 0.0)),
            edge: PinEdge::Bottom,
            align: PinAlign::Start,
            gap: 0.0,
            match_width: false,
        }
    }

    /// Pin relative to an explicit layout-space rectangle (`gap = 2.0` by default).
    #[must_use]
    pub const fn at_rect(rect: Rect) -> Self {
        Self {
            anchor: PinAnchor::Rect(rect),
            edge: PinEdge::Bottom,
            align: PinAlign::Start,
            gap: 2.0,
            match_width: false,
        }
    }

    #[must_use]
    pub const fn edge(mut self, edge: PinEdge) -> Self {
        self.edge = edge;
        self
    }
    #[must_use]
    pub const fn below(self) -> Self {
        self.edge(PinEdge::Bottom)
    }
    #[must_use]
    pub const fn above(self) -> Self {
        self.edge(PinEdge::Top)
    }
    #[must_use]
    pub const fn left(self) -> Self {
        self.edge(PinEdge::Left)
    }
    #[must_use]
    pub const fn right(self) -> Self {
        self.edge(PinEdge::Right)
    }
    #[must_use]
    pub const fn align(mut self, align: PinAlign) -> Self {
        self.align = align;
        self
    }
    #[must_use]
    pub const fn align_start(self) -> Self {
        self.align(PinAlign::Start)
    }
    #[must_use]
    pub const fn align_center(self) -> Self {
        self.align(PinAlign::Center)
    }
    #[must_use]
    pub const fn align_end(self) -> Self {
        self.align(PinAlign::End)
    }
    #[must_use]
    pub const fn gap(mut self, px: f32) -> Self {
        self.gap = px;
        self
    }
    #[must_use]
    pub const fn match_width(mut self) -> Self {
        self.match_width = true;
        self
    }
}

/// Resolves a pinned popover rect against `anchor` inside `viewport`, flipping across
/// primary and alignment edges when it would overflow, then clamping to stay on screen.
#[must_use]
pub fn resolve_pin_rect(
    anchor: Rect,
    size: Size,
    viewport: Size,
    edge: PinEdge,
    align: PinAlign,
    gap: f32,
) -> Rect {
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let anchor = Rect::new(
        finite(anchor.x),
        finite(anchor.y),
        finite(anchor.w).max(0.0),
        finite(anchor.h).max(0.0),
    );
    let viewport = Size::new(finite(viewport.w).max(0.0), finite(viewport.h).max(0.0));
    let (w, h, gap) = (
        finite(size.w).max(0.0),
        finite(size.h).max(0.0),
        finite(gap).max(0.0),
    );
    let align_axis = |a0: f32, a_len: f32, p_len: f32, vp_len: f32| match align {
        PinAlign::Start => {
            if a0 + p_len > vp_len && a0 + a_len - p_len >= 0.0 {
                a0 + a_len - p_len
            } else {
                a0
            }
        }
        PinAlign::End => {
            if a0 + a_len - p_len < 0.0 && a0 + p_len <= vp_len {
                a0
            } else {
                a0 + a_len - p_len
            }
        }
        PinAlign::Center => a0 + (a_len - p_len) * 0.5,
    };
    let (ox, oy) = match edge {
        PinEdge::Bottom => {
            let below = anchor.y + anchor.h + gap;
            let y = if below + h > viewport.h && anchor.y - h - gap >= 0.0 {
                anchor.y - h - gap
            } else {
                below
            };
            (align_axis(anchor.x, anchor.w, w, viewport.w), y)
        }
        PinEdge::Top => {
            let above = anchor.y - h - gap;
            let y = if above < 0.0 && anchor.y + anchor.h + gap + h <= viewport.h {
                anchor.y + anchor.h + gap
            } else {
                above
            };
            (align_axis(anchor.x, anchor.w, w, viewport.w), y)
        }
        PinEdge::Right => {
            let right = anchor.x + anchor.w + gap;
            let x = if right + w > viewport.w && anchor.x - w - gap >= 0.0 {
                anchor.x - w - gap
            } else {
                right
            };
            (x, align_axis(anchor.y, anchor.h, h, viewport.h))
        }
        PinEdge::Left => {
            let left = anchor.x - w - gap;
            let x = if left < 0.0 && anchor.x + anchor.w + gap + w <= viewport.w {
                anchor.x + anchor.w + gap
            } else {
                left
            };
            (x, align_axis(anchor.y, anchor.h, h, viewport.h))
        }
    };
    Rect::new(
        ox.clamp(0.0, (viewport.w - w).max(0.0)),
        oy.clamp(0.0, (viewport.h - h).max(0.0)),
        w,
        h,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_scale_factor_handles_non_finite_edges() {
        let inf_inf = InsufficientSpace::new(
            Size::new(f32::INFINITY, f32::INFINITY),
            Size::new(f32::INFINITY, f32::INFINITY),
        );
        assert_eq!(inf_inf.host_scale_factor(), 1.0);

        let inf_width_vs_finite =
            InsufficientSpace::new(Size::new(f32::INFINITY, 200.0), Size::new(800.0, 600.0));
        assert_eq!(inf_width_vs_finite.host_scale_factor(), 0.0);

        let inf_height_vs_finite =
            InsufficientSpace::new(Size::new(200.0, f32::INFINITY), Size::new(800.0, 600.0));
        assert_eq!(inf_height_vs_finite.host_scale_factor(), 0.0);

        let finite_vs_inf = InsufficientSpace::new(
            Size::new(800.0, 600.0),
            Size::new(f32::INFINITY, f32::INFINITY),
        );
        assert_eq!(finite_vs_inf.host_scale_factor(), 1.0);

        let mixed_inf_and_scaled = InsufficientSpace::new(
            Size::new(f32::INFINITY, 400.0),
            Size::new(f32::INFINITY, 200.0),
        );
        assert_eq!(mixed_inf_and_scaled.host_scale_factor(), 0.5);

        let nan_offered =
            InsufficientSpace::new(Size::new(400.0, 300.0), Size::new(f32::NAN, 300.0));
        assert_eq!(nan_offered.host_scale_factor(), 0.0);

        let neg_inf_offered =
            InsufficientSpace::new(Size::new(400.0, 300.0), Size::new(f32::NEG_INFINITY, 300.0));
        assert_eq!(neg_inf_offered.host_scale_factor(), 0.0);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves `InsufficientSpace::host_scale_factor` is always finite and clamped to `[0.0, 1.0]`
    /// for EVERY possible `f32` bit pattern (zero `kani::assume` traps), strictly positive on
    /// non-degenerate positive dimensions, and `1.0` whenever offered space meets or exceeds needs.
    #[kani::proof]
    fn proof_insufficient_space_scale_is_bounded_and_finite() {
        let nw: f32 = kani::any();
        let nh: f32 = kani::any();
        let ow: f32 = kani::any();
        let oh: f32 = kani::any();
        let short = InsufficientSpace::new(Size::new(nw, nh), Size::new(ow, oh));
        let s = short.host_scale_factor();
        assert!(s.is_finite() && s >= 0.0 && s <= 1.0);

        if nw.is_finite()
            && nh.is_finite()
            && ow.is_finite()
            && oh.is_finite()
            && nw > 1.0
            && nw < 10_000.0
            && nh > 1.0
            && nh < 10_000.0
            && ow >= 1e-3
            && ow < 10_000.0
            && oh >= 1e-3
            && oh < 10_000.0
        {
            assert!(s > 0.0 && s <= 1.0);
            if ow >= nw && oh >= nh {
                assert_eq!(s, 1.0);
            }
        }
    }
}
