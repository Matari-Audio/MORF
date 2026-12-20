//! Recursive depth-based fail-safe self-theming.

use crate::apca::enforce_apca_on;
use crate::oklch::{LinearRgba, Oklch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Polarity { Dark, Light }

/// Theme seed: neutral hue/chroma, accent hue/chroma, and polarity.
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
pub enum SurfaceRole { Canvas, Panel, Control, Field, Accent }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ControlVisualState {
    pub hovered: bool,
    pub pressed: bool,
    pub focused: bool,
    pub selected: bool,
    pub disabled: bool,
}

#[inline]
const fn base_lightness(is_dark: bool, role: SurfaceRole, depth: u8) -> f32 {
    let d = if depth > 4 { 4.0 } else { depth as f32 };
    let d_panel = if d < 1.0 { 1.0 } else { d };
    if is_dark {
        let step = 0.045;
        match role {
            SurfaceRole::Canvas => 0.14,
            SurfaceRole::Panel => 0.14 + d_panel * step,
            SurfaceRole::Control => {
                let dc = if d + 1.0 > 4.0 { 4.0 } else { d + 1.0 };
                0.14 + dc * step
            }
            SurfaceRole::Field => {
                let l = 0.14 + d * step - 0.035;
                if l < 0.09 { 0.09 } else { l }
            }
            SurfaceRole::Accent => 0.44,
        }
    } else {
        match role {
            SurfaceRole::Canvas => 0.94,
            SurfaceRole::Panel => {
                let l = 0.94 + d_panel * 0.025;
                if l > 0.99 { 0.99 } else { l }
            }
            SurfaceRole::Control => 0.99,
            SurfaceRole::Field => 0.91,
            SurfaceRole::Accent => 0.44,
        }
    }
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

/// Contrast-verified surface token bundle derived for one node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedSurface {
    pub fill: LinearRgba,
    pub ink: LinearRgba,
    pub ink_muted: LinearRgba,
    pub accent: LinearRgba,
    pub border: LinearRgba,
}

/// Contrast-verified core colour palette derived directly from a [`ThemeSeed`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub canvas: LinearRgba,
    pub panel: LinearRgba,
    pub raised: LinearRgba,
    pub field: LinearRgba,
    pub control: LinearRgba,
    pub ink: LinearRgba,
    pub ink_muted: LinearRgba,
    pub accent: LinearRgba,
    pub border: LinearRgba,
}

impl Palette {
    /// Derive a contrast-verified palette directly from a [`ThemeSeed`] (3 APCA solves vs `panel`).
    #[inline]
    pub fn from_seed(seed: ThemeSeed) -> Self {
        let is_dark = seed.polarity == Polarity::Dark;
        let neutral = |role, depth| {
            Oklch::new(base_lightness(is_dark, role, depth), seed.neutral_chroma, seed.neutral_hue)
        };
        let panel_ok = neutral(SurfaceRole::Panel, 1);
        let control_ok = neutral(SurfaceRole::Control, 2);
        let panel_lin = panel_ok.to_linear_srgb();

        let (ink, ink_muted, accent) =
            solve_foregrounds(seed, is_dark, panel_lin, 75.0, 60.0);
        let border = neutral_border(control_ok, is_dark);

        Self {
            canvas: neutral(SurfaceRole::Canvas, 0).to_linear_srgb(),
            panel: panel_lin,
            raised: neutral(SurfaceRole::Panel, 2).to_linear_srgb(),
            field: neutral(SurfaceRole::Field, 1).to_linear_srgb(),
            control: control_ok.to_linear_srgb(),
            ink,
            ink_muted,
            accent,
            border,
        }
    }
}

#[inline]
fn solve_foregrounds(
    seed: ThemeSeed,
    is_dark: bool,
    bg_lin: LinearRgba,
    ink_lc: f32,
    muted_lc: f32,
) -> (LinearRgba, LinearRgba, LinearRgba) {
    let raw_ink = Oklch::new(if is_dark { 0.92 } else { 0.16 }, seed.neutral_chroma * 0.5, seed.neutral_hue);
    let raw_muted = Oklch::new(if is_dark { 0.70 } else { 0.40 }, seed.neutral_chroma, seed.neutral_hue);
    let raw_accent = Oklch::new(if is_dark { 0.72 } else { 0.48 }, seed.accent_chroma, seed.accent_hue);
    (
        enforce_apca_on(raw_ink, bg_lin, ink_lc).to_linear_srgb(),
        enforce_apca_on(raw_muted, bg_lin, muted_lc).to_linear_srgb(),
        enforce_apca_on(raw_accent, bg_lin, 60.0).to_linear_srgb(),
    )
}

#[inline]
fn neutral_border(surface: Oklch, is_dark: bool) -> LinearRgba {
    surface
        .shift_l(if is_dark { 0.11 } else { -0.14 })
        .with_alpha(if is_dark { 0.55 } else { 0.65 })
        .to_linear_srgb()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub seed: ThemeSeed,
    pub spacing_unit: f32,
    pub corners: Corners,
    pub body_px: f32,
}

impl Theme {
    #[inline]
    pub const fn from_look(look: Look) -> Self { Self::from_seed(look.seed()) }

    #[inline]
    pub const fn from_seed(seed: ThemeSeed) -> Self {
        Self { seed, spacing_unit: 8.0, corners: Corners::DEFAULT, body_px: 13.0 }
    }

    /// Resolve surface and contrast-verified ink tokens at nesting depth `depth` (`0..=4`).
    pub fn resolve(
        &self,
        depth: u8,
        role: SurfaceRole,
        state: ControlVisualState,
        _parent_radius: Option<f32>,
        _pad_px: f32,
    ) -> ResolvedSurface {
        let is_dark = self.seed.polarity == Polarity::Dark;
        let base_l = base_lightness(is_dark, role, depth);

        // Choose selected base FIRST so hover/press modulate on top instead of erasing selection.
        let mut surface = if role == SurfaceRole::Accent {
            let l = if state.selected {
                (base_l + if is_dark { 0.05 } else { -0.05 }).clamp(0.1, 0.95)
            } else {
                base_l
            };
            Oklch::new(l, self.seed.accent_chroma, self.seed.accent_hue)
        } else if state.selected {
            Oklch::new(
                (base_l + if is_dark { 0.05 } else { -0.05 }).clamp(0.1, 0.95),
                (self.seed.accent_chroma * 0.45).min(0.1),
                self.seed.accent_hue,
            )
        } else {
            Oklch::new(base_l, self.seed.neutral_chroma, self.seed.neutral_hue)
        };

        if state.disabled {
            surface = surface.scale_c(0.25);
        } else if state.pressed {
            surface = surface.shift_l(if is_dark { -0.03 } else { -0.05 });
        } else if state.hovered {
            surface = surface.shift_l(if is_dark { 0.04 } else { -0.025 });
        }

        let fill = surface.to_linear_srgb();
        let (ink, ink_muted, accent) = solve_foregrounds(
            self.seed,
            is_dark,
            fill,
            if state.disabled { 35.0 } else { 75.0 },
            if state.disabled { 30.0 } else { 60.0 },
        );
        let border = if !state.disabled && state.focused {
            LinearRgba::new(accent.r, accent.g, accent.b, 0.95)
        } else {
            neutral_border(surface, is_dark)
        };

        ResolvedSurface { fill, ink, ink_muted, accent, border }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apca::apca_lc;

    const ALL_LOOKS: [Look; 5] = [
        Look::StudioDark,
        Look::AnalogWarm,
        Look::IceLab,
        Look::HighContrast,
        Look::PaperLight,
    ];
    const ALL_ROLES: [SurfaceRole; 5] = [
        SurfaceRole::Canvas,
        SurfaceRole::Panel,
        SurfaceRole::Control,
        SurfaceRole::Field,
        SurfaceRole::Accent,
    ];

    fn state_from_bits(bits: u8) -> ControlVisualState {
        ControlVisualState {
            hovered: bits & 1 != 0,
            pressed: bits & 2 != 0,
            focused: bits & 4 != 0,
            selected: bits & 8 != 0,
            disabled: bits & 16 != 0,
        }
    }

    #[test]
    fn every_look_and_depth_guarantees_apca_readability_and_palette() {
        for look in ALL_LOOKS {
            let theme = Theme::from_look(look);
            for d in 0..=4 {
                for role in ALL_ROLES {
                    let s = theme.resolve(d, role, ControlVisualState::default(), None, 0.0);
                    let lc = apca_lc(s.ink, s.fill).abs();
                    assert!(lc >= 74.0, "Look {look:?} depth {d} role {role:?} had Lc={lc}");
                }
            }
            let p = Palette::from_seed(look.seed());
            let ink_lc = apca_lc(p.ink, p.panel);
            let accent_lc = apca_lc(p.accent, p.panel);
            assert!(ink_lc.abs() >= 74.0, "Look {look:?} palette ink Lc={ink_lc}");
            assert!(accent_lc.abs() >= 60.0, "Look {look:?} palette accent Lc={accent_lc}");
        }
    }

    #[test]
    fn exhaustive_state_matrix_across_all_looks_and_roles() {
        for look in ALL_LOOKS {
            let theme = Theme::from_look(look);
            for role in ALL_ROLES {
                let res = |st| theme.resolve(1, role, st, None, 0.0);
                for bits in 0u8..32 {
                    let st = state_from_bits(bits);
                    let got = res(st);

                    if st.disabled {
                        let base_dis = res(ControlVisualState {
                            selected: st.selected,
                            disabled: true,
                            ..Default::default()
                        });
                        assert_eq!(got, base_dis, "{look:?}/{role:?}/{st:?} leaked interaction while disabled");
                    } else {
                        if st.pressed && st.hovered {
                            let just_pressed = res(ControlVisualState { hovered: false, ..st });
                            assert_eq!(got, just_pressed, "{look:?}/{role:?}/{st:?} hover overrode pressed");
                        }
                        if st.focused {
                            assert_eq!(
                                got.border,
                                LinearRgba::new(got.accent.r, got.accent.g, got.accent.b, 0.95),
                                "{look:?}/{role:?}/{st:?} missing focused accent border"
                            );
                        } else {
                            assert_ne!(
                                got.border,
                                LinearRgba::new(got.accent.r, got.accent.g, got.accent.b, 0.95),
                                "{look:?}/{role:?}/{st:?} leaked focused accent border"
                            );
                        }
                        if st.selected {
                            let unsel = res(ControlVisualState { selected: false, ..st });
                            assert_ne!(got.fill, unsel.fill, "{look:?}/{role:?}/{st:?} erased selected fill");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn theme_corners_scale_is_populated_and_monotonic() {
        let corners = Theme::from_look(Look::StudioDark).corners;
        assert!(corners.md > 0.0);
        assert!(corners.xs > 0.0 && corners.xs < corners.sm);
        assert!(corners.sm < corners.md && corners.md < corners.lg && corners.lg < corners.pill);
    }
}
