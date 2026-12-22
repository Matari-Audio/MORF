//! The Classic palette: neutral greys and accent roles from a few OKLCH pigments, with surfaces
//! stepped in lightness from a ground. The maths is MORF 1's (`morf-style`), so a plugin that
//! declared its colours as pigments keeps every colour when it moves to MORF 2.

use morf::Color;
use morf::prelude::Role;

/// Dark or light: where the ground sits and which way surfaces step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Dark,
    Light,
}

impl Mode {
    const fn pick(self, dark: f32, light: f32) -> f32 {
        if matches!(self, Self::Dark) {
            dark
        } else {
            light
        }
    }
    /// The ground's lightness (layer 0).
    pub const fn ground(self) -> f32 {
        self.pick(0.22, 0.93)
    }
    /// How far a surface may step from the ground toward the ink.
    pub const fn limit(self) -> f32 {
        self.pick(0.50, 0.60)
    }
    /// Full-strength ink's lightness.
    pub const fn ink(self) -> f32 {
        self.pick(0.93, 0.18)
    }
    /// The accent roles' lightness.
    pub const fn accent(self) -> f32 {
        self.pick(0.75, 0.55)
    }
    /// `+1` when surfaces step lighter, `-1` when darker.
    pub const fn sign(self) -> f32 {
        self.pick(1.0, -1.0)
    }
}

/// A hue (degrees) and an OKLCH chroma; the lightness comes from where it is used.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pigment {
    pub hue: f32,
    pub chroma: f32,
}

impl Pigment {
    pub const GREY: Self = Self::new(0.0, 0.0);
    pub const fn new(hue: f32, chroma: f32) -> Self {
        Self { hue, chroma }
    }
    /// This pigment at `lightness`.
    pub const fn at(self, lightness: f32) -> Color {
        Color::oklch(lightness, self.chroma, self.hue)
    }
}

/// WCAG relative luminance of the gamut-mapped colour.
pub fn luminance(c: Color) -> f32 {
    let l = c.to_linear_rgba();
    0.2126 * l.r + 0.7152 * l.g + 0.0722 * l.b
}

fn contrast_lum(a: f32, b: f32) -> f32 {
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

/// WCAG contrast ratio between two colours.
pub fn contrast(a: Color, b: Color) -> f32 {
    contrast_lum(luminance(a), luminance(b))
}

fn with_l(c: Color, l: f32) -> Color {
    Color::oklcha(l, c.0.c, c.0.h, c.0.a)
}

/// `c` moved in lightness until it reaches `ratio` contrast on `bg` (MORF 1's `readable_on`).
pub fn readable_on(c: Color, bg: Color, ratio: f32) -> Color {
    let (fg, bg_lum) = (c, luminance(bg));
    let away = if c.0.l >= bg.0.l { 1.0 } else { 0.0 };
    if !ratio.is_finite() || contrast_lum(luminance(fg), bg_lum) >= ratio {
        return fg;
    }
    let extreme = Color::oklcha(away, 0.0, fg.0.h, fg.0.a);
    if contrast_lum(luminance(extreme), bg_lum) < ratio {
        return extreme;
    }
    let (mut fail, mut ok) = (fg.0.l, away);
    while (ok - fail).abs() > 1e-3 {
        let mid = 0.5 * (fail + ok);
        if contrast_lum(luminance(with_l(fg, mid)), bg_lum) >= ratio {
            ok = mid;
        } else {
            fail = mid;
        }
    }
    let out = with_l(fg, ok);
    if contrast_lum(luminance(out), bg_lum) >= ratio {
        out
    } else {
        extreme
    }
}

/// MORF 1's palette: one neutral pigment for surfaces and ink, six accent pigments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub mode: Mode,
    pub neutral: Pigment,
    pub primary: Pigment,
    pub secondary: Pigment,
    pub tertiary: Pigment,
    pub success: Pigment,
    pub warning: Pigment,
    pub danger: Pigment,
    /// Lightness per surface level.
    pub step: f32,
    /// Lightness a hover adds.
    pub hover: f32,
    /// The ground's lightness, if not the mode's.
    pub ground: Option<f32>,
}

impl Default for Palette {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

impl Palette {
    pub const AA_TEXT: f32 = 4.5;
    pub const NEUTRAL: Self = Self {
        mode: Mode::Dark,
        neutral: Pigment::GREY,
        primary: Pigment::GREY,
        secondary: Pigment::GREY,
        tertiary: Pigment::GREY,
        success: Pigment::new(145.0, 0.14),
        warning: Pigment::new(85.0, 0.15),
        danger: Pigment::new(25.0, 0.16),
        step: 0.045,
        hover: 0.11,
        ground: None,
    };
    /// The ground's lightness.
    pub fn ground(&self) -> f32 {
        match self.ground.filter(|g| g.is_finite()) {
            None => self.mode.ground(),
            Some(g) if self.mode.sign() > 0.0 => g.clamp(0.0, self.mode.limit()),
            Some(g) => g.clamp(self.mode.limit(), 1.0),
        }
    }
    /// Sets a custom ground lightness for this palette's mode.
    pub const fn with_ground(mut self, lightness: f32) -> Self {
        self.ground = Some(lightness);
        self
    }
    /// Switches the palette to `mode`, clearing any custom ground from the previous mode.
    pub const fn with_mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self.ground = None;
        self
    }
    /// Surface level `level` (0 the ground; negative sinks).
    pub fn layer(&self, level: i32) -> Color {
        let want = self.ground() + self.step * level as f32 * self.mode.sign();
        let held = if self.mode.sign() > 0.0 {
            want.min(self.mode.limit())
        } else {
            want.max(self.mode.limit())
        };
        self.neutral.at(held.clamp(0.0, 1.0))
    }
    pub fn background(&self) -> Color {
        self.layer(0)
    }
    pub fn surface(&self) -> Color {
        self.layer(1)
    }
    pub fn raised(&self) -> Color {
        self.layer(2)
    }
    pub fn field(&self) -> Color {
        self.layer(-1)
    }
    /// `under`, `n` steps toward the ink.
    pub fn lift(&self, under: Color, n: i32) -> Color {
        with_l(
            under,
            (under.0.l + self.step * n as f32 * self.mode.sign()).clamp(0.0, 1.0),
        )
    }
    fn role(&self, p: Pigment) -> Color {
        p.at(self.mode.accent())
    }
    /// Full-strength ink.
    pub fn ink(&self) -> Color {
        self.neutral.at(self.mode.ink())
    }
    /// Ink that reads on `bg`: the ink or the ground, whichever is farther, made AA-legible.
    pub fn on(&self, bg: Color) -> Color {
        let (ink, ground) = (self.ink(), self.background());
        let d = |c: Color| (c.0.l - bg.0.l).abs();
        readable_on(
            if d(ink) >= d(ground) { ink } else { ground },
            bg,
            Self::AA_TEXT,
        )
    }
    /// Quieter ink on `bg`, still AA-legible.
    pub fn dim(&self, bg: Color) -> Color {
        readable_on(self.on(bg).mix(bg, 0.4), bg, Self::AA_TEXT)
    }
    /// A hovered `base`.
    pub fn hover(&self, base: Color) -> Color {
        with_l(
            base,
            (base.0.l + self.hover * self.mode.sign()).clamp(0.0, 1.0),
        )
    }
    /// `role`'s colour sitting on `under` (MORF 1's `Role::color`).
    pub fn color(&self, role: Role, under: Color) -> Color {
        match role {
            Role::Background => self.background(),
            Role::Surface => self.surface(),
            Role::Raised => self.layer(2),
            Role::Field => self.layer(-1),
            Role::Level(n) => self.layer(n),
            Role::Lift(n) => self.lift(under, n),
            Role::Primary | Role::Accent => self.role(self.primary),
            Role::Secondary => self.role(self.secondary),
            Role::Tertiary => self.role(self.tertiary),
            Role::Success => self.role(self.success),
            Role::Warning => self.role(self.warning),
            Role::Danger => self.role(self.danger),
            Role::Ink => self.on(under),
            Role::Dim => self.dim(under),
            // MORF 1 had no planes: `under` is the plane, and the primary is the only accent.
            Role::Plane => under,
            Role::Wash(n) => under.mix(self.on(under), f32::from(n) / 255.0),
            Role::AccentWash(n) => {
                let fill = self.role(self.primary);
                fill.mix(self.on(fill), f32::from(n) / 255.0)
            }
            Role::AccentText => readable_on(self.role(self.primary), under, Self::AA_TEXT),
            Role::OnAccent => self.on(self.role(self.primary)),
            Role::Edge => readable_on(self.on(under).mix(under, 0.6), under, 3.0),
        }
    }
}

/// Semantic corner token (MORF 1's `Corner`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    Selector,
    Field,
    Box,
    Concave,
}

/// Corner radii by kind of shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corners {
    pub selector: f64,
    pub field: f64,
    pub box_: f64,
    pub concave: f64,
}

impl Corners {
    pub const DEFAULT: Self = Self {
        selector: 12.0,
        field: 8.0,
        box_: 18.0,
        concave: 14.0,
    };
    /// Radius in points for `corner`.
    pub const fn get(self, corner: Corner) -> f64 {
        match corner {
            Corner::Selector => self.selector,
            Corner::Field => self.field,
            Corner::Box => self.box_,
            Corner::Concave => self.concave,
        }
    }
}

/// A Classic theme: palette, corners, stroke and text sizes.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub palette: Palette,
    pub corners: Corners,
    pub stroke_width: f64,
    /// Body text size.
    pub text: f64,
    /// Control size unit: a control is `control * text` px tall.
    pub control: f64,
}

impl Default for Theme {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Theme {
    pub const DEFAULT: Self = Self {
        palette: Palette::NEUTRAL,
        corners: Corners::DEFAULT,
        stroke_width: 1.5,
        text: 14.0,
        control: 4.0,
    };
}
