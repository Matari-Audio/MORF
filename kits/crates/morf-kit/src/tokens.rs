//! The design-system contract: every colour, size, radius, stroke and motion a kit component
//! uses, by role. Components ask for a role; a plugin's `<p>-design` crate fills the values.

use std::fmt;

use morf::Font;
use morf::motion::Ease;
use morf::theme::contrast::{AA_TEXT, NON_TEXT, QUANTUM, contrast_ratio, fit, ink_on, readable};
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

/// Semantic corner-radius role mapped through [`Radii`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RadiusRole {
    Control,
    Container,
    Floating,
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
    pub secondary: Color,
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
            Tone::Secondary => self.secondary,
            Tone::OnAccent => self.on_accent,
            Tone::Success => self.success,
            Tone::Warning => self.warning,
            Tone::Danger => self.danger,
            Tone::Hairline => self.hairline,
        }
    }

    /// Checks perceptual OKLCH lightness monotonicity and minimum separation across the 5-rung
    /// elevation ladder `Well -> Canvas -> Surface -> Raised -> Overlay` after exact 8-bit sRGB
    /// display quantization. The ladder climbs toward the ink: lighter on a dark ground, darker on
    /// a light one.
    ///
    /// # Errors
    /// Returns the first adjacent pair whose quantized 8-bit display OKLCH lightness fails to move
    /// toward the ink by at least [`MIN_ELEVATION_STEP`].
    pub fn validate_elevation(&self) -> Result<(), ElevationViolation> {
        self.validate_elevation_with_min(MIN_ELEVATION_STEP)
    }

    /// Like [`Self::validate_elevation`] with a caller-specified minimum quantized 8-bit display
    /// OKLCH lightness step.
    ///
    /// # Errors
    /// Returns the first adjacent pair failing monotonicity or `min_step` separation after 8-bit
    /// sRGB quantization.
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
        let display_l = |tone: Tone| srgb8_lightness(self.get(tone));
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
    /// Same-level colours differ by hue and neighbouring levels by lightness. On dark grounds
    /// (`canvas.l <= ink.l`) the levels stay inside the saturated sRGB corridor at least
    /// `0.25` L above `canvas` (proportionally capped on narrow/mid-tone spans so low-glare dark
    /// themes never lose the dimmest level into the background); light grounds keep the symmetric
    /// `ink.l + 0.15 + 0.14 * level` ladder. Once gamut-mapped every pair stays ≥ [`SERIES_GAP`]
    /// ΔEok apart in every look.
    #[must_use]
    pub fn series(&self, k: u8) -> Color {
        const CANVAS_FLOOR: f32 = 0.25;
        const DARK_MIN_L: f32 = 0.42;
        const DARK_MAX_L: f32 = 0.80;

        let k = k % SERIES;
        let level = f32::from(k % 4);
        let finite_l = |v: f32, fallback: f32| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        let canvas_l = finite_l(self.canvas.0.l, 0.2);
        let ink_l = finite_l(self.ink.0.l, 0.9);
        let l = if canvas_l > ink_l {
            ink_l + (0.15 + 0.14 * level)
        } else {
            let span = ink_l - canvas_l;
            let floor = CANVAS_FLOOR.min(span * 0.46);
            let far = (canvas_l + floor).max(DARK_MIN_L).min(ink_l);
            let near = ink_l.min(DARK_MAX_L).max(far);
            near + (far - near) * (level / 3.0)
        };
        let base_h = if self.accent.0.h.is_finite() {
            self.accent.0.h
        } else {
            0.0
        };
        let h = base_h + f32::from(k / 4) * 90.0 + level * 22.5;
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
            secondary: c.accent(AccentScope::Secondary).text,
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

    /// Derives a WCAG-guaranteed palette from a full [`ColorThemeSpec`] including overrides.
    #[must_use]
    pub fn from_color_theme(spec: &ColorThemeSpec) -> Self {
        spec.resolve().palette
    }

    /// Resolves `overrides` on top of this palette with full WCAG contrast and elevation repair.
    #[must_use]
    pub fn with_overrides(&self, overrides: &ThemeOverrides) -> ResolvedTheme {
        let mut base = ThemeSpec::from_ground(self.canvas, self.surface, self.accent);
        base.secondary = Some(self.secondary);
        ColorThemeSpec {
            base,
            high_contrast: false,
            overrides: *overrides,
        }
        .resolve()
    }

    /// Repairs an arbitrary (possibly hand-constructed or mutated) palette so its elevation ladder
    /// is monotonic and every text and non-text role meets WCAG AA (`>= 4.5:1` / `>= 3.0:1`) in
    /// 8-bit sRGB.
    #[must_use]
    pub fn repaired_wcag(&self) -> Self {
        let mut base = ThemeSpec::from_ground(self.canvas, self.surface, self.accent);
        base.secondary = Some(self.secondary);
        let overrides = ThemeOverrides {
            canvas: Some(self.canvas),
            surface: Some(self.surface),
            raised: Some(self.raised),
            field: Some(self.field),
            well: Some(self.well),
            ink: Some(self.ink),
            dim: Some(self.dim),
            accent: Some(self.accent),
            secondary: Some(self.secondary),
            success: Some(self.success),
            warning: Some(self.warning),
            danger: Some(self.danger),
            hairline: Some(self.hairline),
            ..ThemeOverrides::EMPTY
        };
        ColorThemeSpec {
            base,
            high_contrast: false,
            overrides,
        }
        .resolve()
        .palette
    }

    /// The five structural surface planes plus resting field (`Well..=Overlay`, `Field`).
    #[must_use]
    pub const fn surface_grounds(&self) -> [Color; 6] {
        [
            self.well,
            self.canvas,
            self.surface,
            self.raised,
            self.overlay(),
            self.field,
        ]
    }

    /// Interactive / high-contrast neutral border colour guaranteed `>= 3.0:1` across every plane.
    #[must_use]
    pub fn edge(&self) -> Color {
        let grounds = self.surface_grounds();
        let candidate = if self.hairline.0.a >= 0.99 {
            self.hairline
        } else {
            self.surface.mix(self.ink, 0.5)
        };
        ensure_contrast(candidate, &grounds, NON_TEXT)
    }

    /// Keyboard focus-ring colour guaranteed `>= 3.0:1` across every plane.
    #[must_use]
    pub fn focus_ring(&self) -> Color {
        let grounds = self.surface_grounds();
        ensure_contrast(self.accent, &grounds, NON_TEXT)
    }

    /// Selection fill and legible foreground ink (`>= 4.5:1` on selection fill).
    #[must_use]
    pub fn selection(&self) -> (Color, Color) {
        let fill = fit(self.surface.mix(self.accent, 0.24).with_alpha(1.0));
        let on = ensure_contrast(self.ink, &[fill], AA_TEXT);
        (fill, on)
    }

    /// Cohesive, WCAG-verified plot, curve, and meter colours derived from this palette.
    #[must_use]
    pub fn plot_colors(&self) -> PlotPalette {
        let well_ground = [self.well];
        let meter_grounds = [self.well, self.surface];
        let grid = self.ink.with_alpha(0.12);
        let axis = ensure_contrast(self.dim, &well_ground, NON_TEXT);
        let trace = ensure_contrast(self.accent, &well_ground, NON_TEXT);
        let trace_secondary = ensure_contrast(self.secondary, &well_ground, NON_TEXT);
        let meter_ok = ensure_contrast(self.success, &meter_grounds, NON_TEXT);
        let meter_warn = ensure_contrast(self.warning, &meter_grounds, NON_TEXT);
        let meter_peak = ensure_contrast(self.danger, &meter_grounds, NON_TEXT);
        PlotPalette {
            bg: self.well,
            grid,
            axis,
            trace,
            trace_secondary,
            fill_top: trace.with_alpha(0.24),
            fill_bottom: trace.with_alpha(0.02),
            meter_ok,
            meter_warn,
            meter_peak,
        }
    }

    /// Audits this palette's elevation ladder and WCAG 8-bit sRGB contrast invariants.
    ///
    /// # Errors
    /// Returns the first [`WcagViolation`] detected.
    pub fn audit_wcag(&self) -> Result<(), WcagViolation> {
        if let Err(v) = self.validate_elevation() {
            return Err(WcagViolation::Elevation(v));
        }
        let grounds = self.surface_grounds();
        let ground_names = ["well", "canvas", "surface", "raised", "overlay", "field"];
        let check_all =
            |role: &'static str, fg: Color, min_ratio: f64| -> Result<(), WcagViolation> {
                for (&bg, &bg_name) in grounds.iter().zip(ground_names.iter()) {
                    let ratio = srgb8_contrast_ratio(fg, bg);
                    if ratio < min_ratio {
                        return Err(WcagViolation::Contrast {
                            role,
                            ground: bg_name,
                            ratio,
                            required: min_ratio,
                        });
                    }
                }
                Ok(())
            };

        check_all("ink", self.ink, 4.5)?;
        check_all("dim", self.dim, 4.5)?;
        check_all("accent", self.accent, 4.5)?;
        check_all("secondary", self.secondary, 4.5)?;
        check_all("success", self.success, 4.5)?;
        check_all("warning", self.warning, 4.5)?;
        check_all("danger", self.danger, 4.5)?;
        check_all("edge", self.edge(), 3.0)?;
        check_all("focus_ring", self.focus_ring(), 3.0)?;

        let on_accent_ratio = srgb8_contrast_ratio(self.on_accent, self.accent);
        if on_accent_ratio < 4.5 {
            return Err(WcagViolation::Contrast {
                role: "on_accent",
                ground: "accent",
                ratio: on_accent_ratio,
                required: 4.5,
            });
        }
        let (sel_fill, sel_ink) = self.selection();
        let sel_ratio = srgb8_contrast_ratio(sel_ink, sel_fill);
        if sel_ratio < 4.5 {
            return Err(WcagViolation::Contrast {
                role: "selection_ink",
                ground: "selection_fill",
                ratio: sel_ratio,
                required: 4.5,
            });
        }
        let plot = self.plot_colors();
        for (role, color) in [
            ("plot_axis", plot.axis),
            ("plot_trace", plot.trace),
            ("plot_trace_secondary", plot.trace_secondary),
            ("meter_ok", plot.meter_ok),
            ("meter_warn", plot.meter_warn),
            ("meter_peak", plot.meter_peak),
        ] {
            let ratio = srgb8_contrast_ratio(color, plot.bg);
            if ratio < 3.0 {
                return Err(WcagViolation::Contrast {
                    role,
                    ground: "plot_bg",
                    ratio,
                    required: 3.0,
                });
            }
        }
        Ok(())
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
/// `field`, `drawer`, `panel`, `knob`, `slider`, `fader`).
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
    /// Full WCAG-verified theme attached by [`ResolvedTheme::apply_to`] / [`Tokens::apply_color_theme`].
    /// Kept private on `Chrome` so existing `Tokens { .. }` and `Palette { .. }` literals remain
    /// 100% source-compatible while preserving all 27 resolved override roles end-to-end.
    pub(crate) resolved_theme: Option<ResolvedTheme>,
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
                resolved_theme: None,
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
                resolved_theme: None,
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
                resolved_theme: None,
            },
        }
    }

    /// Whether this chrome draws structural hairlines on panels.
    #[must_use]
    pub const fn hairline(&self) -> bool {
        self.panel.border.is_some() && self.panel.border_width > 0.0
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

    /// Tokens from a [`ThemeSpec`] with the default studio layout geometry.
    #[must_use]
    pub fn from_spec(spec: &ThemeSpec) -> Self {
        crate::plane::tokens_from_style(&crate::plane::Style {
            spec: *spec,
            ..crate::plane::Style::STUDIO
        })
    }

    /// Tokens from a full [`ColorThemeSpec`] (seed + high-contrast flag + fine token overrides)
    /// with WCAG contrast preservation and default studio layout geometry.
    #[must_use]
    pub fn from_color_theme(spec: &ColorThemeSpec) -> Self {
        let mut t = Self::from_spec(&spec.base);
        t.apply_color_theme(spec);
        t
    }

    /// Returns a copy of these tokens with `spec` applied while preserving layout geometry, fonts,
    /// and studio family.
    #[must_use]
    pub fn with_color_theme(mut self, spec: &ColorThemeSpec) -> Self {
        self.apply_color_theme(spec);
        self
    }

    /// Applies a [`ColorThemeSpec`] in place, updating [`Self::color`] and high-contrast edges
    /// without altering typography, spacing, or radii.
    pub fn apply_color_theme(&mut self, spec: &ColorThemeSpec) {
        spec.resolve().apply_to(self);
    }

    /// Resolves a full [`ResolvedTheme`] from this token bundle.
    ///
    /// When a [`ColorThemeSpec`] / [`ResolvedTheme`] was applied via [`Self::apply_color_theme`]
    /// or [`ResolvedTheme::apply_to`] and [`Self::color`] has not been mutated since, returns the
    /// exact stored [`ResolvedTheme`] so all 27 fine-grained override roles (`overlay`, `edge`,
    /// `muted`, `tertiary`, `modulation`, `info`, `focus_ring`, `selection`, `plot.*`, `meter.*`)
    /// survive end-to-end.
    #[must_use]
    pub fn resolved_theme(&self) -> ResolvedTheme {
        if let Some(stored) = self.active_resolved_theme() {
            return stored;
        }
        let mut base =
            ThemeSpec::from_ground(self.color.canvas, self.color.surface, self.color.accent);
        base.secondary = Some(self.color.secondary);
        ColorThemeSpec {
            base,
            high_contrast: self.edged(),
            overrides: ThemeOverrides {
                canvas: Some(self.color.canvas),
                surface: Some(self.color.surface),
                raised: Some(self.color.raised),
                field: Some(self.color.field),
                well: Some(self.color.well),
                ink: Some(self.color.ink),
                dim: Some(self.color.dim),
                accent: Some(self.color.accent),
                secondary: Some(self.color.secondary),
                success: Some(self.color.success),
                warning: Some(self.color.warning),
                danger: Some(self.color.danger),
                hairline: Some(self.color.hairline),
                ..ThemeOverrides::EMPTY
            },
        }
        .resolve()
    }

    #[inline]
    const fn active_resolved_theme(&self) -> Option<ResolvedTheme> {
        match self.chrome.resolved_theme {
            Some(stored) if palette_bit_eq(&stored.palette, &self.color) => Some(stored),
            _ => None,
        }
    }

    /// Reads any of the 27 [`OverrideRole`]s from this token bundle, honouring explicit overrides
    /// applied via [`Self::apply_color_theme`] or [`ResolvedTheme::apply_to`].
    #[must_use]
    pub fn role_color(&self, role: OverrideRole) -> Color {
        self.resolved_theme().role_color(role)
    }

    /// Cohesive, WCAG-verified plot, curve, and meter colours (preserving explicit plot/meter
    /// overrides when applied via [`Self::apply_color_theme`]).
    #[must_use]
    pub fn plot_colors(&self) -> PlotPalette {
        if let Some(stored) = self.active_resolved_theme() {
            stored.plot
        } else {
            self.color.plot_colors()
        }
    }

    /// Interactive / high-contrast border colour (`>= 3.0:1` across all surface planes, preserving
    /// explicit [`OverrideRole::Edge`] overrides).
    #[must_use]
    pub fn edge_color(&self) -> Color {
        if let Some(stored) = self.active_resolved_theme() {
            stored.edge
        } else {
            self.color.edge()
        }
    }

    /// Keyboard focus-ring colour (`>= 3.0:1` across all surface planes, preserving explicit
    /// [`OverrideRole::FocusRing`] overrides).
    #[must_use]
    pub fn focus_color(&self) -> Color {
        if let Some(stored) = self.active_resolved_theme() {
            stored.focus_ring
        } else {
            self.color.focus_ring()
        }
    }

    /// Selection `(fill, ink, border)` preserving explicit [`OverrideRole::Selection`] overrides.
    #[must_use]
    pub fn selection_colors(&self) -> (Color, Color, Color) {
        let r = self.resolved_theme();
        (r.selection_fill, r.selection_ink, r.selection_border)
    }

    /// Secondary/muted caption ink (`>= 3.0:1`, preserving [`OverrideRole::Muted`]).
    #[must_use]
    pub fn muted_color(&self) -> Color {
        self.resolved_theme().muted
    }

    /// Modulation accent text colour (`>= 4.5:1`, preserving [`OverrideRole::Modulation`]).
    #[must_use]
    pub fn modulation_color(&self) -> Color {
        self.resolved_theme().modulation.text
    }

    /// Tertiary accent text colour (`>= 4.5:1`, preserving [`OverrideRole::Tertiary`]).
    #[must_use]
    pub fn tertiary_color(&self) -> Color {
        self.resolved_theme().tertiary.text
    }

    /// Informational status text colour (`>= 4.5:1`, preserving [`OverrideRole::Info`]).
    #[must_use]
    pub fn info_color(&self) -> Color {
        self.resolved_theme().info.text
    }

    /// Floating overlay plane colour (preserving explicit [`OverrideRole::Overlay`] overrides).
    #[must_use]
    pub const fn overlay_color(&self) -> Color {
        if let Some(stored) = self.active_resolved_theme() {
            stored.overlay
        } else {
            self.color.overlay()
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
        if let Some(stored) = self.active_resolved_theme() {
            return stored.color_tokens();
        }
        let c = &self.color;
        let mut spec = ThemeSpec::from_ground(c.canvas, c.surface, c.accent);
        spec.secondary = Some(c.secondary);
        derive(&spec)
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
        self.chrome.hairline()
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
        if matches!(tone, Tone::Overlay) {
            return self.overlay_color();
        }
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

/// Safe minimum OKLCH lightness step enforced when resolving custom surface overrides, giving
/// headroom above [`MIN_ELEVATION_STEP`] after 8-bit display quantization.
pub const SAFE_LADDER_STEP: f32 = 0.032;

/// Minimum dark-theme lightness floor for `Well` so 8-bit displays distinguish `Well` from `Canvas`.
const DARK_LADDER_LO: f32 = 0.06;
/// Maximum dark-theme lightness ceiling for `Overlay` so both `Overlay` and `Palette::overlay()`
/// (up to `+0.06` above `Raised`) stay `>= 7.1:1` from white ink.
const DARK_LADDER_HI: f32 = 0.42;
/// Minimum light-theme lightness floor for `Overlay` so both `Overlay` and `Palette::overlay()`
/// (up to `-0.06` below `Raised`) stay `>= 7.1:1` from black ink.
const LIGHT_LADDER_LO: f32 = 0.70;
/// Maximum light-theme lightness ceiling for `Well` so `Well` stays distinct from `Canvas`.
const LIGHT_LADDER_HI: f32 = 0.985;
/// Maximum chroma permitted on neutral surface planes before gamut/luminance adaptation.
const MAX_SURFACE_CHROMA: f32 = 0.14;
/// Minimum ΔEok change that marks an override role as contrast-adapted.
const ADAPTATION_EPSILON: f32 = 0.015;

#[inline]
const fn color_bit_eq(a: Color, b: Color) -> bool {
    a.0.l.to_bits() == b.0.l.to_bits()
        && a.0.c.to_bits() == b.0.c.to_bits()
        && a.0.h.to_bits() == b.0.h.to_bits()
        && a.0.a.to_bits() == b.0.a.to_bits()
}

#[inline]
const fn palette_bit_eq(a: &Palette, b: &Palette) -> bool {
    color_bit_eq(a.canvas, b.canvas)
        && color_bit_eq(a.surface, b.surface)
        && color_bit_eq(a.raised, b.raised)
        && color_bit_eq(a.field, b.field)
        && color_bit_eq(a.well, b.well)
        && color_bit_eq(a.ink, b.ink)
        && color_bit_eq(a.dim, b.dim)
        && color_bit_eq(a.accent, b.accent)
        && color_bit_eq(a.secondary, b.secondary)
        && color_bit_eq(a.on_accent, b.on_accent)
        && color_bit_eq(a.success, b.success)
        && color_bit_eq(a.warning, b.warning)
        && color_bit_eq(a.danger, b.danger)
        && color_bit_eq(a.hairline, b.hairline)
}

/// OKLCH perceptual lightness of `color` after exact 8-bit sRGB display quantization.
#[must_use]
pub fn srgb8_lightness(color: Color) -> f32 {
    let [r, g, b, _] = color.to_srgb_rgba8();
    Color::from_rgb8(r, g, b).0.l
}

/// WCAG 2.x relative luminance computed from exact 8-bit display sRGB channels.
#[must_use]
pub fn srgb8_luminance(color: Color) -> f64 {
    let [r, g, b, _] = color.to_srgb_rgba8();
    let lin = |v: u8| {
        let c = f64::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG 2.x contrast ratio (`1.0..=21.0`) from exact 8-bit sRGB display values, compositing
/// translucent `fg` over opaque `bg` in linear sRGB.
#[must_use]
pub fn srgb8_contrast_ratio(fg: Color, bg: Color) -> f64 {
    let [fr, fg_c, fb, fa] = fg.to_srgb_rgba8();
    let [br, bg_c, bb, _] = bg.to_srgb_rgba8();
    let lin = |v: u8| {
        let c = f64::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let a = f64::from(fa) / 255.0;
    let over_r = lin(fr) * a + lin(br) * (1.0 - a);
    let over_g = lin(fg_c) * a + lin(bg_c) * (1.0 - a);
    let over_b = lin(fb) * a + lin(bb) * (1.0 - a);
    let under = 0.2126 * lin(br) + 0.7152 * lin(bg_c) + 0.0722 * lin(bb);
    let over = 0.2126 * over_r + 0.7152 * over_g + 0.0722 * over_b;
    (over.max(under) + 0.05) / (over.min(under) + 0.05)
}

#[must_use]
fn sanitize_color(color: Color, fallback_l: f32) -> Color {
    let or = |v: f32, d: f32| if v.is_finite() { v } else { d };
    Color::oklcha(
        or(color.0.l, fallback_l).clamp(0.0, 1.0),
        or(color.0.c, 0.0).clamp(0.0, 0.4),
        or(color.0.h, 0.0).rem_euclid(360.0),
        or(color.0.a, 1.0).clamp(0.0, 1.0),
    )
}

/// Attempts to find a colour closest to `fg` that reaches at least `min_ratio` contrast against
/// every ground in `grounds` under BOTH linear float contrast and exact 8-bit sRGB display
/// contrast, searching hue-preserving OKLCH lightness steps (desaturating only toward the poles)
/// followed by neutral achromatic OKLCH lightness steps (`0..=255`).
///
/// # Guarantees
/// - For any **single opaque** ground and `min_ratio <= 4.5` (`AA_TEXT`), always returns `Ok`
///   because the black and white poles satisfy `max(CR(white, g), CR(black, g)) >= sqrt(21) ≈ 4.58:1`.
/// - For coherent single-polarity plane ladders derived by [`ColorThemeSpec::resolve`], always
///   returns `Ok` for `AA_TEXT` (`4.5:1`) and `NON_TEXT` (`3.0:1`).
///
/// # Errors
/// Returns `Err(best_effort)` when no candidate in the hue-preserving or neutral achromatic
/// lightness search space satisfies `min_ratio` against every ground in `grounds` simultaneously
/// (this is not an exhaustive 16.7M sRGB cube search; for example, `[black, white]` at
/// `min_ratio = 7.0` is mathematically impossible). `best_effort` maximizes the worst-case 8-bit
/// sRGB contrast found across that search space.
pub fn try_ensure_contrast(fg: Color, grounds: &[Color], min_ratio: f32) -> Result<Color, Color> {
    let min_ratio = if min_ratio.is_finite() {
        min_ratio.clamp(1.0, 21.0)
    } else {
        AA_TEXT
    };
    let base = fit(sanitize_color(fg, 0.5).with_alpha(1.0));
    if grounds.is_empty() {
        return Ok(base);
    }
    let min_f64 = f64::from(min_ratio);
    let passes = |c: Color| {
        grounds.iter().all(|&g| {
            let g = g.with_alpha(1.0);
            contrast_ratio(c, g) >= min_ratio && srgb8_contrast_ratio(c, g) >= min_f64
        })
    };
    if passes(base) {
        return Ok(base);
    }
    let solved = readable(base, grounds, (min_ratio + QUANTUM).min(21.0));
    if passes(solved) {
        return Ok(solved);
    }
    let worst8 = |c: Color| {
        grounds
            .iter()
            .map(|&g| srgb8_contrast_ratio(c, g.with_alpha(1.0)))
            .fold(f64::INFINITY, f64::min)
    };
    let white = Color::oklch(1.0, 0.0, base.0.h);
    let black = Color::oklch(0.0, 0.0, base.0.h);
    let pole_l = if worst8(white) >= worst8(black) {
        1.0
    } else {
        0.0
    };
    let pole = Color::oklch(pole_l, 0.0, base.0.h);
    if passes(pole) {
        let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
        let mut best = pole;
        for _ in 0..20 {
            let mid = f32::midpoint(lo, hi);
            let cand = fit(Color::oklch(
                solved.0.l + (pole_l - solved.0.l) * mid,
                solved.0.c * (1.0 - mid),
                base.0.h,
            ));
            if passes(cand) {
                best = cand;
                hi = mid;
            } else {
                lo = mid;
            }
        }
        return Ok(best);
    }

    // Neither pole satisfies all grounds simultaneously (e.g. mixed light+dark grounds such as
    // `[black, white]`). Search the neutral lightness axis to either find a passing interior
    // solution (e.g. mid-grey reaches ~4.58:1 on both black and white) or return the true
    // max-min contrast colour rather than a 1:1 pole.
    let mut best_color = pole;
    let mut best_ratio = worst8(pole);
    let mut best_passing: Option<(Color, f32)> = None;
    for step in 0..=255_u16 {
        let l = f32::from(step) / 255.0;
        let cand = fit(Color::oklch(l, 0.0, base.0.h));
        let ratio = worst8(cand);
        if ratio > best_ratio {
            best_ratio = ratio;
            best_color = cand;
        }
        if passes(cand) {
            let dist = (l - base.0.l).abs();
            if best_passing.is_none_or(|(_, d)| dist < d) {
                best_passing = Some((cand, dist));
            }
        }
    }
    if let Some((passing, _)) = best_passing {
        return Ok(passing);
    }
    Err(best_color)
}

/// Searches hue-preserving OKLCH lightness steps (desaturating only toward the poles) and neutral
/// achromatic OKLCH lightness steps to satisfy `min_ratio` contrast on `grounds` in both linear
/// float and exact 8-bit sRGB display space.
///
/// Guaranteed to satisfy any single opaque ground at WCAG AA (`min_ratio <= 4.5`, since the black
/// and white poles guarantee `>= sqrt(21) ≈ 4.58:1`) and every coherent single-polarity plane
/// ladder produced by [`ColorThemeSpec::resolve`]. When no candidate in that search space satisfies
/// every ground simultaneously, returns the best-effort candidate maximizing worst-case 8-bit
/// contrast; call [`try_ensure_contrast`] when an explicit `Err(best_effort)` signal is required.
#[must_use]
pub fn ensure_contrast(fg: Color, grounds: &[Color], min_ratio: f32) -> Color {
    match try_ensure_contrast(fg, grounds, min_ratio) {
        Ok(c) | Err(c) => c,
    }
}

/// Returns a foreground ink on `bg` guaranteed `>= 4.5:1` in exact 8-bit sRGB display contrast.
#[must_use]
pub fn ensure_ink_on(bg: Color) -> Color {
    let bg = fit(sanitize_color(bg, 0.2).with_alpha(1.0));
    let candidate = ink_on(bg);
    if srgb8_contrast_ratio(candidate, bg) >= 4.5 {
        return candidate;
    }
    let white = Color::oklch(1.0, 0.0, bg.0.h);
    let black = Color::oklch(0.0, 0.0, bg.0.h);
    if srgb8_contrast_ratio(white, bg) >= srgb8_contrast_ratio(black, bg) {
        white
    } else {
        black
    }
}

/// Projects five arbitrary raw OKLCH lightness values `[well, canvas, surface, raised, overlay]`
/// onto a strictly monotonic ladder inside `[lo, hi]` with at least `min_step` separation between
/// adjacent rungs (ascending toward white when `!light`, descending toward black when `light`).
///
/// Pure and total over all IEEE-754 `f32` inputs (including `NaN` and `±inf`).
#[must_use]
pub fn clamp_ladder_lightness(
    raw: [f32; 5],
    min_step: f32,
    lo: f32,
    hi: f32,
    light: bool,
) -> [f32; 5] {
    let (lo, hi) = if lo.is_finite() && hi.is_finite() {
        let a = lo.clamp(0.0, 1.0);
        let b = hi.clamp(0.0, 1.0);
        if a <= b { (a, b) } else { (b, a) }
    } else {
        (DARK_LADDER_LO, DARK_LADDER_HI)
    };
    let span = hi - lo;
    let max_step = span * 0.25;
    let step = if min_step.is_finite() {
        min_step.clamp(0.0, max_step)
    } else {
        max_step
    };

    // Work in ascending coordinates u in [a, b] where u[0] <= u[1] <= ... <= u[4].
    let (a, b) = if light {
        (1.0 - hi, 1.0 - lo)
    } else {
        (lo, hi)
    };
    let mut u = [0.0_f32; 5];
    for i in 0..5 {
        let idx = i as f32;
        let rem = (4 - i) as f32;
        let slot_lo = (a + idx * step).min(b);
        let slot_hi = (b - rem * step).max(slot_lo);
        let mapped = if raw[i].is_finite() {
            let clamped = raw[i].clamp(0.0, 1.0);
            if light { 1.0 - clamped } else { clamped }
        } else {
            f32::midpoint(slot_lo, slot_hi)
        };
        u[i] = mapped.clamp(slot_lo, slot_hi);
    }
    for i in 1..5 {
        let min_next = u[i - 1] + step;
        if u[i] < min_next {
            u[i] = min_next.min(b - (4 - i) as f32 * step);
        }
    }
    for i in (0..4).rev() {
        let max_prev = u[i + 1] - step;
        if u[i] > max_prev {
            u[i] = max_prev.max(a + i as f32 * step);
        }
    }
    if light {
        u.map(|v| (1.0 - v).clamp(lo, hi))
    } else {
        u.map(|v| v.clamp(lo, hi))
    }
}

/// Curated built-in studio theme presets available in Color Theme Settings and plugin shells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemePreset {
    /// Calibrated Spectrum 2 neutral dark studio theme.
    #[default]
    StudioDark,
    /// Crisp daylight light theme with dark ink and cool neutral paper planes.
    PaperLight,
    /// High-contrast dark theme with 3:1 structural borders on every interactive surface.
    HighContrast,
    /// Warm charcoal dark theme with amber studio accent.
    AnalogWarm,
    /// Cool dark slate theme with ice-cyan instrument accent.
    IceLab,
    /// Strictly achromatic flat graphite theme.
    Graphite,
    /// Nocturnal violet dark theme with cyan accent.
    Obsidian,
}

impl ThemePreset {
    /// Every built-in preset in UI display order.
    pub const ALL: [Self; 7] = [
        Self::StudioDark,
        Self::PaperLight,
        Self::HighContrast,
        Self::AnalogWarm,
        Self::IceLab,
        Self::Graphite,
        Self::Obsidian,
    ];

    /// Stable machine identifier for persistence and import/export.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::StudioDark => "studio-dark",
            Self::PaperLight => "paper-light",
            Self::HighContrast => "high-contrast",
            Self::AnalogWarm => "analog-warm",
            Self::IceLab => "ice-lab",
            Self::Graphite => "graphite",
            Self::Obsidian => "obsidian",
        }
    }

    /// Concise human-readable label for UI chips and menus.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::StudioDark => "Dark",
            Self::PaperLight => "Light",
            Self::HighContrast => "High contrast",
            Self::AnalogWarm => "Warm",
            Self::IceLab => "Ice",
            Self::Graphite => "Graphite",
            Self::Obsidian => "Obsidian",
        }
    }

    /// Parses a preset from its [`Self::id`] or [`Self::label`] (case-insensitive).
    #[must_use]
    pub fn from_id(text: &str) -> Option<Self> {
        let needle = text.trim();
        Self::ALL
            .into_iter()
            .find(|p| p.id().eq_ignore_ascii_case(needle) || p.label().eq_ignore_ascii_case(needle))
    }

    /// Underlying declarative [`ThemeSpec`] calibrated onto the Spectrum 2 tonal ladder.
    #[must_use]
    pub fn spec(self) -> ThemeSpec {
        match self {
            Self::StudioDark => calibrated_look_spec(Look::StudioDark),
            Self::PaperLight => calibrated_look_spec(Look::PaperLight),
            Self::HighContrast => calibrated_look_spec(Look::HighContrast),
            Self::AnalogWarm => calibrated_look_spec(Look::AnalogWarm),
            Self::IceLab => calibrated_look_spec(Look::IceLab),
            Self::Graphite => crate::plane::Style::GRAPHITE.spec,
            Self::Obsidian => crate::plane::Style::OBSIDIAN.spec,
        }
    }

    /// Whether this preset enables 3:1 structural borders by default.
    #[must_use]
    pub const fn high_contrast(self) -> bool {
        matches!(self, Self::HighContrast)
    }

    /// Builds a complete [`ColorThemeSpec`] for this preset.
    #[must_use]
    pub fn color_theme_spec(self) -> ColorThemeSpec {
        ColorThemeSpec {
            base: self.spec(),
            high_contrast: self.high_contrast(),
            overrides: ThemeOverrides::EMPTY,
        }
    }
}

/// Semantic grouping of fine-grained token overrides for Settings UI organization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverrideGroup {
    Planes,
    Text,
    Accents,
    Data,
}

impl OverrideGroup {
    pub const ALL: [Self; 4] = [Self::Planes, Self::Text, Self::Accents, Self::Data];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Planes => "Planes & borders",
            Self::Text => "Text",
            Self::Accents => "Accents & status",
            Self::Data => "Focus, selection & plots",
        }
    }
}

/// Every fine-grained token role addressable via [`ThemeOverrides`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum OverrideRole {
    Canvas = 0,
    Surface = 1,
    Raised = 2,
    Field = 3,
    Well = 4,
    Overlay = 5,
    Hairline = 6,
    Edge = 7,
    Ink = 8,
    Dim = 9,
    Muted = 10,
    Accent = 11,
    Secondary = 12,
    Tertiary = 13,
    Modulation = 14,
    Success = 15,
    Warning = 16,
    Danger = 17,
    Info = 18,
    FocusRing = 19,
    Selection = 20,
    PlotGrid = 21,
    PlotTrace = 22,
    PlotTraceSecondary = 23,
    MeterOk = 24,
    MeterWarn = 25,
    MeterPeak = 26,
}

impl OverrideRole {
    /// Every override role in canonical display and persistence order.
    pub const ALL: [Self; 27] = [
        Self::Canvas,
        Self::Surface,
        Self::Raised,
        Self::Field,
        Self::Well,
        Self::Overlay,
        Self::Hairline,
        Self::Edge,
        Self::Ink,
        Self::Dim,
        Self::Muted,
        Self::Accent,
        Self::Secondary,
        Self::Tertiary,
        Self::Modulation,
        Self::Success,
        Self::Warning,
        Self::Danger,
        Self::Info,
        Self::FocusRing,
        Self::Selection,
        Self::PlotGrid,
        Self::PlotTrace,
        Self::PlotTraceSecondary,
        Self::MeterOk,
        Self::MeterWarn,
        Self::MeterPeak,
    ];

    /// Bit flag in [`ResolvedTheme::adapted_roles`].
    #[must_use]
    pub const fn bit(self) -> u32 {
        1_u32 << (self as u8)
    }

    /// Stable persistence key (never collides with `"Background"`, `"Accent"`, `"Second accent"`,
    /// `"Third accent"`, `"Contrast"`, `"High contrast"`, or `"Preset"`).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Canvas => "Canvas",
            Self::Surface => "Surface",
            Self::Raised => "Raised",
            Self::Field => "Field",
            Self::Well => "Well",
            Self::Overlay => "Overlay",
            Self::Hairline => "Hairline",
            Self::Edge => "Border",
            Self::Ink => "Text",
            Self::Dim => "Secondary text",
            Self::Muted => "Muted text",
            Self::Accent => "Primary override",
            Self::Secondary => "Secondary override",
            Self::Tertiary => "Tertiary override",
            Self::Modulation => "Modulation",
            Self::Success => "Success",
            Self::Warning => "Warning",
            Self::Danger => "Danger",
            Self::Info => "Info",
            Self::FocusRing => "Focus ring",
            Self::Selection => "Selection",
            Self::PlotGrid => "Plot grid",
            Self::PlotTrace => "Plot trace",
            Self::PlotTraceSecondary => "Plot secondary",
            Self::MeterOk => "Meter ok",
            Self::MeterWarn => "Meter warn",
            Self::MeterPeak => "Meter peak",
        }
    }

    /// Compact UI label for Settings swatch chips.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Canvas => "Canvas",
            Self::Surface => "Surface",
            Self::Raised => "Raised",
            Self::Field => "Field",
            Self::Well => "Well",
            Self::Overlay => "Overlay",
            Self::Hairline => "Hairline",
            Self::Edge => "Border",
            Self::Ink => "Primary",
            Self::Dim => "Secondary",
            Self::Muted => "Muted",
            Self::Accent => "Primary",
            Self::Secondary => "Secondary",
            Self::Tertiary => "Tertiary",
            Self::Modulation => "Modulation",
            Self::Success => "Success",
            Self::Warning => "Warning",
            Self::Danger => "Danger",
            Self::Info => "Info",
            Self::FocusRing => "Focus",
            Self::Selection => "Selection",
            Self::PlotGrid => "Grid",
            Self::PlotTrace => "Trace",
            Self::PlotTraceSecondary => "Trace 2",
            Self::MeterOk => "Meter ok",
            Self::MeterWarn => "Meter warn",
            Self::MeterPeak => "Meter peak",
        }
    }

    /// Semantic UI group owning this role.
    #[must_use]
    pub const fn group(self) -> OverrideGroup {
        match self {
            Self::Canvas
            | Self::Surface
            | Self::Raised
            | Self::Field
            | Self::Well
            | Self::Overlay
            | Self::Hairline
            | Self::Edge => OverrideGroup::Planes,
            Self::Ink | Self::Dim | Self::Muted => OverrideGroup::Text,
            Self::Accent
            | Self::Secondary
            | Self::Tertiary
            | Self::Modulation
            | Self::Success
            | Self::Warning
            | Self::Danger
            | Self::Info => OverrideGroup::Accents,
            Self::FocusRing
            | Self::Selection
            | Self::PlotGrid
            | Self::PlotTrace
            | Self::PlotTraceSecondary
            | Self::MeterOk
            | Self::MeterWarn
            | Self::MeterPeak => OverrideGroup::Data,
        }
    }

    /// Looks up a role from its persistence key (case-insensitive).
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        let needle = key.trim();
        Self::ALL
            .into_iter()
            .find(|role| role.key().eq_ignore_ascii_case(needle))
    }
}

/// Optional per-role colour overrides layered over a [`ThemeSpec`]. Every unset field derives
/// cohesively from the theme seed; every set field is automatically contrast-verified on resolve.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ThemeOverrides {
    pub canvas: Option<Color>,
    pub surface: Option<Color>,
    pub raised: Option<Color>,
    pub field: Option<Color>,
    pub well: Option<Color>,
    pub overlay: Option<Color>,
    pub hairline: Option<Color>,
    pub edge: Option<Color>,
    pub ink: Option<Color>,
    pub dim: Option<Color>,
    pub muted: Option<Color>,
    pub accent: Option<Color>,
    pub secondary: Option<Color>,
    pub tertiary: Option<Color>,
    pub modulation: Option<Color>,
    pub success: Option<Color>,
    pub warning: Option<Color>,
    pub danger: Option<Color>,
    pub info: Option<Color>,
    pub focus_ring: Option<Color>,
    pub selection: Option<Color>,
    pub plot_grid: Option<Color>,
    pub plot_trace: Option<Color>,
    pub plot_trace_secondary: Option<Color>,
    pub meter_ok: Option<Color>,
    pub meter_warn: Option<Color>,
    pub meter_peak: Option<Color>,
}

impl ThemeOverrides {
    /// An empty override set (`const`-constructible).
    pub const EMPTY: Self = Self {
        canvas: None,
        surface: None,
        raised: None,
        field: None,
        well: None,
        overlay: None,
        hairline: None,
        edge: None,
        ink: None,
        dim: None,
        muted: None,
        accent: None,
        secondary: None,
        tertiary: None,
        modulation: None,
        success: None,
        warning: None,
        danger: None,
        info: None,
        focus_ring: None,
        selection: None,
        plot_grid: None,
        plot_trace: None,
        plot_trace_secondary: None,
        meter_ok: None,
        meter_warn: None,
        meter_peak: None,
    };

    /// Reads the optional override for `role`.
    #[must_use]
    pub const fn get(&self, role: OverrideRole) -> Option<Color> {
        match role {
            OverrideRole::Canvas => self.canvas,
            OverrideRole::Surface => self.surface,
            OverrideRole::Raised => self.raised,
            OverrideRole::Field => self.field,
            OverrideRole::Well => self.well,
            OverrideRole::Overlay => self.overlay,
            OverrideRole::Hairline => self.hairline,
            OverrideRole::Edge => self.edge,
            OverrideRole::Ink => self.ink,
            OverrideRole::Dim => self.dim,
            OverrideRole::Muted => self.muted,
            OverrideRole::Accent => self.accent,
            OverrideRole::Secondary => self.secondary,
            OverrideRole::Tertiary => self.tertiary,
            OverrideRole::Modulation => self.modulation,
            OverrideRole::Success => self.success,
            OverrideRole::Warning => self.warning,
            OverrideRole::Danger => self.danger,
            OverrideRole::Info => self.info,
            OverrideRole::FocusRing => self.focus_ring,
            OverrideRole::Selection => self.selection,
            OverrideRole::PlotGrid => self.plot_grid,
            OverrideRole::PlotTrace => self.plot_trace,
            OverrideRole::PlotTraceSecondary => self.plot_trace_secondary,
            OverrideRole::MeterOk => self.meter_ok,
            OverrideRole::MeterWarn => self.meter_warn,
            OverrideRole::MeterPeak => self.meter_peak,
        }
    }

    /// Sets or clears the override for `role`.
    pub const fn set(&mut self, role: OverrideRole, value: Option<Color>) {
        match role {
            OverrideRole::Canvas => self.canvas = value,
            OverrideRole::Surface => self.surface = value,
            OverrideRole::Raised => self.raised = value,
            OverrideRole::Field => self.field = value,
            OverrideRole::Well => self.well = value,
            OverrideRole::Overlay => self.overlay = value,
            OverrideRole::Hairline => self.hairline = value,
            OverrideRole::Edge => self.edge = value,
            OverrideRole::Ink => self.ink = value,
            OverrideRole::Dim => self.dim = value,
            OverrideRole::Muted => self.muted = value,
            OverrideRole::Accent => self.accent = value,
            OverrideRole::Secondary => self.secondary = value,
            OverrideRole::Tertiary => self.tertiary = value,
            OverrideRole::Modulation => self.modulation = value,
            OverrideRole::Success => self.success = value,
            OverrideRole::Warning => self.warning = value,
            OverrideRole::Danger => self.danger = value,
            OverrideRole::Info => self.info = value,
            OverrideRole::FocusRing => self.focus_ring = value,
            OverrideRole::Selection => self.selection = value,
            OverrideRole::PlotGrid => self.plot_grid = value,
            OverrideRole::PlotTrace => self.plot_trace = value,
            OverrideRole::PlotTraceSecondary => self.plot_trace_secondary = value,
            OverrideRole::MeterOk => self.meter_ok = value,
            OverrideRole::MeterWarn => self.meter_warn = value,
            OverrideRole::MeterPeak => self.meter_peak = value,
        }
    }

    /// Returns `true` when no role override is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Number of active role overrides.
    #[must_use]
    pub fn count(&self) -> usize {
        OverrideRole::ALL
            .into_iter()
            .filter(|&role| self.get(role).is_some())
            .count()
    }

    /// Clears every override back to derived defaults.
    pub const fn clear(&mut self) {
        *self = Self::EMPTY;
    }
}

/// Unified declarative colour theme specification: a [`ThemeSpec`] seed, an optional high-contrast
/// boundary mode, and optional fine-grained [`ThemeOverrides`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorThemeSpec {
    pub base: ThemeSpec,
    pub high_contrast: bool,
    pub overrides: ThemeOverrides,
}

impl ColorThemeSpec {
    /// Creates a theme spec from `base` with no fine-grained overrides.
    #[must_use]
    pub const fn new(base: ThemeSpec) -> Self {
        Self {
            base,
            high_contrast: false,
            overrides: ThemeOverrides::EMPTY,
        }
    }

    /// Creates a theme spec from a curated [`ThemePreset`].
    #[must_use]
    pub fn from_preset(preset: ThemePreset) -> Self {
        preset.color_theme_spec()
    }

    /// Sets the base ground seed colour.
    #[must_use]
    pub const fn with_seed(mut self, seed: Color) -> Self {
        self.base.seed = seed;
        self
    }

    /// Sets the base primary accent colour.
    #[must_use]
    pub const fn with_primary(mut self, primary: Color) -> Self {
        self.base.primary = primary;
        self
    }

    /// Sets the optional base secondary accent colour.
    #[must_use]
    pub const fn with_secondary(mut self, secondary: Option<Color>) -> Self {
        self.base.secondary = secondary;
        self
    }

    /// Sets the optional base tertiary accent colour.
    #[must_use]
    pub const fn with_tertiary(mut self, tertiary: Option<Color>) -> Self {
        self.base.tertiary = tertiary;
        self
    }

    /// Sets the tonal-ladder contrast multiplier (clamped to [`ThemeSpec::CONTRAST`]).
    #[must_use]
    pub fn with_contrast(mut self, contrast: f32) -> Self {
        let (lo, hi) = ThemeSpec::CONTRAST;
        self.base.contrast = if contrast.is_finite() {
            contrast.clamp(lo, hi)
        } else {
            1.0
        };
        self
    }

    /// Toggles high-contrast mode (3:1 neutral borders and full-strength secondary ink).
    #[must_use]
    pub const fn with_high_contrast(mut self, enabled: bool) -> Self {
        self.high_contrast = enabled;
        self
    }

    /// Sets a single role override.
    #[must_use]
    pub const fn with_override(mut self, role: OverrideRole, color: Color) -> Self {
        self.overrides.set(role, Some(color));
        self
    }

    /// Clears a single role override.
    #[must_use]
    pub const fn without_override(mut self, role: OverrideRole) -> Self {
        self.overrides.set(role, None);
        self
    }

    /// Replaces the entire [`ThemeOverrides`] set.
    #[must_use]
    pub const fn with_overrides(mut self, overrides: ThemeOverrides) -> Self {
        self.overrides = overrides;
        self
    }

    /// Derives a complete, WCAG-verified [`ResolvedTheme`] from this specification.
    ///
    /// Pure and total: arbitrary or adversarial inputs (pure black on black, white on white,
    /// neon accents, mid-grey surfaces, `NaN`/`±inf`) always resolve to a valid 5-plane ladder
    /// meeting WCAG AA (`>= 4.5:1` text, `>= 3.0:1` non-text/interactive/plot/meter) in 8-bit sRGB.
    #[must_use]
    pub fn resolve(&self) -> ResolvedTheme {
        let ov = &self.overrides;

        // 1. Derive base ColorTokens using seed + accent overrides when present.
        let mut effective = self.base;
        if let Some(c) = ov.canvas {
            effective.seed = sanitize_color(c, 0.22);
        }
        if let Some(c) = ov.accent {
            effective.primary = sanitize_color(c, 0.72);
        }
        if let Some(c) = ov.secondary {
            effective.secondary = Some(sanitize_color(c, 0.72));
        }
        if let Some(c) = ov.tertiary {
            effective.tertiary = Some(sanitize_color(c, 0.72));
        }
        let base_ct = derive(&effective);
        let light = base_ct.light;

        let mut adapted_roles = 0_u32;
        let mut mark_adapted = |role: OverrideRole, wanted: Option<Color>, got: Color| {
            if let Some(w) = wanted {
                let clean = fit(sanitize_color(w, 0.5).with_alpha(1.0));
                if delta_e(clean, got) > ADAPTATION_EPSILON {
                    adapted_roles |= role.bit();
                }
            }
        };

        // 2. Resolve 5-rung tonal plane ladder with guaranteed monotonicity, >= 7.1:1 pole room,
        //    AND >= MIN_ELEVATION_STEP separation after exact 8-bit sRGB display quantization.
        let (lo, hi) = if light {
            (LIGHT_LADDER_LO, LIGHT_LADDER_HI)
        } else {
            (DARK_LADDER_LO, DARK_LADDER_HI)
        };
        let pole = Color::oklch(if light { 0.0 } else { 1.0 }, 0.0, effective.seed.0.h);

        let safe_plane_color = |src: Color, target_l: f32| -> Color {
            let l = target_l.clamp(lo, hi);
            let mut chroma = src.0.c.min(MAX_SURFACE_CHROMA);
            let mut cand = fit(Color::oklch(l, chroma, src.0.h));
            for _ in 0..8 {
                if srgb8_contrast_ratio(pole, cand) >= 7.1 && contrast_ratio(pole, cand) >= 7.1 {
                    return cand;
                }
                chroma *= 0.5;
                cand = fit(Color::oklch(l, chroma, src.0.h));
            }
            fit(Color::oklch(l, 0.0, src.0.h))
        };

        let has_plane_override = ov.well.is_some()
            || ov.canvas.is_some()
            || ov.surface.is_some()
            || ov.raised.is_some()
            || ov.overlay.is_some();

        let (mut planes, field) = if !has_plane_override && ov.field.is_none() {
            (
                [
                    base_ct.plane(Plane::Well),
                    base_ct.plane(Plane::Page),
                    base_ct.plane(Plane::Panel),
                    base_ct.plane(Plane::Raised),
                    base_ct.plane(Plane::Overlay),
                ],
                base_ct.field,
            )
        } else {
            let requested_planes = [
                ov.well.map_or(base_ct.plane(Plane::Well), |c| {
                    sanitize_color(c, base_ct.plane(Plane::Well).0.l)
                }),
                ov.canvas.map_or(base_ct.plane(Plane::Page), |c| {
                    sanitize_color(c, base_ct.plane(Plane::Page).0.l)
                }),
                ov.surface.map_or(base_ct.plane(Plane::Panel), |c| {
                    sanitize_color(c, base_ct.plane(Plane::Panel).0.l)
                }),
                ov.raised.map_or(base_ct.plane(Plane::Raised), |c| {
                    sanitize_color(c, base_ct.plane(Plane::Raised).0.l)
                }),
                ov.overlay.map_or(base_ct.plane(Plane::Overlay), |c| {
                    sanitize_color(c, base_ct.plane(Plane::Overlay).0.l)
                }),
            ];
            let raw_l = requested_planes.map(|c| c.0.l);
            let clamped_l = clamp_ladder_lightness(raw_l, SAFE_LADDER_STEP, lo, hi, light);
            let initial_planes = [
                safe_plane_color(requested_planes[0], clamped_l[0]),
                safe_plane_color(requested_planes[1], clamped_l[1]),
                safe_plane_color(requested_planes[2], clamped_l[2]),
                safe_plane_color(requested_planes[3], clamped_l[3]),
                safe_plane_color(requested_planes[4], clamped_l[4]),
            ];

            let raw_field = ov
                .field
                .map_or(base_ct.field, |c| sanitize_color(c, base_ct.field.0.l));
            let field = safe_plane_color(raw_field, raw_field.0.l);
            (initial_planes, field)
        };

        // Quantized 8-bit sRGB elevation-separation repair: near black (e.g. OKLCH 0.078 -> 0.110
        // rounding to RGB 2 -> 4), 8-bit rounding can collapse continuous >=0.032 steps below
        // MIN_ELEVATION_STEP (0.025). Nudge failing rungs minimally by 1 quantum until every
        // adjacent pair (including Palette::overlay() above Raised) passes post-quantization.
        let toward_ink = if light { -1.0_f32 } else { 1.0_f32 };
        let nudge_quantum = 0.004_f32;
        let pair_step = |a: Color, b: Color| (srgb8_lightness(b) - srgb8_lightness(a)) * toward_ink;
        let derived_overlay_of = |surf: Color, rsd: Color| {
            let raw = rsd.0.l - surf.0.l;
            let step = if raw > 0.005 {
                raw.clamp(0.025, 0.06)
            } else if raw < -0.005 {
                -(-raw).clamp(0.025, 0.06)
            } else {
                0.04
            };
            Color::oklcha((rsd.0.l + step).clamp(0.0, 1.0), rsd.0.c, rsd.0.h, rsd.0.a)
        };
        let needs_repair = (0..4).any(|i| pair_step(planes[i], planes[i + 1]) < MIN_ELEVATION_STEP)
            || pair_step(planes[3], derived_overlay_of(planes[2], planes[3])) < MIN_ELEVATION_STEP;
        if needs_repair {
            // Forward pass toward ink.
            for i in 1..5 {
                // Keep Surface -> Raised >= MIN_ELEVATION_STEP + 0.005 so Palette::overlay()'s
                // derived step stays safely above MIN_ELEVATION_STEP after 8-bit quantization.
                let target = if i == 3 {
                    MIN_ELEVATION_STEP + 0.005
                } else {
                    MIN_ELEVATION_STEP
                };
                for _ in 0..32 {
                    let ok = pair_step(planes[i - 1], planes[i]) >= target
                        && (i != 3
                            || pair_step(planes[3], derived_overlay_of(planes[2], planes[3]))
                                >= MIN_ELEVATION_STEP);
                    if ok {
                        break;
                    }
                    let next_l = (planes[i].0.l + nudge_quantum * toward_ink).clamp(lo, hi);
                    if (next_l - planes[i].0.l).abs() < 1e-6 {
                        break;
                    }
                    planes[i] = safe_plane_color(planes[i], next_l);
                }
            }
            // Backward pass away from ink if any upper rung hit the corridor boundary.
            for i in (0..4).rev() {
                let target = if i == 2 {
                    MIN_ELEVATION_STEP + 0.005
                } else {
                    MIN_ELEVATION_STEP
                };
                for _ in 0..32 {
                    let ok = pair_step(planes[i], planes[i + 1]) >= target
                        && (i != 2
                            || pair_step(planes[3], derived_overlay_of(planes[2], planes[3]))
                                >= MIN_ELEVATION_STEP);
                    if ok {
                        break;
                    }
                    let prev_l = (planes[i].0.l - nudge_quantum * toward_ink).clamp(lo, hi);
                    if (prev_l - planes[i].0.l).abs() < 1e-6 {
                        break;
                    }
                    planes[i] = safe_plane_color(planes[i], prev_l);
                }
            }
        }
        let [well, canvas, surface, raised, overlay] = planes;

        mark_adapted(OverrideRole::Well, ov.well, well);
        mark_adapted(OverrideRole::Canvas, ov.canvas, canvas);
        mark_adapted(OverrideRole::Surface, ov.surface, surface);
        mark_adapted(OverrideRole::Raised, ov.raised, raised);
        mark_adapted(OverrideRole::Overlay, ov.overlay, overlay);
        mark_adapted(OverrideRole::Field, ov.field, field);

        // Include BOTH explicit `overlay` AND `Palette::overlay()` in the grounds checked by every
        // contrast solver so both `ResolvedTheme` and `Palette::get(Tone::Overlay)` are AA-safe.
        let palette_overlay = {
            let tmp = Palette {
                canvas,
                surface,
                raised,
                field,
                well,
                ink: base_ct.ink,
                dim: base_ct.dim,
                accent: base_ct.accent(AccentScope::Primary).text,
                secondary: base_ct.accent(AccentScope::Secondary).text,
                on_accent: base_ct.accent(AccentScope::Primary).on,
                success: base_ct.accent(AccentScope::Positive).text,
                warning: base_ct.accent(AccentScope::Warn).text,
                danger: base_ct.accent(AccentScope::Danger).text,
                hairline: base_ct.hairline,
            };
            tmp.overlay()
        };
        let grounds = [
            well,
            canvas,
            surface,
            raised,
            overlay,
            palette_overlay,
            field,
        ];

        // 3. Text hierarchy (ink & dim >= 4.5:1 on every plane; muted >= 3.0:1 on every plane).
        let ink = ensure_contrast(ov.ink.unwrap_or(base_ct.ink), &grounds, AA_TEXT);
        let dim_source = if self.high_contrast && ov.dim.is_none() {
            ink
        } else {
            ov.dim.unwrap_or(base_ct.dim)
        };
        let dim = ensure_contrast(dim_source, &grounds, AA_TEXT);
        let default_muted = ensure_contrast(dim.mix(surface, 0.25), &grounds, NON_TEXT);
        let muted = if self.high_contrast && ov.muted.is_none() {
            dim
        } else {
            ensure_contrast(ov.muted.unwrap_or(default_muted), &grounds, NON_TEXT)
        };
        let disabled_ink = ink.with_alpha(0.42);
        mark_adapted(OverrideRole::Ink, ov.ink, ink);
        mark_adapted(OverrideRole::Dim, ov.dim, dim);
        mark_adapted(OverrideRole::Muted, ov.muted, muted);

        // 4. Borders (edge >= 3.0:1; hairline subtle unless high-contrast mode is active).
        let edge_src = ov.edge.unwrap_or(if self.high_contrast {
            dim
        } else {
            base_ct.edge
        });
        let edge = ensure_contrast(edge_src, &grounds, NON_TEXT);
        mark_adapted(OverrideRole::Edge, ov.edge, edge);

        let hairline = if self.high_contrast {
            edge
        } else if let Some(h) = ov.hairline {
            let clean = sanitize_color(h, if light { 0.3 } else { 0.8 });
            if clean.0.a < 0.99 {
                clean
            } else {
                fit(clean).with_alpha(0.22)
            }
        } else {
            ink.with_alpha(0.14)
        };

        // 5. Accents & semantic statuses (fill >= 3.0:1, text >= 4.5:1, on_fill/on_text >= 4.5:1).
        let solve_accent = |scope: AccentScope, override_color: Option<Color>| -> ResolvedAccent {
            let base_acc = base_ct.accent(scope);
            let fill = ensure_contrast(override_color.unwrap_or(base_acc.fill), &grounds, NON_TEXT);
            let text = ensure_contrast(override_color.unwrap_or(base_acc.text), &grounds, AA_TEXT);
            ResolvedAccent {
                fill,
                text,
                on_fill: ensure_ink_on(fill),
                on_text: ensure_ink_on(text),
            }
        };
        let accent = solve_accent(AccentScope::Primary, ov.accent);
        let secondary = solve_accent(AccentScope::Secondary, ov.secondary);
        let tertiary = solve_accent(AccentScope::Tertiary, ov.tertiary);
        let modulation = solve_accent(AccentScope::Modulation, ov.modulation);
        let success = solve_accent(AccentScope::Positive, ov.success);
        let warning = solve_accent(AccentScope::Warn, ov.warning);
        let danger = solve_accent(AccentScope::Danger, ov.danger);
        let info = solve_accent(AccentScope::Info, ov.info);

        mark_adapted(OverrideRole::Accent, ov.accent, accent.text);
        mark_adapted(OverrideRole::Secondary, ov.secondary, secondary.text);
        mark_adapted(OverrideRole::Tertiary, ov.tertiary, tertiary.text);
        mark_adapted(OverrideRole::Modulation, ov.modulation, modulation.text);
        mark_adapted(OverrideRole::Success, ov.success, success.text);
        mark_adapted(OverrideRole::Warning, ov.warning, warning.text);
        mark_adapted(OverrideRole::Danger, ov.danger, danger.text);
        mark_adapted(OverrideRole::Info, ov.info, info.text);

        // 6. Focus ring & selection.
        let focus_ring = ensure_contrast(ov.focus_ring.unwrap_or(accent.fill), &grounds, NON_TEXT);
        mark_adapted(OverrideRole::FocusRing, ov.focus_ring, focus_ring);

        let selection_seed = ov
            .selection
            .unwrap_or_else(|| surface.mix(accent.fill, 0.24));
        let selection_fill = fit(sanitize_color(selection_seed, surface.0.l).with_alpha(1.0));
        let selection_ink = ensure_contrast(ink, &[selection_fill], AA_TEXT);
        let selection_border = ensure_contrast(
            ov.selection.unwrap_or(accent.fill),
            &[canvas, surface, raised],
            NON_TEXT,
        );
        mark_adapted(OverrideRole::Selection, ov.selection, selection_fill);

        // 7. Plots, curves & meters.
        let well_ground = [well];
        let meter_grounds = [well, surface];
        let plot_grid = ov.plot_grid.map_or_else(
            || ink.with_alpha(0.12),
            |c| {
                let clean = sanitize_color(c, ink.0.l);
                if clean.0.a < 0.99 {
                    clean
                } else {
                    fit(clean).with_alpha(0.24)
                }
            },
        );
        let plot_axis = ensure_contrast(dim, &well_ground, NON_TEXT);
        let plot_trace =
            ensure_contrast(ov.plot_trace.unwrap_or(accent.fill), &well_ground, NON_TEXT);
        let plot_trace_secondary = ensure_contrast(
            ov.plot_trace_secondary.unwrap_or(secondary.fill),
            &well_ground,
            NON_TEXT,
        );
        let meter_ok = ensure_contrast(
            ov.meter_ok.unwrap_or(success.fill),
            &meter_grounds,
            NON_TEXT,
        );
        let meter_warn = ensure_contrast(
            ov.meter_warn.unwrap_or(warning.fill),
            &meter_grounds,
            NON_TEXT,
        );
        let meter_peak = ensure_contrast(
            ov.meter_peak.unwrap_or(danger.fill),
            &meter_grounds,
            NON_TEXT,
        );

        mark_adapted(OverrideRole::PlotTrace, ov.plot_trace, plot_trace);
        mark_adapted(
            OverrideRole::PlotTraceSecondary,
            ov.plot_trace_secondary,
            plot_trace_secondary,
        );
        mark_adapted(OverrideRole::MeterOk, ov.meter_ok, meter_ok);
        mark_adapted(OverrideRole::MeterWarn, ov.meter_warn, meter_warn);
        mark_adapted(OverrideRole::MeterPeak, ov.meter_peak, meter_peak);

        let palette = Palette {
            canvas,
            surface,
            raised,
            field,
            well,
            ink,
            dim,
            accent: accent.text,
            secondary: secondary.text,
            on_accent: accent.on_text,
            success: success.text,
            warning: warning.text,
            danger: danger.text,
            hairline,
        };

        ResolvedTheme {
            light,
            high_contrast: self.high_contrast,
            palette,
            overlay,
            edge,
            muted,
            disabled_ink,
            accent,
            secondary,
            tertiary,
            modulation,
            success,
            warning,
            danger,
            info,
            focus_ring,
            selection_fill,
            selection_ink,
            selection_border,
            plot: PlotPalette {
                bg: well,
                grid: plot_grid,
                axis: plot_axis,
                trace: plot_trace,
                trace_secondary: plot_trace_secondary,
                fill_top: plot_trace.with_alpha(0.24),
                fill_bottom: plot_trace.with_alpha(0.02),
                meter_ok,
                meter_warn,
                meter_peak,
            },
            adapted_roles,
        }
    }
}

/// Resolved, WCAG-verified colours for one accent or semantic status scope.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedAccent {
    /// Non-text strokes, indicators, and fills (`>= 3.0:1` on every plane).
    pub fill: Color,
    /// Accent-coloured text (`>= 4.5:1` on every plane).
    pub text: Color,
    /// Foreground ink over [`Self::fill`] (`>= 4.5:1`).
    pub on_fill: Color,
    /// Foreground ink over [`Self::text`] (`>= 4.5:1`).
    pub on_text: Color,
}

/// Cohesive, WCAG-verified colours for plots, waveforms, curves, and meters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotPalette {
    /// Recessed plot ground (`Tone::Well`).
    pub bg: Color,
    /// Subtle structural grid lines over [`Self::bg`].
    pub grid: Color,
    /// Legible axis baselines, zero-lines, and ticks (`>= 3.0:1` on [`Self::bg`]).
    pub axis: Color,
    /// Primary curve / waveform / spectrum stroke (`>= 3.0:1` on [`Self::bg`]).
    pub trace: Color,
    /// Secondary comparison / dry / opposing polarity trace (`>= 3.0:1` on [`Self::bg`]).
    pub trace_secondary: Color,
    /// Top translucent gradient stop beneath [`Self::trace`].
    pub fill_top: Color,
    /// Bottom translucent gradient stop beneath [`Self::trace`].
    pub fill_bottom: Color,
    /// Nominal level-meter fill (`>= 3.0:1` on [`Self::bg`] and surface).
    pub meter_ok: Color,
    /// Warm / approaching-headroom meter fill (`>= 3.0:1` on [`Self::bg`] and surface).
    pub meter_warn: Color,
    /// Peak / clipping meter fill (`>= 3.0:1` on [`Self::bg`] and surface).
    pub meter_peak: Color,
}

/// Machine-checked WCAG audit failure returned by [`Palette::audit_wcag`] or
/// [`ResolvedTheme::audit_wcag`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WcagViolation {
    /// Adjacent tonal planes failed monotonicity or minimum perceptual step.
    Elevation(ElevationViolation),
    /// A foreground/background pair fell below its required WCAG 8-bit sRGB contrast ratio.
    Contrast {
        role: &'static str,
        ground: &'static str,
        ratio: f64,
        required: f64,
    },
}

impl fmt::Display for WcagViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Elevation(v) => write!(f, "{v}"),
            Self::Contrast {
                role,
                ground,
                ratio,
                required,
            } => write!(
                f,
                "WCAG contrast failure: {role} on {ground} is {ratio:.2}:1 (required >= {required:.1}:1)"
            ),
        }
    }
}

impl std::error::Error for WcagViolation {}

/// Complete, WCAG-verified resolved colour tokens covering every visual role (planes, borders,
/// typography hierarchy, accents, modulation, semantic statuses, focus, selection, plots, meters).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedTheme {
    pub light: bool,
    pub high_contrast: bool,
    pub palette: Palette,
    pub overlay: Color,
    pub edge: Color,
    pub muted: Color,
    pub disabled_ink: Color,
    pub accent: ResolvedAccent,
    pub secondary: ResolvedAccent,
    pub tertiary: ResolvedAccent,
    pub modulation: ResolvedAccent,
    pub success: ResolvedAccent,
    pub warning: ResolvedAccent,
    pub danger: ResolvedAccent,
    pub info: ResolvedAccent,
    pub focus_ring: Color,
    pub selection_fill: Color,
    pub selection_ink: Color,
    pub selection_border: Color,
    pub plot: PlotPalette,
    /// Bitmask of [`OverrideRole`] bits that were automatically adjusted to preserve WCAG contrast
    /// or elevation monotonicity.
    pub adapted_roles: u32,
}

impl ResolvedTheme {
    /// Returns whether any user-supplied override had to be adapted for WCAG legibility.
    #[must_use]
    pub const fn any_adapted(&self) -> bool {
        self.adapted_roles != 0
    }

    /// Returns whether `role`'s user override was contrast-adapted during resolution.
    #[must_use]
    pub const fn was_adapted(&self, role: OverrideRole) -> bool {
        (self.adapted_roles & role.bit()) != 0
    }

    /// Reads the resolved colour for any [`OverrideRole`].
    #[must_use]
    pub const fn role_color(&self, role: OverrideRole) -> Color {
        match role {
            OverrideRole::Canvas => self.palette.canvas,
            OverrideRole::Surface => self.palette.surface,
            OverrideRole::Raised => self.palette.raised,
            OverrideRole::Field => self.palette.field,
            OverrideRole::Well => self.palette.well,
            OverrideRole::Overlay => self.overlay,
            OverrideRole::Hairline => self.palette.hairline,
            OverrideRole::Edge => self.edge,
            OverrideRole::Ink => self.palette.ink,
            OverrideRole::Dim => self.palette.dim,
            OverrideRole::Muted => self.muted,
            OverrideRole::Accent => self.accent.text,
            OverrideRole::Secondary => self.secondary.text,
            OverrideRole::Tertiary => self.tertiary.text,
            OverrideRole::Modulation => self.modulation.text,
            OverrideRole::Success => self.success.text,
            OverrideRole::Warning => self.warning.text,
            OverrideRole::Danger => self.danger.text,
            OverrideRole::Info => self.info.text,
            OverrideRole::FocusRing => self.focus_ring,
            OverrideRole::Selection => self.selection_fill,
            OverrideRole::PlotGrid => self.plot.grid,
            OverrideRole::PlotTrace => self.plot.trace,
            OverrideRole::PlotTraceSecondary => self.plot.trace_secondary,
            OverrideRole::MeterOk => self.plot.meter_ok,
            OverrideRole::MeterWarn => self.plot.meter_warn,
            OverrideRole::MeterPeak => self.plot.meter_peak,
        }
    }

    /// Applies this resolved theme to `t`, updating `t.color`, high-contrast borders, and the
    /// attached full [`ResolvedTheme`] so all 27 roles survive end-to-end on `t`.
    pub fn apply_to(&self, t: &mut Tokens) {
        let mut stored = *self;
        if self.high_contrast {
            stored.palette.hairline = self.edge;
        }
        t.color = stored.palette;
        if self.high_contrast {
            let c = &mut t.chrome;
            for s in [
                &mut c.button,
                &mut c.field,
                &mut c.panel,
                &mut c.popup,
                &mut c.toggle,
            ] {
                (s.border, s.border_width) = (Some(Tone::Hairline), t.stroke.hairline);
            }
        }
        t.chrome.resolved_theme = Some(stored);
    }

    /// Derives emitter [`ColorTokens`] matching this resolved theme (including high-contrast mode).
    #[must_use]
    pub fn color_tokens(&self) -> ColorTokens {
        let mut spec =
            ThemeSpec::from_ground(self.palette.canvas, self.palette.surface, self.accent.text);
        spec.secondary = Some(self.secondary.text);
        spec.tertiary = Some(self.tertiary.text);
        let ct = derive(&spec);
        if self.high_contrast {
            ct.high_contrast()
        } else {
            ct
        }
    }

    /// Exhaustively audits every text (`>= 4.5:1`), large/muted/interactive/focus/border/plot/meter
    /// (`>= 3.0:1`), and elevation-ladder invariant in exact 8-bit sRGB.
    ///
    /// # Errors
    /// Returns the first [`WcagViolation`] detected.
    pub fn audit_wcag(&self) -> Result<(), WcagViolation> {
        self.palette.audit_wcag()?;

        // Check explicit 5-plane ladder including `self.overlay` after 8-bit sRGB quantization.
        let ladder = [
            (Tone::Well, self.palette.well),
            (Tone::Canvas, self.palette.canvas),
            (Tone::Surface, self.palette.surface),
            (Tone::Raised, self.palette.raised),
            (Tone::Overlay, self.overlay),
        ];
        let toward_ink = if self.light { -1.0 } else { 1.0 };
        for pair in ladder.windows(2) {
            let (lower, lower_c) = pair[0];
            let (upper, upper_c) = pair[1];
            let (lower_l, upper_l) = (srgb8_lightness(lower_c), srgb8_lightness(upper_c));
            let step = (upper_l - lower_l) * toward_ink;
            if !step.is_finite() || step < MIN_ELEVATION_STEP {
                return Err(WcagViolation::Elevation(ElevationViolation {
                    lower,
                    upper,
                    lower_l,
                    upper_l,
                    min_step: MIN_ELEVATION_STEP,
                }));
            }
        }

        let grounds = [
            ("well", self.palette.well),
            ("canvas", self.palette.canvas),
            ("surface", self.palette.surface),
            ("raised", self.palette.raised),
            ("overlay", self.overlay),
            ("palette_overlay", self.palette.overlay()),
            ("field", self.palette.field),
        ];

        let check_all =
            |role: &'static str, fg: Color, required: f64| -> Result<(), WcagViolation> {
                for &(ground, bg) in &grounds {
                    let ratio = srgb8_contrast_ratio(fg, bg);
                    if ratio < required {
                        return Err(WcagViolation::Contrast {
                            role,
                            ground,
                            ratio,
                            required,
                        });
                    }
                }
                Ok(())
            };

        check_all("ink", self.palette.ink, 4.5)?;
        check_all("dim", self.palette.dim, 4.5)?;
        check_all("muted", self.muted, 3.0)?;
        check_all("edge", self.edge, 3.0)?;
        check_all("focus_ring", self.focus_ring, 3.0)?;

        for (name, acc) in [
            ("accent", self.accent),
            ("secondary", self.secondary),
            ("tertiary", self.tertiary),
            ("modulation", self.modulation),
            ("success", self.success),
            ("warning", self.warning),
            ("danger", self.danger),
            ("info", self.info),
        ] {
            check_all(name, acc.text, 4.5)?;
            check_all(name, acc.fill, 3.0)?;
            let on_fill = srgb8_contrast_ratio(acc.on_fill, acc.fill);
            if on_fill < 4.5 {
                return Err(WcagViolation::Contrast {
                    role: name,
                    ground: "accent_fill",
                    ratio: on_fill,
                    required: 4.5,
                });
            }
            let on_text = srgb8_contrast_ratio(acc.on_text, acc.text);
            if on_text < 4.5 {
                return Err(WcagViolation::Contrast {
                    role: name,
                    ground: "accent_text",
                    ratio: on_text,
                    required: 4.5,
                });
            }
        }

        let sel_ratio = srgb8_contrast_ratio(self.selection_ink, self.selection_fill);
        if sel_ratio < 4.5 {
            return Err(WcagViolation::Contrast {
                role: "selection_ink",
                ground: "selection_fill",
                ratio: sel_ratio,
                required: 4.5,
            });
        }
        for &(ground, bg) in &[
            ("canvas", self.palette.canvas),
            ("surface", self.palette.surface),
            ("raised", self.palette.raised),
        ] {
            let ratio = srgb8_contrast_ratio(self.selection_border, bg);
            if ratio < 3.0 {
                return Err(WcagViolation::Contrast {
                    role: "selection_border",
                    ground,
                    ratio,
                    required: 3.0,
                });
            }
        }

        for (role, fg) in [
            ("plot_axis", self.plot.axis),
            ("plot_trace", self.plot.trace),
            ("plot_trace_secondary", self.plot.trace_secondary),
            ("meter_ok", self.plot.meter_ok),
            ("meter_warn", self.plot.meter_warn),
            ("meter_peak", self.plot.meter_peak),
        ] {
            let ratio = srgb8_contrast_ratio(fg, self.plot.bg);
            if ratio < 3.0 {
                return Err(WcagViolation::Contrast {
                    role,
                    ground: "plot_bg",
                    ratio,
                    required: 3.0,
                });
            }
        }
        for (role, fg) in [
            ("meter_ok", self.plot.meter_ok),
            ("meter_warn", self.plot.meter_warn),
            ("meter_peak", self.plot.meter_peak),
        ] {
            let ratio = srgb8_contrast_ratio(fg, self.palette.surface);
            if ratio < 3.0 {
                return Err(WcagViolation::Contrast {
                    role,
                    ground: "surface",
                    ratio,
                    required: 3.0,
                });
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_spec_secondary_round_trips_through_tokens_and_color_tokens() {
        let seed = Color::oklch(0.24, 0.01, 250.0);
        let primary = Color::oklch(0.72, 0.16, 230.0);
        let custom_secondary = Color::oklch(0.74, 0.18, 35.0);
        let spec = ThemeSpec {
            secondary: Some(custom_secondary),
            ..ThemeSpec::new(seed, primary)
        };
        let default_spec = ThemeSpec::new(seed, primary);

        let expected = derive(&spec).accent(AccentScope::Secondary).text;
        let default_secondary = derive(&default_spec).accent(AccentScope::Secondary).text;
        assert!(
            delta_e(expected, default_secondary) > 0.05,
            "test fixture must pick a custom secondary distinct from the hue-rotated default"
        );

        let t = Tokens::from_spec(&spec);
        assert_eq!(t.tone(Tone::Secondary), expected);
        assert_eq!(t.color.secondary, expected);

        let round_tripped = t.color_tokens().accent(AccentScope::Secondary).text;
        assert!(
            delta_e(round_tripped, expected) < 0.02,
            "Tokens::color_tokens() must preserve secondary accent (got {round_tripped:?}, expected {expected:?})"
        );
        assert!(
            delta_e(round_tripped, default_secondary) > 0.05,
            "Tokens::color_tokens() must not drop secondary back to default"
        );
    }

    #[test]
    fn all_builtin_presets_and_families_pass_wcag_audit_across_contrast_range() {
        for preset in ThemePreset::ALL {
            for contrast in [0.75_f32, 0.85, 1.0, 1.2, 1.45] {
                for high_contrast in [false, true] {
                    let spec = ColorThemeSpec::from_preset(preset)
                        .with_contrast(contrast)
                        .with_high_contrast(high_contrast);
                    let resolved = spec.resolve();
                    assert!(
                        resolved.audit_wcag().is_ok(),
                        "preset {preset:?} contrast={contrast} hc={high_contrast} failed: {:?}",
                        resolved.audit_wcag()
                    );
                    assert_eq!(resolved.high_contrast, high_contrast);
                    if high_contrast {
                        let mut t = Tokens::studio();
                        resolved.apply_to(&mut t);
                        assert!(
                            t.edged(),
                            "high contrast preset {preset:?} must produce edged tokens"
                        );
                    }
                }
            }
        }

        for look in [
            Look::StudioDark,
            Look::AnalogWarm,
            Look::IceLab,
            Look::HighContrast,
            Look::PaperLight,
        ] {
            let p = Palette::from_look(look);
            assert!(
                p.audit_wcag().is_ok(),
                "Look::{look:?} failed audit: {:?}",
                p.audit_wcag()
            );
        }

        for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
            let t = Tokens::for_family(family);
            assert!(
                t.color.audit_wcag().is_ok(),
                "Family::{family:?} failed audit: {:?}",
                t.color.audit_wcag()
            );
        }
    }

    #[test]
    fn exhaustive_adversarial_overrides_preserve_wcag_with_zero_violations() {
        let adversarial = [
            ("pure_white", Color::from_rgb8(255, 255, 255)),
            ("pure_black", Color::from_rgb8(0, 0, 0)),
            ("mid_grey", Color::from_rgb8(128, 128, 128)),
            ("low_grey", Color::from_rgb8(96, 96, 96)),
            ("neon_yellow", Color::from_rgb8(255, 255, 0)),
            ("neon_cyan", Color::from_rgb8(0, 255, 255)),
            ("neon_magenta", Color::from_rgb8(255, 0, 255)),
            ("pure_red", Color::from_rgb8(255, 0, 0)),
            ("pure_green", Color::from_rgb8(0, 255, 0)),
            ("pure_blue", Color::from_rgb8(0, 0, 255)),
            (
                "hostile_nan_inf",
                Color::oklcha(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN),
            ),
        ];

        // 1. Apply EVERY adversarial colour to ALL 27 override roles simultaneously across every
        //    built-in preset (both Dark & Light polarities, normal & High Contrast).
        for preset in ThemePreset::ALL {
            for (name, bad_color) in adversarial {
                let mut overrides = ThemeOverrides::EMPTY;
                for role in OverrideRole::ALL {
                    overrides.set(role, Some(bad_color));
                }
                for hc in [false, true] {
                    let spec = ColorThemeSpec::from_preset(preset)
                        .with_high_contrast(hc)
                        .with_overrides(overrides);
                    let resolved = spec.resolve();
                    assert!(
                        resolved.audit_wcag().is_ok(),
                        "all-roles adversarial {name} on {preset:?} (hc={hc}) failed: {:?}",
                        resolved.audit_wcag()
                    );
                }
            }
        }

        // 2. Explicit classic traps: white accent on white surface, black accent on black surface,
        //    inverted plane ladder, neon yellow text on light paper.
        let white = Color::from_rgb8(255, 255, 255);
        let black = Color::from_rgb8(0, 0, 0);
        let yellow = Color::from_rgb8(255, 255, 0);
        let grey = Color::from_rgb8(118, 118, 118);

        let traps = [
            (
                "white_on_white",
                ColorThemeSpec::new(ThemeSpec::new(white, white))
                    .with_override(OverrideRole::Surface, white)
                    .with_override(OverrideRole::Ink, white)
                    .with_override(OverrideRole::Dim, white)
                    .with_override(OverrideRole::FocusRing, white),
            ),
            (
                "black_on_black",
                ColorThemeSpec::new(ThemeSpec::new(black, black))
                    .with_override(OverrideRole::Surface, black)
                    .with_override(OverrideRole::Well, black)
                    .with_override(OverrideRole::Ink, black)
                    .with_override(OverrideRole::FocusRing, black),
            ),
            (
                "neon_yellow_on_light",
                ColorThemeSpec::from_preset(ThemePreset::PaperLight)
                    .with_override(OverrideRole::Accent, yellow)
                    .with_override(OverrideRole::Ink, yellow)
                    .with_override(OverrideRole::PlotTrace, yellow)
                    .with_override(OverrideRole::MeterWarn, yellow),
            ),
            (
                "inverted_dark_ladder",
                ColorThemeSpec::from_preset(ThemePreset::StudioDark)
                    .with_override(OverrideRole::Well, white)
                    .with_override(OverrideRole::Canvas, Color::from_rgb8(200, 200, 200))
                    .with_override(OverrideRole::Surface, grey)
                    .with_override(OverrideRole::Raised, Color::from_rgb8(40, 40, 40))
                    .with_override(OverrideRole::Overlay, black),
            ),
            (
                "inverted_light_ladder",
                ColorThemeSpec::from_preset(ThemePreset::PaperLight)
                    .with_override(OverrideRole::Well, black)
                    .with_override(OverrideRole::Canvas, Color::from_rgb8(40, 40, 40))
                    .with_override(OverrideRole::Surface, grey)
                    .with_override(OverrideRole::Raised, Color::from_rgb8(220, 220, 220))
                    .with_override(OverrideRole::Overlay, white),
            ),
            (
                "low_contrast_grey_everywhere",
                ColorThemeSpec::new(ThemeSpec {
                    contrast: f32::NAN,
                    ..ThemeSpec::new(grey, grey)
                })
                .with_override(OverrideRole::Ink, grey)
                .with_override(OverrideRole::Dim, grey)
                .with_override(OverrideRole::Muted, grey)
                .with_override(OverrideRole::Edge, grey),
            ),
        ];

        for (label, spec) in traps {
            let resolved = spec.resolve();
            assert!(
                resolved.audit_wcag().is_ok(),
                "trap {label} failed WCAG audit: {:?}",
                resolved.audit_wcag()
            );
            assert!(
                resolved.any_adapted(),
                "trap {label} should report adaptation when extreme overrides are clamped"
            );
        }
    }

    #[test]
    fn palette_repaired_wcag_rescues_degenerate_palettes() {
        for flat in [
            Color::from_rgb8(0, 0, 0),
            Color::from_rgb8(255, 255, 255),
            Color::from_rgb8(128, 128, 128),
            Color::from_rgb8(255, 255, 0),
        ] {
            let broken = Palette {
                canvas: flat,
                surface: flat,
                raised: flat,
                field: flat,
                well: flat,
                ink: flat,
                dim: flat,
                accent: flat,
                secondary: flat,
                on_accent: flat,
                success: flat,
                warning: flat,
                danger: flat,
                hairline: flat,
            };
            let repaired = broken.repaired_wcag();
            assert!(
                repaired.audit_wcag().is_ok(),
                "repaired palette for {flat:?} failed WCAG audit: {:?}",
                repaired.audit_wcag()
            );
        }
    }

    #[test]
    fn override_role_keys_round_trip_and_never_collide_with_core_keys() {
        let reserved = [
            "Background",
            "Accent",
            "Second accent",
            "Third accent",
            "Contrast",
            "High contrast",
            "Preset",
        ];
        let mut seen = std::collections::HashSet::new();
        for role in OverrideRole::ALL {
            let key = role.key();
            assert!(
                !reserved.iter().any(|r| r.eq_ignore_ascii_case(key)),
                "role {role:?} key {key:?} collides with reserved core key"
            );
            assert!(
                seen.insert(key.to_ascii_lowercase()),
                "duplicate OverrideRole key {key:?}"
            );
            assert_eq!(OverrideRole::from_key(key), Some(role));
        }
        assert_eq!(OverrideRole::ALL.len(), 27);
    }

    #[test]
    fn preset_ids_round_trip() {
        for preset in ThemePreset::ALL {
            assert_eq!(ThemePreset::from_id(preset.id()), Some(preset));
            assert_eq!(ThemePreset::from_id(preset.label()), Some(preset));
        }
    }

    #[test]
    fn tok1_all_27_override_roles_preserve_end_to_end_on_tokens() {
        let base_spec = ColorThemeSpec::from_preset(ThemePreset::StudioDark);
        let base_tokens = Tokens::from_color_theme(&base_spec);

        for role in OverrideRole::ALL {
            // Choose a distinct hue/lightness guaranteed to differ from StudioDark's default.
            let candidate = match role {
                OverrideRole::Well => Color::oklch(0.14, 0.04, 150.0),
                OverrideRole::Canvas => Color::oklch(0.18, 0.04, 150.0),
                OverrideRole::Surface => Color::oklch(0.24, 0.04, 30.0),
                OverrideRole::Raised => Color::oklch(0.30, 0.04, 30.0),
                OverrideRole::Field => Color::oklch(0.26, 0.05, 190.0),
                OverrideRole::Overlay => Color::oklch(0.36, 0.05, 310.0),
                OverrideRole::Hairline => Color::oklcha(0.85, 0.10, 45.0, 0.30),
                OverrideRole::Edge => Color::oklch(0.75, 0.14, 140.0),
                OverrideRole::Ink => Color::oklch(0.95, 0.06, 95.0),
                OverrideRole::Dim => Color::oklch(0.82, 0.10, 175.0),
                OverrideRole::Muted => Color::oklch(0.70, 0.11, 320.0),
                OverrideRole::Accent => Color::oklch(0.78, 0.16, 40.0),
                OverrideRole::Secondary => Color::oklch(0.80, 0.16, 130.0),
                OverrideRole::Tertiary => Color::oklch(0.76, 0.17, 350.0),
                OverrideRole::Modulation => Color::oklch(0.82, 0.15, 195.0),
                OverrideRole::Success => Color::oklch(0.80, 0.16, 125.0),
                OverrideRole::Warning => Color::oklch(0.84, 0.16, 55.0),
                OverrideRole::Danger => Color::oklch(0.74, 0.18, 355.0),
                OverrideRole::Info => Color::oklch(0.80, 0.15, 290.0),
                OverrideRole::FocusRing => Color::oklch(0.84, 0.17, 90.0),
                OverrideRole::Selection => Color::oklch(0.42, 0.14, 320.0),
                OverrideRole::PlotGrid => Color::oklcha(0.80, 0.12, 160.0, 0.32),
                OverrideRole::PlotTrace => Color::oklch(0.82, 0.17, 30.0),
                OverrideRole::PlotTraceSecondary => Color::oklch(0.80, 0.16, 305.0),
                OverrideRole::MeterOk => Color::oklch(0.80, 0.15, 185.0),
                OverrideRole::MeterWarn => Color::oklch(0.83, 0.16, 50.0),
                OverrideRole::MeterPeak => Color::oklch(0.75, 0.18, 330.0),
            };
            let spec = base_spec.with_override(role, candidate);
            let resolved = spec.resolve();
            assert!(
                resolved.audit_wcag().is_ok(),
                "override {role:?} must pass WCAG audit: {:?}",
                resolved.audit_wcag()
            );

            let mut applied = Tokens::studio();
            applied.apply_color_theme(&spec);
            assert_eq!(
                applied.role_color(role),
                resolved.role_color(role),
                "Tokens::role_color({role:?}) must match ResolvedTheme"
            );
            assert_ne!(
                applied.role_color(role),
                base_tokens.role_color(role),
                "override {role:?} must visibly change applied Tokens output"
            );
        }

        // Verify direct typed accessors on Tokens reflect non-Palette overrides end-to-end.
        let rich = base_spec
            .with_override(OverrideRole::Overlay, Color::oklch(0.36, 0.05, 310.0))
            .with_override(OverrideRole::Edge, Color::oklch(0.76, 0.14, 140.0))
            .with_override(OverrideRole::FocusRing, Color::oklch(0.84, 0.17, 90.0))
            .with_override(OverrideRole::Selection, Color::oklch(0.40, 0.14, 320.0))
            .with_override(OverrideRole::Muted, Color::oklch(0.72, 0.11, 320.0))
            .with_override(OverrideRole::Modulation, Color::oklch(0.82, 0.15, 195.0))
            .with_override(OverrideRole::Tertiary, Color::oklch(0.78, 0.16, 350.0))
            .with_override(OverrideRole::Info, Color::oklch(0.80, 0.15, 290.0))
            .with_override(OverrideRole::PlotTrace, Color::oklch(0.82, 0.17, 30.0))
            .with_override(OverrideRole::MeterPeak, Color::oklch(0.75, 0.18, 330.0));
        let resolved = rich.resolve();
        let applied = Tokens::from_color_theme(&rich);
        assert_eq!(applied.tone(Tone::Overlay), resolved.overlay);
        assert_eq!(applied.overlay_color(), resolved.overlay);
        assert_eq!(applied.edge_color(), resolved.edge);
        assert_eq!(applied.focus_color(), resolved.focus_ring);
        assert_eq!(
            applied.selection_colors(),
            (
                resolved.selection_fill,
                resolved.selection_ink,
                resolved.selection_border
            )
        );
        assert_eq!(applied.muted_color(), resolved.muted);
        assert_eq!(applied.modulation_color(), resolved.modulation.text);
        assert_eq!(applied.tertiary_color(), resolved.tertiary.text);
        assert_eq!(applied.info_color(), resolved.info.text);
        assert_eq!(applied.plot_colors(), resolved.plot);
        assert_eq!(applied.resolved_theme(), resolved);
    }

    #[test]
    fn wcag2_quantized_srgb8_dark_neutral_elevation_is_audited_and_repaired() {
        // Unrepaired dark neutral 0.078 -> 0.110 rounds to RGB 2 -> 4 (quantized delta ~0.0220 < 0.025).
        let mut raw = Palette::from_look(Look::StudioDark);
        raw.well = Color::oklch(0.078, 0.0, 0.0);
        raw.canvas = Color::oklch(0.110, 0.0, 0.0);
        let quantized_gap = srgb8_lightness(raw.canvas) - srgb8_lightness(raw.well);
        assert!(
            quantized_gap < MIN_ELEVATION_STEP,
            "fixture must reproduce RGB 2->4 collapse (< 0.025), got {quantized_gap}"
        );
        assert!(
            raw.validate_elevation().is_err(),
            "validate_elevation must reject quantized sRGB8 separation < 0.025"
        );
        assert!(
            raw.audit_wcag().is_err(),
            "audit_wcag must reject quantized sRGB8 separation < 0.025"
        );

        // Resolving through ColorThemeSpec repairs the quantized 8-bit ladder above MIN_ELEVATION_STEP.
        let spec = ColorThemeSpec::new(ThemeSpec {
            contrast: 0.75,
            ..ThemeSpec::new(
                Color::oklch(0.110, 0.0, 0.0),
                Color::oklch(0.75, 0.14, 230.0),
            )
        })
        .with_override(OverrideRole::Well, Color::oklch(0.078, 0.0, 0.0))
        .with_override(OverrideRole::Canvas, Color::oklch(0.110, 0.0, 0.0));
        let resolved = spec.resolve();
        assert!(
            resolved.audit_wcag().is_ok(),
            "repaired dark-neutral ladder must pass quantized WCAG audit: {:?}",
            resolved.audit_wcag()
        );
        let repaired_gap =
            srgb8_lightness(resolved.palette.canvas) - srgb8_lightness(resolved.palette.well);
        assert!(
            repaired_gap >= MIN_ELEVATION_STEP,
            "repaired quantized Well->Canvas gap must be >= {MIN_ELEVATION_STEP}, got {repaired_gap}"
        );
    }

    #[test]
    fn wcag3_try_ensure_contrast_distinguishes_feasible_vs_infeasible_multi_ground() {
        let black = Color::from_rgb8(0, 0, 0);
        let white = Color::from_rgb8(255, 255, 255);

        // 1. Single-ground AA is ALWAYS mathematically feasible (sqrt(21) ~= 4.58:1).
        for v in (0..=255_u8).step_by(5) {
            let bg = Color::from_rgb8(v, v, v);
            let ok = try_ensure_contrast(Color::from_rgb8(120, 130, 140), &[bg], AA_TEXT)
                .expect("single ground AA must always succeed");
            assert!(
                srgb8_contrast_ratio(ok, bg) >= 4.5,
                "single ground rgb({v}) contrast fell below 4.5"
            );
        }

        // 2. [black, white] at 4.5:1 IS feasible via mid-grey (~4.58:1 on both!).
        let mid = try_ensure_contrast(white, &[black, white], AA_TEXT)
            .expect("[black, white] at 4.5:1 is feasible via mid-grey");
        assert!(srgb8_contrast_ratio(mid, black) >= 4.5);
        assert!(srgb8_contrast_ratio(mid, white) >= 4.5);

        // 3. [black, white] at 7.0:1 is mathematically impossible -> Err(best_effort) with
        //    max-min contrast (~4.58:1 on both, NOT a 1.0:1 pole).
        let best = try_ensure_contrast(white, &[black, white], 7.0)
            .expect_err("[black, white] at 7.0:1 must return Err(best_effort)");
        assert!(
            srgb8_contrast_ratio(best, black) >= 4.5 && srgb8_contrast_ratio(best, white) >= 4.5,
            "best_effort on [black, white] must maximize worst-case contrast (~4.58:1), got black={:.2} white={:.2}",
            srgb8_contrast_ratio(best, black),
            srgb8_contrast_ratio(best, white)
        );
    }
}
