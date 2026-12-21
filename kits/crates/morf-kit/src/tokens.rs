//! The design-system contract: every colour, size, radius, stroke and motion a kit component
//! uses, by role. Components ask for a role; a plugin's `<p>-design` crate fills the values.

use std::fmt;

use morf::Font;
use morf::motion::Ease;
use morf::theme::{Color, ControlVisualState, Look, SurfaceRole, Theme};

pub use crate::plane_core::Tone;

/// Minimum perceptual OKLCH lightness step between adjacent elevation rungs
/// (`Well -> Canvas -> Surface -> Raised -> Overlay`).
pub const MIN_ELEVATION_STEP: f32 = 0.008;

/// An elevation ladder check failure returned by [`Palette::validate_elevation`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElevationViolation {
    pub lower: Tone,
    pub upper: Tone,
    pub lower_l: f32,
    pub upper_l: f32,
    pub min_step: f32,
}

impl fmt::Display for ElevationViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "elevation step {:?} ({:.4}) -> {:?} ({:.4}) below minimum {:.4}",
            self.lower, self.lower_l, self.upper, self.upper_l, self.min_step
        )
    }
}

impl std::error::Error for ElevationViolation {}

/// Tonal separation vs. structural border policy (Adobe Spectrum-inspired).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BorderPolicy {
    /// Tonal-elevation separation only; no unnecessary hairline borders.
    #[default]
    Layer,
    /// Quiet 1px structural hairline on controls, containers, and floating overlays.
    Hairline,
    /// Floating overlay edge only (`RadiusRole::Floating`); nested surfaces stay borderless.
    Minimal,
}

impl BorderPolicy {
    /// Whether this policy draws a structural border for `role`.
    #[must_use]
    pub const fn applies_to(self, role: RadiusRole) -> bool {
        match self {
            Self::Layer => false,
            Self::Hairline => true,
            Self::Minimal => matches!(role, RadiusRole::Floating),
        }
    }
    /// The border colour role for `role`, or `None` when tonal separation suffices.
    #[must_use]
    pub const fn border_tone(self, role: RadiusRole) -> Option<Tone> {
        if self.applies_to(role) {
            Some(Tone::Hairline)
        } else {
            None
        }
    }
}

/// Semantic corner-radius role mapped through [`Radii`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RadiusRole {
    Control,
    Container,
    Floating,
}

/// Spectrum-style surface/control recipe combining tonal elevation, [`RadiusRole`], and
/// [`BorderPolicy`]. Defaults to tonal separation without redundant `.stroke()` borders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ControlStyle {
    pub fill: Tone,
    pub hover_fill: Tone,
    pub active_fill: Tone,
    pub ink: Tone,
    pub radius: RadiusRole,
    pub border: BorderPolicy,
}

impl ControlStyle {
    /// Container surface defaulting to tonal-layer separation (`BorderPolicy::Layer`).
    #[must_use]
    pub const fn surface(fill: Tone) -> Self {
        Self {
            fill,
            hover_fill: Tone::Raised,
            active_fill: Tone::Accent,
            ink: Tone::Ink,
            radius: RadiusRole::Container,
            border: BorderPolicy::Layer,
        }
    }
    /// Interactive control defaulting to tonal-layer separation (`BorderPolicy::Layer`).
    #[must_use]
    pub const fn control() -> Self {
        Self {
            fill: Tone::Field,
            hover_fill: Tone::Raised,
            active_fill: Tone::Accent,
            ink: Tone::Ink,
            radius: RadiusRole::Control,
            border: BorderPolicy::Layer,
        }
    }
    /// Floating menu/popover/modal on [`Tone::Overlay`] with [`BorderPolicy::Minimal`].
    #[must_use]
    pub const fn floating() -> Self {
        Self {
            fill: Tone::Overlay,
            hover_fill: Tone::Raised,
            active_fill: Tone::Accent,
            ink: Tone::Ink,
            radius: RadiusRole::Floating,
            border: BorderPolicy::Minimal,
        }
    }
    #[must_use]
    pub const fn with_border(mut self, border: BorderPolicy) -> Self {
        self.border = border;
        self
    }
    #[must_use]
    pub const fn with_radius(mut self, radius: RadiusRole) -> Self {
        self.radius = radius;
        self
    }
    /// Resolves this recipe against `t` into a concrete [`SurfaceStyle`].
    #[must_use]
    pub const fn to_surface_style(self, t: &Tokens) -> SurfaceStyle {
        let border = self.border.border_tone(self.radius);
        SurfaceStyle {
            fill: self.fill,
            hover_fill: self.hover_fill,
            active_fill: self.active_fill,
            ink: self.ink,
            active_ink: Tone::OnAccent,
            border,
            border_width: if border.is_some() {
                t.stroke.hairline
            } else {
                0.0
            },
            radius: t.radius.role(self.radius),
            gradient: 0.0,
        }
    }
}

/// One colour per [`Tone`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub canvas: Color,
    pub surface: Color,
    pub raised: Color,
    pub field: Color,
    pub well: Color,
    pub ink: Color,
    pub dim: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub hairline: Color,
}

impl Palette {
    /// Floating overlay surface colour derived one perceptual elevation step above [`Self::raised`].
    #[must_use]
    pub const fn overlay(&self) -> Color {
        const fn clamp_f32(x: f32, lo: f32, hi: f32) -> f32 {
            if x < lo {
                lo
            } else if x > hi {
                hi
            } else {
                x
            }
        }
        let raised = self.raised.0;
        let base_l = if raised.l.is_finite() { raised.l } else { 0.0 };
        let surf_l = if self.surface.0.l.is_finite() {
            self.surface.0.l
        } else {
            base_l
        };
        let raw = base_l - surf_l;
        let step = if raw > 0.005 {
            clamp_f32(raw, 0.025, 0.06)
        } else if raw < -0.005 {
            -clamp_f32(-raw, 0.025, 0.06)
        } else {
            0.04
        };
        Color::oklcha(
            clamp_f32(base_l + step, 0.0, 1.0),
            raised.c,
            raised.h,
            raised.a,
        )
    }

    #[must_use]
    pub const fn get(&self, tone: Tone) -> Color {
        match tone {
            Tone::Canvas => self.canvas,
            Tone::Surface => self.surface,
            Tone::Raised => self.raised,
            Tone::Overlay => self.overlay(),
            Tone::Field => self.field,
            Tone::Well => self.well,
            Tone::Ink => self.ink,
            Tone::Dim => self.dim,
            Tone::Accent => self.accent,
            Tone::OnAccent => self.on_accent,
            Tone::Success => self.success,
            Tone::Warning => self.warning,
            Tone::Danger => self.danger,
            Tone::Hairline => self.hairline,
        }
    }

    /// Checks perceptual OKLCH lightness monotonicity and minimum separation across the 5-rung
    /// elevation ladder `Well -> Canvas -> Surface -> Raised -> Overlay`.
    ///
    /// # Errors
    /// Returns the first adjacent pair whose display OKLCH lightness fails to increase by at least
    /// [`MIN_ELEVATION_STEP`].
    pub fn validate_elevation(&self) -> Result<(), ElevationViolation> {
        self.validate_elevation_with_min(MIN_ELEVATION_STEP)
    }

    /// Like [`Self::validate_elevation`] with a caller-specified minimum OKLCH lightness step.
    ///
    /// # Errors
    /// Returns the first adjacent pair failing monotonicity or `min_step` separation.
    pub fn validate_elevation_with_min(&self, min_step: f32) -> Result<(), ElevationViolation> {
        const LADDER: [Tone; 5] = [
            Tone::Well,
            Tone::Canvas,
            Tone::Surface,
            Tone::Raised,
            Tone::Overlay,
        ];
        let min_step = if min_step.is_finite() {
            min_step.max(0.0)
        } else {
            MIN_ELEVATION_STEP
        };
        let display_l = |tone: Tone| {
            let rgba = self.get(tone).to_linear_rgba();
            Color::from_linear_rgba(rgba).0.l
        };
        for pair in LADDER.windows(2) {
            let (lower, upper) = (pair[0], pair[1]);
            let (lower_l, upper_l) = (display_l(lower), display_l(upper));
            if !lower_l.is_finite() || !upper_l.is_finite() || (upper_l - lower_l) < min_step {
                return Err(ElevationViolation {
                    lower,
                    upper,
                    lower_l,
                    upper_l,
                    min_step,
                });
            }
        }
        Ok(())
    }

    /// The `k`-th categorical colour: four hues 90° apart (from the accent's) on each of four
    /// lightness levels stepped from the ink toward the canvas, the levels' hues interleaved.
    /// Same-level colours differ by hue, neighbouring levels by lightness; once gamut-mapped every
    /// pair stays ≥ [`SERIES_GAP`] ΔEok apart in every look.
    #[must_use]
    pub fn series(&self, k: u8) -> Color {
        let k = k % SERIES;
        let level = f32::from(k % 4);
        let toward = if self.canvas.0.l > self.ink.0.l {
            1.0
        } else {
            -1.0
        };
        let l = self.ink.0.l + toward * (0.15 + 0.14 * level);
        let h = self.accent.0.h + f32::from(k / 4) * 90.0 + level * 22.5;
        Color::oklch(l.clamp(0.0, 1.0), 0.18, h.rem_euclid(360.0))
    }

    /// The colour of an [`Ink`].
    #[must_use]
    pub fn ink(&self, ink: Ink) -> Color {
        match ink {
            Ink::Tone(tone) => self.get(tone),
            Ink::Series(k) => self.series(k),
            Ink::Between(a, b, t) => self.get(a).mix(self.get(b), t),
        }
    }

    /// Checks that every pair of `inks` sits at least `min` ΔEok apart (a playhead, the sounding
    /// notes and the selection against the ink and each other); the closest failing pair otherwise.
    ///
    /// # Errors
    /// The closest pair under `min`, with its distance.
    pub fn apart(&self, inks: &[Ink], min: f32) -> Result<(), (Ink, Ink, f32)> {
        let mut worst: Option<(Ink, Ink, f32)> = None;
        for (i, &a) in inks.iter().enumerate() {
            for &b in &inks[i + 1..] {
                let d = delta_e(self.ink(a), self.ink(b));
                if d < min && worst.is_none_or(|w| d < w.2) {
                    worst = Some((a, b, d));
                }
            }
        }
        worst.map_or(Ok(()), Err)
    }

    /// The palette `morf_theme` resolves for `look`: the same surfaces the core runtime used.
    #[must_use]
    pub fn from_look(look: Look) -> Self {
        let theme = Theme::from_look(look);
        let s = |role, depth| theme.resolve(depth, role, ControlVisualState::default(), None, 0.0);
        let c = Color::from_linear_rgba;
        let (panel, accent, control) = (
            s(SurfaceRole::Panel, 1),
            s(SurfaceRole::Accent, 1),
            s(SurfaceRole::Control, 2),
        );
        Self {
            canvas: c(s(SurfaceRole::Canvas, 0).fill),
            surface: c(panel.fill),
            raised: c(s(SurfaceRole::Panel, 2).fill),
            field: c(s(SurfaceRole::Field, 1).fill),
            well: c(s(SurfaceRole::Panel, 0).fill).mix(Color::oklch(0.0, 0.0, 0.0), 0.35),
            ink: c(panel.ink),
            dim: c(panel.ink_muted),
            accent: c(accent.accent),
            on_accent: c(s(SurfaceRole::Canvas, 0).fill),
            success: Color::oklch(0.72, 0.16, 145.0),
            warning: Color::oklch(0.78, 0.16, 80.0),
            danger: Color::oklch(0.65, 0.20, 25.0),
            hairline: c(control.border),
        }
    }
}

/// How many [`Ink::Series`] colours there are before they repeat (one per MIDI channel).
pub const SERIES: u8 = 16;
/// The least ΔEok between two [`Ink::Series`] colours. Sixteen colours readable on the canvas do
/// not all fit 0.12 apart inside sRGB; roles that must stay apart check with [`Palette::apart`].
pub const SERIES_GAP: f32 = 0.09;

/// A colour for data rather than chrome: a role, one of [`SERIES`] categorical colours, or a point
/// between two roles (a velocity ramp). Every ink comes from the palette; none is a raw colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ink {
    Tone(Tone),
    /// The `k`-th categorical colour (wraps at [`SERIES`]).
    Series(u8),
    /// `t` of the way from one role to another, mixed in OKLab.
    Between(Tone, Tone, f32),
}

impl From<Tone> for Ink {
    fn from(tone: Tone) -> Self {
        Self::Tone(tone)
    }
}

/// The perceptual distance ΔEok between two colours as the display shows them (gamut-mapped, alpha
/// ignored): Euclidean distance in OKLab.
#[must_use]
pub fn delta_e(a: Color, b: Color) -> f32 {
    let lab = |c: Color| {
        let rgba = c.to_linear_rgba();
        let d = Color::from_linear_rgba(rgba).0;
        let (s, k) = d.h.to_radians().sin_cos();
        [d.l, d.c * k, d.c * s]
    };
    let (p, q) = (lab(a), lab(b));
    p.iter()
        .zip(q)
        .map(|(x, y)| (x - y) * (x - y))
        .sum::<f32>()
        .sqrt()
}

/// A type role. [`TypeScale`] gives its pixel size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    Micro,
    Caption,
    Label,
    Body,
    Title,
}

/// Pixel size per [`Type`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypeScale {
    pub micro: f32,
    pub caption: f32,
    pub label: f32,
    pub body: f32,
    pub title: f32,
}

impl TypeScale {
    #[must_use]
    pub const fn get(&self, ty: Type) -> f32 {
        match ty {
            Type::Micro => self.micro,
            Type::Caption => self.caption,
            Type::Label => self.label,
            Type::Body => self.body,
            Type::Title => self.title,
        }
    }
    /// A modular scale around `body`.
    #[must_use]
    pub fn around(body: f32) -> Self {
        let r = |k: f32| (body * k * 2.0).round() / 2.0;
        Self {
            micro: r(0.62),
            caption: r(0.77),
            label: r(0.85),
            body,
            title: r(1.38),
        }
    }
}

/// A face role. [`Faces`] gives its font; `None` uses the `Ui` default font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    Body,
    Mono,
    Head,
    Brand,
    Icons,
    /// A SMuFL music font (noteheads, clefs, accidentals), drawn by glyph origin in [`crate::art`].
    Music,
}

/// One optional font per [`Face`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Faces {
    pub body: Option<Font>,
    pub mono: Option<Font>,
    pub head: Option<Font>,
    pub brand: Option<Font>,
    pub icons: Option<Font>,
    pub music: Option<Font>,
}

impl Faces {
    #[must_use]
    pub const fn get(&self, face: Face) -> Option<&Font> {
        match face {
            Face::Body => self.body.as_ref(),
            Face::Mono => self.mono.as_ref(),
            Face::Head => self.head.as_ref(),
            Face::Brand => self.brand.as_ref(),
            Face::Icons => self.icons.as_ref(),
            Face::Music => self.music.as_ref(),
        }
    }
}

/// The spacing scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Space {
    pub hair: f32,
    pub xxs: f32,
    pub xs: f32,
    pub s: f32,
    pub m: f32,
    pub l: f32,
    pub xl: f32,
}

impl Space {
    /// A scale on a grid `unit`.
    #[must_use]
    pub fn on(unit: f32) -> Self {
        Self {
            hair: (unit / 8.0).max(1.0),
            xxs: unit / 4.0,
            xs: unit / 2.0,
            s: unit * 0.75,
            m: unit,
            l: unit * 1.5,
            xl: unit * 2.0,
        }
    }
}

/// Corner radii by role.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Radii {
    pub control: f32,
    pub panel: f32,
    pub pill: f32,
}

impl Radii {
    /// Resolves a semantic [`RadiusRole`] to pixels.
    #[must_use]
    pub const fn role(&self, role: RadiusRole) -> f32 {
        match role {
            RadiusRole::Control => self.control,
            RadiusRole::Container => self.panel,
            RadiusRole::Floating => {
                if self.panel >= self.control {
                    self.panel
                } else {
                    self.control
                }
            }
        }
    }
}

/// Stroke widths by role.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Strokes {
    pub hairline: f32,
    pub regular: f32,
    pub bold: f32,
}

/// Hover and press easing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    pub hover_s: f32,
    pub ease: Ease,
}

/// Component sizes, derived from the type scale and spacing unless a design crate overrides them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sizes {
    /// One line of label text.
    pub line: f32,
    /// A control row: a line plus `xs` above and below.
    pub control: f32,
    /// A knob face.
    pub knob: f32,
    /// One meter rail's width.
    pub rail: f32,
    /// A fader grip's thickness.
    pub thumb: f32,
    /// A status lamp.
    pub dot: f32,
    /// An icon glyph.
    pub icon: f32,
}

impl Sizes {
    #[must_use]
    pub fn derive(text: &TypeScale, space: &Space) -> Self {
        let line = (text.label * 1.25).round();
        let control = line + 2.0 * space.xs;
        Self {
            line,
            control,
            knob: 2.0 * control + line,
            rail: line,
            thumb: space.xs,
            dot: space.s,
            icon: text.body,
        }
    }
}

/// The three built-in studio design-system families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Family {
    /// Soft rounded modern chrome, recessed knob well with matte cap and pointer, pill-thumb rail slider.
    #[default]
    Studio,
    /// Purely flat 0px-radius studio chrome, zero gradients/shadows, square-cut knob and solid bar slider.
    Graphite,
    /// Sharp 0px-radius architectural chrome with linear/conical gradient accents and hollow-donut knob.
    Obsidian,
}

/// Declarative surface and state styling for a class of controls (like a CSS class).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceStyle {
    pub fill: Tone,
    pub hover_fill: Tone,
    pub active_fill: Tone,
    pub ink: Tone,
    pub active_ink: Tone,
    pub border: Option<Tone>,
    pub border_width: f32,
    pub radius: f32,
    /// Gradient intensity along the active fill (`0.0` = flat, `> 0.0` = gradient accent).
    pub gradient: f32,
}

/// Declarative component chrome carried by [`Tokens`]: switching families or overriding fields
/// restyles every shared component (`button`, `toggle`, `segmented`, `select`, `menu`, `entry`,
/// `field`, `param_field`, `drawer`, `panel`, `knob`, `slider`, `fader`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chrome {
    pub family: Family,
    pub button: SurfaceStyle,
    pub field: SurfaceStyle,
    pub panel: SurfaceStyle,
    pub popup: SurfaceStyle,
    pub toggle: SurfaceStyle,
    pub focus_ring: Tone,
    pub focus_width: f32,
    pub gradient_accent: bool,
    pub gradient_tail: f32,
    pub mod_tone: Tone,
}

impl Chrome {
    /// Derives cohesive component chrome for `family` using `radius` and `stroke`.
    #[must_use]
    pub const fn for_family(family: Family, radius: Radii, stroke: Strokes) -> Self {
        const fn s(
            fill: Tone,
            hover_fill: Tone,
            ink: Tone,
            border: Option<Tone>,
            border_width: f32,
            radius: f32,
            gradient: f32,
        ) -> SurfaceStyle {
            SurfaceStyle {
                fill,
                hover_fill,
                active_fill: Tone::Accent,
                ink,
                active_ink: Tone::OnAccent,
                border,
                border_width,
                radius,
                gradient,
            }
        }
        let (bw, b) = (stroke.hairline, Some(Tone::Hairline));
        match family {
            Family::Studio => Self {
                family,
                button: s(
                    Tone::Field,
                    Tone::Raised,
                    Tone::Ink,
                    None,
                    0.0,
                    radius.pill,
                    0.0,
                ),
                field: s(
                    Tone::Field,
                    Tone::Raised,
                    Tone::Ink,
                    None,
                    0.0,
                    radius.control,
                    0.0,
                ),
                panel: s(
                    Tone::Surface,
                    Tone::Field,
                    Tone::Ink,
                    None,
                    0.0,
                    radius.panel,
                    0.0,
                ),
                popup: s(
                    Tone::Overlay,
                    Tone::Raised,
                    Tone::Ink,
                    b,
                    bw,
                    radius.panel,
                    0.0,
                ),
                toggle: s(
                    Tone::Field,
                    Tone::Raised,
                    Tone::Ink,
                    None,
                    0.0,
                    radius.pill,
                    0.0,
                ),
                focus_ring: Tone::Accent,
                focus_width: stroke.regular,
                gradient_accent: false,
                gradient_tail: 0.0,
                mod_tone: Tone::Warning,
            },
            Family::Graphite => Self {
                family,
                button: s(Tone::Raised, Tone::Field, Tone::Ink, b, bw, 0.0, 0.0),
                field: s(Tone::Field, Tone::Surface, Tone::Ink, b, bw, 0.0, 0.0),
                panel: s(Tone::Surface, Tone::Raised, Tone::Ink, b, bw, 0.0, 0.0),
                popup: s(Tone::Overlay, Tone::Raised, Tone::Ink, b, bw, 0.0, 0.0),
                toggle: s(Tone::Field, Tone::Raised, Tone::Dim, b, bw, 0.0, 0.0),
                focus_ring: Tone::Accent,
                focus_width: stroke.regular,
                gradient_accent: false,
                gradient_tail: 0.0,
                mod_tone: Tone::Success,
            },
            Family::Obsidian => Self {
                family,
                button: s(Tone::Accent, Tone::Surface, Tone::Ink, b, bw, 0.0, 1.0),
                field: s(Tone::Field, Tone::Surface, Tone::Ink, b, bw, 0.0, 0.0),
                panel: s(Tone::Surface, Tone::Raised, Tone::Ink, b, bw, 0.0, 0.0),
                popup: s(Tone::Overlay, Tone::Raised, Tone::Ink, b, bw, 0.0, 1.0),
                toggle: s(Tone::Field, Tone::Surface, Tone::Dim, b, bw, 0.0, 1.0),
                focus_ring: Tone::Accent,
                focus_width: stroke.regular,
                gradient_accent: true,
                gradient_tail: 0.14,
                mod_tone: Tone::Warning,
            },
        }
    }

    /// The effective [`BorderPolicy`] inferred from this chrome's panel and popup border usage.
    #[must_use]
    pub const fn border_policy(&self) -> BorderPolicy {
        if self.panel.border.is_some() && self.panel.border_width > 0.0 {
            BorderPolicy::Hairline
        } else if self.popup.border.is_some() && self.popup.border_width > 0.0 {
            BorderPolicy::Minimal
        } else {
            BorderPolicy::Layer
        }
    }
}

/// Every design token one editor draws with.
#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    pub color: Palette,
    pub text: TypeScale,
    pub space: Space,
    pub radius: Radii,
    pub stroke: Strokes,
    pub motion: Motion,
    pub size: Sizes,
    pub fonts: Faces,
    pub chrome: Chrome,
}

impl Tokens {
    fn from_parts(family: Family, color: &Palette, body_px: f32, unit: f32, radius: Radii) -> Self {
        let (text, space) = (TypeScale::around(body_px), Space::on(unit));
        let stroke = Strokes {
            hairline: 1.0,
            regular: 1.5,
            bold: 2.5,
        };
        Self {
            color: *color,
            size: Sizes::derive(&text, &space),
            text,
            space,
            radius,
            stroke,
            motion: Motion {
                hover_s: 0.12,
                ease: Ease::OutCubic,
            },
            fonts: Faces::default(),
            chrome: Chrome::for_family(family, radius, stroke),
        }
    }

    fn build(family: Family, h: [u32; 13], [control, panel, pill]: [f32; 3]) -> Self {
        let c = Color::from_hex;
        let p = Palette {
            canvas: c(h[0]),
            surface: c(h[1]),
            raised: c(h[2]),
            field: c(h[3]),
            well: c(h[4]),
            ink: c(h[5]),
            dim: c(h[6]),
            accent: c(h[7]),
            on_accent: c(h[8]),
            success: c(h[9]),
            warning: c(h[10]),
            danger: c(h[11]),
            hairline: c(h[12]),
        };
        Self::from_parts(
            family,
            &p,
            13.0,
            8.0,
            Radii {
                control,
                panel,
                pill,
            },
        )
    }

    /// Tokens from a core `morf_theme` look: its palette, body size, spacing unit and corners.
    #[must_use]
    pub fn from_look(look: Look) -> Self {
        let th = Theme::from_look(look);
        let r = Radii {
            control: th.corners.sm,
            panel: th.corners.md,
            pill: th.corners.pill,
        };
        Self::from_parts(
            Family::Studio,
            &Palette::from_look(look),
            th.body_px,
            th.spacing_unit,
            r,
        )
    }

    /// **Studio** family: neutral graphite palette, soft rounded fields (`5px`), pill buttons &
    /// `○` dot toggles, thick wedge-ring knobs with floating cap-cast shadow and outward hover
    /// bloom, and cyan modulation.
    #[must_use]
    pub fn studio() -> Self {
        Self::build(
            Family::Studio,
            [
                0x383838, 0x444444, 0x5E5E5E, 0x505050, 0x242424, 0xECECEC, 0xA6A6A6, 0xE8E8E8,
                0x2C2C2C, 0x4CA78E, 0x5BB2DD, 0xF1768E, 0x5C5C5C,
            ],
            [5.0, 12.0, 999.0],
        )
    }

    /// **Graphite** family: strictly achromatic graphite, `0px` square chrome, zero gradients,
    /// crisp `1px` hairlines, square-cut outline knobs, and emerald modulation (`Tone::Success`).
    #[must_use]
    pub fn graphite() -> Self {
        let p = Palette {
            canvas: Color::oklch(0.22, 0.0, 0.0),
            surface: Color::oklch(0.26, 0.0, 0.0),
            raised: Color::oklch(0.31, 0.0, 0.0),
            field: Color::oklch(0.16, 0.0, 0.0),
            well: Color::oklch(0.14, 0.0, 0.0),
            ink: Color::oklch(0.93, 0.0, 0.0),
            dim: Color::oklch(0.72, 0.0, 0.0),
            accent: Color::oklch(0.84, 0.0, 0.0),
            on_accent: Color::oklch(0.14, 0.0, 0.0),
            success: Color::oklch(0.72, 0.14, 145.0),
            warning: Color::oklch(0.75, 0.15, 105.0),
            danger: Color::oklch(0.62, 0.20, 25.0),
            hairline: Color::from_rgba8(255, 255, 255, 36),
        };
        Self::from_parts(
            Family::Graphite,
            &p,
            13.0,
            8.0,
            Radii {
                control: 0.0,
                panel: 0.0,
                pill: 0.0,
            },
        )
    }

    /// **Obsidian** family: deep nocturnal obsidian, `0px` architectural corners, linear & conical
    /// cyan gradient accents fading from dim tail to bright head, pointerless hollow-donut knobs
    /// with tight concentric gap, and yellow modulation.
    #[must_use]
    pub fn obsidian() -> Self {
        Self::build(
            Family::Obsidian,
            [
                0x141326, 0x1A1930, 0x3A3A4E, 0x100F21, 0x0C0B1A, 0xEDEFF7, 0x8A8DA8, 0x3EA0EB,
                0x0D1120, 0x4CD49A, 0xDDD46E, 0xE85D75, 0x2F2E4A,
            ],
            [0.0, 0.0, 0.0],
        )
    }

    /// Returns the built-in studio token preset for `family`.
    #[must_use]
    pub fn for_family(family: Family) -> Self {
        match family {
            Family::Studio => Self::studio(),
            Family::Graphite => Self::graphite(),
            Family::Obsidian => Self::obsidian(),
        }
    }

    /// The active design-system family.
    #[must_use]
    pub const fn family(&self) -> Family {
        self.chrome.family
    }

    /// Re-derives [`Sizes`] after the type scale or spacing changed.
    #[must_use]
    pub fn sizes_from_text(mut self) -> Self {
        self.size = Sizes::derive(&self.text, &self.space);
        self
    }
    #[must_use]
    pub const fn tone(&self, tone: Tone) -> Color {
        self.color.get(tone)
    }
    #[must_use]
    pub const fn radius_for(&self, role: RadiusRole) -> f32 {
        self.radius.role(role)
    }
    /// Gestalt spatial proximity rhythm derived from `self.space.m`.
    #[must_use]
    pub const fn rhythm(&self) -> crate::plane_core::Rhythm {
        crate::plane_core::Rhythm::from_unit(self.space.m)
    }
    #[must_use]
    pub fn ink(&self, ink: impl Into<Ink>) -> Color {
        self.color.ink(ink.into())
    }
}

impl Default for Tokens {
    fn default() -> Self {
        Self::from_look(Look::StudioDark)
    }
}
