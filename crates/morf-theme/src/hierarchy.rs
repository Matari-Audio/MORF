//! Recursive depth-based fail-safe self-theming.

use crate::apca::enforce_apca;
use crate::oklch::{LinearRgba, Oklch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Polarity { Dark, Light }

/// 3-parameter theme seed: neutral hue, accent hue, and polarity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeSeed {
    pub neutral_hue: f32,
    pub neutral_chroma: f32,
    pub accent_hue: f32,
    pub accent_chroma: f32,
    pub polarity: Polarity,
}

impl ThemeSeed {
    const fn new(
        neutral_hue: f32,
        neutral_chroma: f32,
        accent_hue: f32,
        accent_chroma: f32,
        polarity: Polarity,
    ) -> Self {
        Self { neutral_hue, neutral_chroma, accent_hue, accent_chroma, polarity }
    }
}

/// Built-in curated studio presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Look { #[default] StudioDark, AnalogWarm, IceLab, HighContrast, PaperLight }

impl Look {
    pub const fn seed(self) -> ThemeSeed {
        match self {
            Self::StudioDark => ThemeSeed::new(250.0, 0.008, 230.0, 0.15, Polarity::Dark),
            Self::AnalogWarm => ThemeSeed::new(55.0, 0.014, 62.0, 0.16, Polarity::Dark),
            Self::IceLab => ThemeSeed::new(235.0, 0.018, 205.0, 0.15, Polarity::Dark),
            Self::HighContrast => ThemeSeed::new(250.0, 0.0, 92.0, 0.18, Polarity::Dark),
            Self::PaperLight => ThemeSeed::new(240.0, 0.006, 235.0, 0.16, Polarity::Light),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceRole { Canvas, Panel, Control, Field, Popover, Dock, Modal, Accent }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ControlVisualState {
    pub hovered: bool,
    pub pressed: bool,
    pub focused: bool,
    pub selected: bool,
    pub disabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowSpec {
    pub offset_y: f32,
    pub blur: f32,
    pub color: LinearRgba,
}

/// Standardized corner radius scale for surfaces, controls, and pills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corners {
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub pill: f32,
}

impl Corners {
    pub const DEFAULT: Self = Self { xs: 4.0, sm: 6.0, md: 10.0, lg: 14.0, pill: 9999.0 };
}

/// Complete, contrast-verified surface token bundle derived for one node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedSurface {
    pub fill: LinearRgba,
    pub ink: LinearRgba,
    pub ink_muted: LinearRgba,
    pub accent: LinearRgba,
    pub border: LinearRgba,
    pub top_specular: LinearRgba,
    pub focus_ring: LinearRgba,
    pub shadow: ShadowSpec,
    pub radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub seed: ThemeSeed,
    pub spacing_unit: f32,
    pub base_radius: f32,
    pub corners: Corners,
    pub body_px: f32,
}

impl Theme {
    #[inline]
    pub const fn from_look(look: Look) -> Self { Self::from_seed(look.seed()) }

    #[inline]
    pub const fn from_seed(seed: ThemeSeed) -> Self {
        Self {
            seed,
            spacing_unit: 8.0,
            base_radius: 10.0,
            corners: Corners::DEFAULT,
            body_px: 13.0,
        }
    }

    /// Concentric corner math: `r_child = max(0, r_parent - pad_px)`.
    #[inline]
    pub fn concentric_radius(parent_radius: f32, pad_px: f32) -> f32 {
        (parent_radius - pad_px).max(0.0)
    }

    /// Resolve every visual token for a node at hierarchical nesting depth `depth` (`0..=4`).
    pub fn resolve(
        &self,
        depth: u8,
        role: SurfaceRole,
        state: ControlVisualState,
        parent_radius: Option<f32>,
        pad_px: f32,
    ) -> ResolvedSurface {
        let d = depth.min(4) as f32;
        let is_dark = self.seed.polarity == Polarity::Dark;

        let base_l = if is_dark {
            let step = 0.045;
            match role {
                SurfaceRole::Canvas => 0.14,
                SurfaceRole::Panel | SurfaceRole::Dock => 0.14 + (d.max(1.0) * step),
                SurfaceRole::Control => 0.14 + ((d + 1.0).min(4.0) * step),
                SurfaceRole::Field => (0.14 + d * step - 0.035).max(0.09),
                SurfaceRole::Popover | SurfaceRole::Modal => 0.25,
                SurfaceRole::Accent => 0.44,
            }
        } else {
            match role {
                SurfaceRole::Canvas => 0.94,
                SurfaceRole::Panel | SurfaceRole::Dock => (0.94 + d.max(1.0) * 0.025).min(0.99),
                SurfaceRole::Control => 0.99,
                SurfaceRole::Field => 0.91,
                SurfaceRole::Popover | SurfaceRole::Modal => 0.995,
                SurfaceRole::Accent => 0.44,
            }
        };

        let mut surface = if role == SurfaceRole::Accent {
            Oklch::new(base_l, self.seed.accent_chroma, self.seed.accent_hue)
        } else {
            Oklch::new(base_l, self.seed.neutral_chroma, self.seed.neutral_hue)
        };

        if state.disabled {
            surface = surface.scale_c(0.25);
        } else if state.pressed {
            surface = surface.shift_l(if is_dark { -0.03 } else { -0.05 });
        } else if state.hovered {
            surface = surface.shift_l(if is_dark { 0.04 } else { -0.025 });
        } else if state.selected {
            surface = Oklch::new(
                (base_l + 0.05).clamp(0.1, 0.95),
                (self.seed.accent_chroma * 0.45).min(0.1),
                self.seed.accent_hue,
            );
        }

        let target_ink_lc = if state.disabled { 35.0 } else { 75.0 };
        let target_muted_lc = if state.disabled { 30.0 } else { 60.0 };
        let raw_ink = Oklch::new(if is_dark { 0.92 } else { 0.16 }, self.seed.neutral_chroma * 0.5, self.seed.neutral_hue);
        let raw_muted = Oklch::new(if is_dark { 0.70 } else { 0.40 }, self.seed.neutral_chroma, self.seed.neutral_hue);
        let ink = enforce_apca(raw_ink, surface, target_ink_lc);
        let ink_muted = enforce_apca(raw_muted, surface, target_muted_lc);
        let accent = enforce_apca(
            Oklch::new(if is_dark { 0.72 } else { 0.48 }, self.seed.accent_chroma, self.seed.accent_hue),
            surface,
            60.0,
        );

        let border = surface
            .shift_l(if is_dark { 0.11 } else { -0.14 })
            .with_alpha(if is_dark { 0.55 } else { 0.65 });
        let top_specular = if is_dark && !matches!(role, SurfaceRole::Canvas | SurfaceRole::Field) {
            surface.shift_l(0.16).with_alpha(0.35).to_linear_srgb()
        } else {
            LinearRgba::TRANSPARENT
        };
        let focus_ring = if state.focused {
            accent.with_alpha(0.95).to_linear_srgb()
        } else {
            LinearRgba::TRANSPARENT
        };
        let shadow = match role {
            SurfaceRole::Popover | SurfaceRole::Modal | SurfaceRole::Dock => ShadowSpec {
                offset_y: 8.0,
                blur: 24.0,
                color: LinearRgba::new(0.0, 0.0, 0.0, if is_dark { 0.52 } else { 0.18 }),
            },
            SurfaceRole::Panel | SurfaceRole::Control if !is_dark => ShadowSpec {
                offset_y: 2.0,
                blur: 6.0,
                color: LinearRgba::new(0.0, 0.0, 0.0, 0.08),
            },
            _ => ShadowSpec { offset_y: 0.0, blur: 0.0, color: LinearRgba::TRANSPARENT },
        };

        let radius = match parent_radius {
            Some(pr) => Self::concentric_radius(pr, pad_px),
            None => match role {
                SurfaceRole::Canvas => 0.0,
                SurfaceRole::Modal | SurfaceRole::Popover => self.base_radius * 1.4,
                SurfaceRole::Control | SurfaceRole::Field => self.base_radius * 0.7,
                _ => self.base_radius,
            },
        };

        ResolvedSurface {
            fill: surface.to_linear_srgb(),
            ink: ink.to_linear_srgb(),
            ink_muted: ink_muted.to_linear_srgb(),
            accent: accent.to_linear_srgb(),
            border: border.to_linear_srgb(),
            top_specular,
            focus_ring,
            shadow,
            radius,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apca::apca_lc;

    #[test]
    fn every_look_and_depth_guarantees_apca_readability_and_concentric_radii() {
        let looks = [Look::StudioDark, Look::AnalogWarm, Look::IceLab, Look::HighContrast, Look::PaperLight];
        let roles = [
            SurfaceRole::Canvas, SurfaceRole::Panel, SurfaceRole::Control,
            SurfaceRole::Field, SurfaceRole::Popover, SurfaceRole::Accent,
        ];
        for look in looks {
            let theme = Theme::from_look(look);
            for d in 0..=4 {
                for role in roles {
                    let s = theme.resolve(d, role, ControlVisualState::default(), None, 0.0);
                    let lc = apca_lc(s.ink, s.fill).abs();
                    assert!(lc >= 74.0, "Look {look:?} depth {d} role {role:?} had Lc={lc}");
                }
            }
        }
        assert_eq!(Theme::concentric_radius(14.0, 6.0), 8.0);
        assert_eq!(Theme::concentric_radius(4.0, 8.0), 0.0);
    }

    #[test]
    fn theme_corners_scale_is_populated_and_monotonic() {
        let corners = Theme::from_look(Look::StudioDark).corners;
        assert!(corners.md > 0.0);
        assert!(corners.xs > 0.0 && corners.xs < corners.sm);
        assert!(corners.sm < corners.md && corners.md < corners.lg && corners.lg < corners.pill);
    }
}
