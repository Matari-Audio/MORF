//! The design-system contract: every colour, size, radius, stroke and motion a kit component
//! uses, by role. Components ask for a role; a plugin's `<p>-design` crate fills the values.

use std::fmt;

use morf::Font;
use morf::motion::Ease;
use morf::theme::contrast::{NON_TEXT, contrast_ratio};
use morf::theme::{AccentScope, Color, ColorTokens, Look, Plane, Theme, ThemeSpec, derive};

pub use crate::plane_core::Tone;

/// Minimum perceptual OKLCH lightness step between adjacent elevation rungs
/// (`Well -> Canvas -> Surface -> Raised -> Overlay`) on the calibrated Spectrum 2 ladder.
pub const MIN_ELEVATION_STEP: f32 = 0.025;

/// Maximum perceptual OKLCH lightness step between adjacent elevation rungs
/// (`Well -> Canvas -> Surface -> Raised -> Overlay`) on the calibrated Spectrum 2 ladder.
pub const MAX_ELEVATION_STEP: f32 = 0.065;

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
    /// elevation ladder `Well -> Canvas -> Surface -> Raised -> Overlay`. The ladder climbs toward the
    /// ink: lighter on a dark ground, darker on a light one.
    ///
    /// # Errors
    /// Returns the first adjacent pair whose display OKLCH lightness fails to move toward the ink by
    /// at least [`MIN_ELEVATION_STEP`].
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
        let toward_ink = if display_l(Tone::Overlay) < display_l(Tone::Well) {
            -1.0
        } else {
            1.0
        };
        for pair in LADDER.windows(2) {
            let (lower, upper) = (pair[0], pair[1]);
            let (lower_l, upper_l) = (display_l(lower), display_l(upper));
            let step = (upper_l - lower_l) * toward_ink;
            if !step.is_finite() || step < min_step {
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

    /// The palette `spec` derives.
    #[must_use]
    pub fn from_spec(spec: &ThemeSpec) -> Self {
        Self::from_color_tokens(&derive(spec), AccentScope::Primary)
    }

    /// The palette of derived colours with `scope` as its accent. A tone may end up as text or as a
    /// fill, so accents and status colours take their text-grade form: 4.5:1 on every plane.
    #[must_use]
    pub fn from_color_tokens(c: &ColorTokens, scope: AccentScope) -> Self {
        let accent = c.accent(scope).text;
        Self {
            canvas: c.plane(Plane::Page),
            surface: c.plane(Plane::Panel),
            raised: c.plane(Plane::Raised),
            field: c.field,
            well: c.plane(Plane::Well),
            ink: c.ink,
            dim: c.dim,
            accent,
            on_accent: morf::theme::ink_on(accent),
            success: c.accent(AccentScope::Positive).text,
            warning: c.accent(AccentScope::Warn).text,
            danger: c.accent(AccentScope::Danger).text,
            hairline: c.hairline,
        }
    }

    /// The palette of a built-in look, calibrated onto the Spectrum 2 perceptual OKLCH tonal
    /// ladder so dark wells stay crisp subtle insets rather than near-black holes.
    #[must_use]
    pub fn from_look(look: Look) -> Self {
        Self::from_spec(&calibrated_look_spec(look))
    }
}

/// Calibrates built-in [`Look`] ground lightness onto the Spectrum 2 tonal ladder while keeping
/// each look's neutral hue, chroma, accent, and polarity intact.
fn calibrated_look_spec(look: Look) -> ThemeSpec {
    let mut spec = look.spec();
    let min_dark_ground = match look {
        Look::StudioDark | Look::AnalogWarm | Look::IceLab => 0.24,
        Look::HighContrast => 0.22,
        Look::PaperLight => return spec,
    };
    if spec.seed.0.l < min_dark_ground {
        spec.seed.0.l = min_dark_ground;
    }
    spec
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

/// The geometric spacing scale (Spectrum 2 two-track layout rhythm on an 8 px grid:
/// `xs = 4 / s = 6 / m = 8 / l = 12 / xl = 16`, plus [`Space::xxl`] `= 24`, corresponding to
/// `spacing-75 / 85 / 100 / 200 / 300 / 400`).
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

    /// Canonical Spectrum 2 geometric layout scale on an 8 px base unit
    /// (`xs = 4, s = 6, m = 8, l = 12, xl = 16, xxl() = 24`).
    #[must_use]
    pub fn spectrum2() -> Self {
        Self::on(8.0)
    }

    /// Major region separation (`3 * m`, `24 px` on an 8 px grid, Spectrum 2 `spacing-400`).
    /// Provided as an accessor so existing `Space { .. }` literals remain source-compatible.
    #[must_use]
    pub const fn xxl(&self) -> f32 {
        self.m * 3.0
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

impl Tokens {
    /// The tokens for what is in a box `side` high: an icon there is as large as the box less its
    /// padding, so it follows the box and nobody has to pick a size for it.
    #[must_use]
    pub fn in_box(&self, side: f32) -> Self {
        let mut t = self.clone();
        t.size.icon = (side - 2.0 * t.space.xs).max(0.0);
        t
    }
}

impl Sizes {
    #[must_use]
    pub fn derive(text: &TypeScale, space: &Space) -> Self {
        let line = (text.label * 1.25).round();
        let control = (((line + 2.0 * space.xs) / 4.0).round() * 4.0).max(line);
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
    pub(crate) fn from_parts(
        family: Family,
        color: &Palette,
        body_px: f32,
        unit: f32,
        radius: Radii,
    ) -> Self {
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

    /// **Studio** family: neutral graphite, soft rounded fields, pill buttons and toggles.
    #[must_use]
    pub fn studio() -> Self {
        Self::for_family(Family::Studio)
    }

    /// **Graphite** family: strictly achromatic with square corners.
    #[must_use]
    pub fn graphite() -> Self {
        Self::for_family(Family::Graphite)
    }

    /// **Obsidian** family: nocturnal violet ground, square corners, gradient cyan accents.
    #[must_use]
    pub fn obsidian() -> Self {
        Self::for_family(Family::Obsidian)
    }

    /// Returns the built-in studio token preset for `family`.
    #[must_use]
    pub fn for_family(family: Family) -> Self {
        crate::plane::tokens_from_style(&crate::plane::Style::of(family))
    }

    /// The colours the emitter needs to paint this theme's planes, for
    /// [`morf::Ui::set_color_tokens`]. Derive once per theme change, not per frame.
    #[must_use]
    pub fn color_tokens(&self) -> ColorTokens {
        let c = &self.color;
        derive(&ThemeSpec::from_ground(c.canvas, c.surface, c.accent))
    }

    /// These tokens with `scope` as the accent, for controls that read colours from tokens. Build one
    /// per scope when the theme changes and borrow it per frame.
    #[must_use]
    pub fn scoped(&self, scope: AccentScope) -> Self {
        let mut t = self.clone();
        let accent = self.color_tokens().accent(scope).text;
        (t.color.accent, t.color.on_accent) = (accent, morf::theme::ink_on(accent));
        t
    }

    /// High-contrast mode: hairlines become 3:1 boundaries and every surface draws one.
    #[must_use]
    pub fn high_contrast(mut self) -> Self {
        self.color.hairline = self.color_tokens().edge;
        let c = &mut self.chrome;
        for s in [
            &mut c.button,
            &mut c.field,
            &mut c.panel,
            &mut c.popup,
            &mut c.toggle,
        ] {
            (s.border, s.border_width) = (Some(Tone::Hairline), self.stroke.hairline);
        }
        self
    }

    /// Whether surfaces draw boundaries: the theme asks for borders and its line colour is solid and
    /// at least 3:1. A translucent hairline is decoration however dark the ground under it, and never
    /// becomes a control's border.
    #[must_use]
    pub fn edged(&self) -> bool {
        self.chrome.border_policy() == BorderPolicy::Hairline
            && self.color.hairline.0.a >= 1.0
            && contrast_ratio(self.color.hairline, self.color.surface) >= NON_TEXT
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
