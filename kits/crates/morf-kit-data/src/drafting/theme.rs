//! Acoustic drafting visual language: flat grey studio panels, one colour per section, and a saturated
//! display panel for line diagrams. Light and dark themes share every proportion.

use morf::geometry::Point;
use morf::geometry::vector::{Cap, Join, Paint, Path, StrokeStyle};
use morf::motion::Ease;
use morf::theme::{Color, LinearRgba};
use morf::{Font, Ui};
use morf_kit::Tokens;
use morf_kit::paint::solid;

/// Default logical window size for the unified Foundry workspace.
pub const WINDOW: (u32, u32) = (1140, 700);
/// Minimum logical window size where all drafting views remain legible.
pub const WINDOW_MIN: (u32, u32) = (960, 600);

/// Bundled Barlow faces (SIL OFL 1.1, `assets/LICENSE-Barlow.txt`): Regular for body text,
/// SemiBold for section titles and Bold for the wordmark.
const FACE_BODY: &[u8] = include_bytes!("../../assets/Barlow-Regular-latin.ttf");
const FACE_HEAD: &[u8] = include_bytes!("../../assets/Barlow-SemiBold.ttf");
const FACE_BRAND: &[u8] = include_bytes!("../../assets/Barlow-Bold.ttf");

/// Load the bundled Barlow face once onto `ui` when no default font is present.
pub fn use_font(ui: &mut Ui) {
    if ui.default_font().is_none() {
        ui.set_default_font(bundled_font());
    }
}

/// Bundled Barlow Regular face for `morf_kit::Tokens`.
#[must_use]
pub fn bundled_font() -> Font {
    Font::from_bytes("Barlow", FACE_BODY).expect("bundled Barlow Regular face parses")
}

/// Light or dark studio theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

impl Theme {
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }

    #[must_use]
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// The four section colours. Each panel carries one: its title dot and its knob arcs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// Material and surface.
    Matter,
    /// Tuning and damage.
    Tuning,
    /// Exciter and striker.
    Exciter,
    /// Room, output and performance macros.
    Room,
}

impl Section {
    #[must_use]
    pub const fn color(self, theme: Theme) -> Color {
        let dark = theme.is_dark();
        match self {
            Self::Matter => Color::oklch(if dark { 0.84 } else { 0.81 }, 0.160, 82.0),
            Self::Tuning => Color::oklch(if dark { 0.68 } else { 0.62 }, 0.195, 25.0),
            Self::Exciter => Color::oklch(if dark { 0.68 } else { 0.60 }, 0.180, 272.0),
            Self::Room => Color::oklch(if dark { 0.76 } else { 0.70 }, 0.130, 172.0),
        }
    }
}

/// Semantic palette shared across drafting widgets.
///
/// `paper` is the ground a widget sits on, `card` a control face, `recess` a well or track,
/// `ink` and `ink_dim` text and line work, `brass` the primary accent, `blueprint` the secondary
/// accent and `alert` the warning colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DraftPalette {
    paper: Color,
    recess: Color,
    card: Color,
    rule: Color,
    grid: Color,
    hatch: Color,
    ink: Color,
    ink_dim: Color,
    brass: Color,
    blueprint: Color,
    alert: Color,
}

impl Default for DraftPalette {
    fn default() -> Self {
        Self::studio(Theme::Light)
    }
}

impl DraftPalette {
    /// Flat studio palette: soft grey ground, lighter panels, graphite ink.
    #[must_use]
    pub const fn studio(theme: Theme) -> Self {
        match theme {
            Theme::Light => Self {
                paper: Color::oklch(0.925, 0.002, 286.0),
                recess: Color::oklch(0.865, 0.003, 286.0),
                card: Color::oklch(0.985, 0.001, 286.0),
                rule: Color::oklch(0.800, 0.004, 286.0),
                grid: Color::oklcha(0.30, 0.004, 286.0, 0.07),
                hatch: Color::oklcha(0.30, 0.004, 286.0, 0.20),
                ink: Color::oklch(0.355, 0.006, 286.0),
                ink_dim: Color::oklch(0.555, 0.006, 286.0),
                brass: Section::Exciter.color(Theme::Light),
                blueprint: Section::Room.color(Theme::Light),
                alert: Section::Tuning.color(Theme::Light),
            },
            Theme::Dark => Self {
                paper: Color::oklch(0.245, 0.004, 286.0),
                recess: Color::oklch(0.300, 0.004, 286.0),
                card: Color::oklch(0.355, 0.004, 286.0),
                rule: Color::oklch(0.390, 0.004, 286.0),
                grid: Color::oklcha(0.95, 0.004, 286.0, 0.06),
                hatch: Color::oklcha(0.95, 0.004, 286.0, 0.18),
                ink: Color::oklch(0.920, 0.004, 286.0),
                ink_dim: Color::oklch(0.700, 0.005, 286.0),
                brass: Section::Exciter.color(Theme::Dark),
                blueprint: Section::Room.color(Theme::Dark),
                alert: Section::Tuning.color(Theme::Dark),
            },
        }
    }

    /// The saturated display panel: white line work on signal red, as on an instrument scope.
    #[must_use]
    pub const fn display(theme: Theme) -> Self {
        let dark = theme.is_dark();
        Self {
            paper: Color::oklch(if dark { 0.52 } else { 0.625 }, 0.200, 26.0),
            recess: Color::oklch(if dark { 0.47 } else { 0.575 }, 0.185, 26.0),
            card: Color::oklch(if dark { 0.57 } else { 0.670 }, 0.190, 26.0),
            rule: Color::oklcha(1.0, 0.0, 0.0, 0.34),
            grid: Color::oklcha(1.0, 0.0, 0.0, 0.12),
            hatch: Color::oklcha(1.0, 0.0, 0.0, 0.30),
            ink: Color::oklch(0.990, 0.004, 26.0),
            ink_dim: Color::oklcha(0.990, 0.004, 26.0, 0.72),
            brass: Color::oklch(0.990, 0.004, 26.0),
            blueprint: Color::oklch(0.93, 0.060, 85.0),
            alert: Color::oklch(0.30, 0.080, 26.0),
        }
    }

    /// Derive a palette from custom `morf_kit::Tokens`.
    #[must_use]
    pub const fn from_tokens(tokens: &Tokens) -> Self {
        let p = &tokens.color;
        Self {
            paper: p.canvas,
            recess: p.well,
            card: p.raised,
            rule: p.hairline,
            grid: p.ink.with_alpha(0.07),
            hatch: p.ink.with_alpha(0.20),
            ink: p.ink,
            ink_dim: p.dim,
            brass: p.accent,
            blueprint: p.success,
            alert: p.danger,
        }
    }

    /// Primary accent.
    #[must_use]
    pub const fn primary(&self) -> Color {
        self.brass
    }

    /// Third accent: the matter section colour on the studio palette.
    #[must_use]
    pub const fn tertiary(&self) -> Color {
        self.blueprint
    }

    #[must_use]
    pub const fn ink(&self) -> Color {
        self.ink
    }

    #[must_use]
    pub const fn ink_alpha(&self, a: f32) -> Color {
        self.ink.with_alpha(a)
    }

    #[must_use]
    pub const fn ink_dim(&self) -> Color {
        self.ink_dim
    }

    #[must_use]
    pub const fn rule(&self) -> Color {
        self.rule
    }

    #[must_use]
    pub const fn grid(&self) -> Color {
        self.grid
    }

    #[must_use]
    pub const fn brass(&self) -> Color {
        self.brass
    }

    #[must_use]
    pub const fn brass_soft(&self) -> Color {
        self.brass.with_alpha(0.16)
    }

    #[must_use]
    pub const fn brass_alpha(&self, a: f32) -> Color {
        self.brass.with_alpha(a)
    }

    #[must_use]
    pub const fn blueprint(&self) -> Color {
        self.blueprint
    }

    #[must_use]
    pub const fn blueprint_soft(&self) -> Color {
        self.blueprint.with_alpha(0.14)
    }

    #[must_use]
    pub const fn blueprint_alpha(&self, a: f32) -> Color {
        self.blueprint.with_alpha(a)
    }

    #[must_use]
    pub const fn alert(&self) -> Color {
        self.alert
    }

    #[must_use]
    pub const fn alert_soft(&self) -> Color {
        self.alert.with_alpha(0.20)
    }

    #[must_use]
    pub const fn paper(&self) -> Color {
        self.paper
    }

    #[must_use]
    pub const fn recess(&self) -> Color {
        self.recess
    }

    #[must_use]
    pub const fn card(&self) -> Color {
        self.card
    }

    #[must_use]
    pub const fn hatch(&self) -> Color {
        self.hatch
    }
}

/// Complete `morf_kit::Tokens` for the drafting studio UI.
#[must_use]
pub fn studio_tokens(theme: Theme) -> Tokens {
    let pal = DraftPalette::studio(theme);
    let dark = theme.is_dark();
    let text = morf_kit::TypeScale {
        micro: 12.0,
        caption: 13.0,
        label: 14.0,
        body: 16.0,
        title: 30.0,
    };
    let space = morf_kit::Space {
        hair: 1.0,
        xxs: 2.0,
        xs: 4.0,
        s: 8.0,
        m: 12.0,
        l: 16.0,
        xl: 24.0,
    };
    let size = morf_kit::Sizes {
        control: 30.0,
        knob: 58.0,
        ..morf_kit::Sizes::derive(&text, &space)
    };
    let radius = morf_kit::Radii {
        control: 8.0,
        panel: 12.0,
        pill: 999.0,
    };
    let strokes = morf_kit::Strokes {
        hairline: 1.0,
        regular: 1.5,
        bold: 2.5,
    };
    let body_face = Font::from_bytes("Barlow", FACE_BODY).ok();
    let head_face = Font::from_bytes("Barlow SemiBold", FACE_HEAD)
        .ok()
        .or_else(|| body_face.clone());
    let brand_face = Font::from_bytes("Barlow Bold", FACE_BRAND)
        .ok()
        .or_else(|| head_face.clone());
    Tokens {
        color: morf_kit::Palette {
            canvas: pal.paper(),
            surface: if dark {
                Color::oklch(0.285, 0.004, 286.0)
            } else {
                Color::oklch(0.955, 0.002, 286.0)
            },
            raised: pal.card(),
            field: if dark {
                Color::oklch(0.320, 0.004, 286.0)
            } else {
                Color::oklch(0.940, 0.002, 286.0)
            },
            well: pal.recess(),
            ink: pal.ink(),
            dim: pal.ink_dim(),
            accent: pal.brass(),
            on_accent: Color::oklch(0.99, 0.0, 0.0),
            success: Section::Room.color(theme),
            warning: Section::Matter.color(theme),
            danger: Section::Tuning.color(theme),
            hairline: pal.rule(),
        },
        text,
        space,
        radius,
        stroke: strokes,
        motion: morf_kit::Motion {
            hover_s: 0.12,
            ease: Ease::OutCubic,
        },
        size,
        fonts: morf_kit::Faces {
            body: body_face,
            head: head_face,
            brand: brand_face,
            ..morf_kit::Faces::default()
        },
        chrome: chrome(radius, strokes),
    }
}

/// Flat chrome: hairline-bordered fields and buttons on the panel colour, no gradients.
fn chrome(radius: morf_kit::Radii, strokes: morf_kit::Strokes) -> morf_kit::Chrome {
    use morf_kit::Tone;
    let mut c = morf_kit::Chrome::for_family(morf_kit::Family::Studio, radius, strokes);
    let bordered = |mut s: morf_kit::SurfaceStyle, r: f32| {
        s.fill = Tone::Field;
        s.hover_fill = Tone::Raised;
        s.border = Some(Tone::Hairline);
        s.border_width = strokes.hairline;
        s.radius = r;
        s.gradient = 0.0;
        s
    };
    c.button = bordered(c.button, radius.control);
    c.field = bordered(c.field, radius.control);
    c.toggle = bordered(c.toggle, radius.control);
    c.popup.fill = Tone::Raised;
    c.focus_width = strokes.regular;
    c
}

/// Exact IEC 61966-2-1 sRGB channel transfer (`0..=1` -> linear `0..=1`).
#[inline]
#[must_use]
pub fn srgb_to_linear(c: f32) -> f32 {
    let x = if c.is_finite() {
        c.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if x <= 0.040_45 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert sRGB `[r, g, b]` (`0..=1`) and alpha into a perceptual MORF `Color`.
#[must_use]
pub fn srgb_color(rgb: [f32; 3], alpha: f32) -> Color {
    let a = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Color::from_linear_rgba(LinearRgba::new(
        srgb_to_linear(rgb[0]),
        srgb_to_linear(rgb[1]),
        srgb_to_linear(rgb[2]),
        a,
    ))
}

/// Convert sRGB `[r, g, b]` (`0..=1`) and alpha directly into linear-light `Paint::Solid`.
#[must_use]
pub fn srgb_paint(rgb: [f32; 3], alpha: f32) -> Paint {
    let a = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Paint::Solid([
        srgb_to_linear(rgb[0]),
        srgb_to_linear(rgb[1]),
        srgb_to_linear(rgb[2]),
        a,
    ])
}

/// Convert `f64` sRGB `[r, g, b]` (`0..=1`) and alpha into linear-light `Paint::Solid`.
#[must_use]
pub fn srgb64_paint(rgb: [f64; 3], alpha: f32) -> Paint {
    srgb_paint([rgb[0] as f32, rgb[1] as f32, rgb[2] as f32], alpha)
}

/// Line weights, px. Every drafting stroke uses one of these three, by role:
/// - `HAIR`: structure that should recede (field borders, grids, walls, tracks, dividers).
/// - `LINE`: drawn objects and glyphs (outlines, lobes, arms, symbols).
/// - `BOLD`: a live value or the current selection (knob arcs, selected mic, held handle).
pub mod weight {
    pub const HAIR: f32 = 1.0;
    pub const LINE: f32 = 1.5;
    pub const BOLD: f32 = 2.5;
}

/// Solid linear-light `Paint` from a MORF `Color`.
#[inline]
#[must_use]
pub fn paint(c: Color) -> Paint {
    solid(c)
}

/// Round-capped architectural drafting stroke.
#[inline]
#[must_use]
pub fn stroke(width: f32) -> StrokeStyle {
    StrokeStyle {
        width,
        cap: Cap::Round,
        join: Join::Round,
        ..StrokeStyle::default()
    }
}

/// Dashed architectural drafting stroke (centerlines, witness lines, nodal chords).
#[must_use]
pub fn dashed(width: f32, dash: &[f32]) -> StrokeStyle {
    StrokeStyle {
        width,
        cap: Cap::Round,
        join: Join::Round,
        dash: dash.to_vec(),
        ..StrokeStyle::default()
    }
}

/// Straight line segment path from `a` to `b`.
#[must_use]
pub fn segment(a: Point, b: Point) -> Path {
    let mut p = Path::new();
    p.move_to(a).line_to(b);
    p
}

/// Closed drafting arrowhead whose apex sits at `tip`, pointing along unit direction `dir`.
#[must_use]
pub fn arrowhead(tip: Point, dir: (f32, f32), len: f32, half_w: f32) -> Path {
    let (dx, dy) = dir;
    let (px, py) = (-dy, dx);
    let base = Point::new(tip.x - dx * len, tip.y - dy * len);
    let left = Point::new(base.x + px * half_w, base.y + py * half_w);
    let right = Point::new(base.x - px * half_w, base.y - py * half_w);
    let mut p = Path::new();
    p.move_to(tip).line_to(left).line_to(right).close();
    p
}
