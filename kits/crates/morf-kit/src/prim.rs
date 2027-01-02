//! Token-driven building blocks every component and design crate composes: text by type role,
//! icons centred on their ink, vector art in token tones, lamps, panels and placement.

use morf::geometry::{Point, Rect};
use morf::prelude::{A11y, Align, Color, El, Id, IntoEl, Len, block, col, spacer, stack, text};
use morf::raw::{CanvasKey, Cap, Draw, Join, Paint, Path, StrokeStyle, canvas_keyed};

use crate::paint::{fill_at, linear_stops, outline, solid, stroke};
use crate::tokens::{Face, Ink, Tokens, Tone, Type};

const fn default_weight(ty: Type) -> f32 {
    match ty {
        Type::Title => 650.0,
        Type::Label | Type::Micro => 500.0,
        Type::Body | Type::Caption => 450.0,
    }
}

/// Names a control for assistive tech, makes it focusable and gives it its hit id.
#[must_use]
pub fn named(el: El, id: impl Into<Id>, name: impl Into<String>, role: &str) -> El {
    el.control(A11y::new(name, role)).id(id)
}

/// `el` placed `t` of the way down a full-height column.
#[must_use]
pub fn at(t: f32, el: El) -> El {
    let t = t.clamp(0.0, 1.0);
    col([spacer().grow(t), el, spacer().grow(1.0 - t)])
        .align(Align::Stretch)
        .w(Len::Pct(100.0))
        .h(Len::Pct(100.0))
}

/// Text in a type role, face and tone.
#[derive(Debug, Clone)]
pub struct Label<'t> {
    t: &'t Tokens,
    text: String,
    ty: Type,
    face: Face,
    tone: Tone,
    weight: Option<f32>,
}

/// Text set in the label role, the body face and the ink tone.
#[must_use]
pub fn label(t: &Tokens, s: impl Into<String>) -> Label<'_> {
    Label {
        t,
        text: s.into(),
        ty: Type::Label,
        face: Face::Body,
        tone: Tone::Ink,
        weight: None,
    }
}

impl Label<'_> {
    #[must_use]
    pub fn ty(mut self, ty: Type) -> Self {
        self.ty = ty;
        self
    }
    #[must_use]
    pub fn face(mut self, face: Face) -> Self {
        self.face = face;
        self
    }
    #[must_use]
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
    /// Overrides the variable-font `wght` axis on this label.
    #[must_use]
    pub fn weight(mut self, w: f32) -> Self {
        self.weight = Some(w);
        self
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for Label<'_> {
    fn into_el(self) -> El {
        let el = ink_text(
            self.t,
            self.text,
            self.ty,
            self.face,
            self.t.tone(self.tone),
        );
        match self.weight {
            Some(w) => el.axes(&[("wght", w)]),
            None => el,
        }
    }
}

/// How big a square an icon or art fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Line,
    Control,
    Knob,
}

impl Side {
    #[must_use]
    pub const fn px(self, t: &Tokens) -> f32 {
        match self {
            Self::Line => t.size.line,
            Self::Control => t.size.control,
            Self::Knob => t.size.knob,
        }
    }
}

/// An icon-font glyph (the `Icons` face) centred on its ink in a square.
#[derive(Debug, Clone)]
pub struct Icon<'t> {
    t: &'t Tokens,
    ch: char,
    tone: Tone,
    side: Side,
}

#[must_use]
pub fn icon(t: &Tokens, ch: char) -> Icon<'_> {
    Icon {
        t,
        ch,
        tone: Tone::Ink,
        side: Side::Control,
    }
}

impl Icon<'_> {
    #[must_use]
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
    #[must_use]
    pub fn side(mut self, side: Side) -> Self {
        self.side = side;
        self
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for Icon<'_> {
    fn into_el(self) -> El {
        glyph(
            self.t,
            self.ch,
            self.t.tone(self.tone),
            self.side.px(self.t),
        )
    }
}

/// An icon glyph in an exact colour (an eased hover ink, say) centred in a `side` square.
#[must_use]
pub fn glyph(t: &Tokens, ch: char, ink: Color, side: f32) -> El {
    let (font, px) = (t.fonts.icons.clone(), t.size.icon);
    let key = CanvasKey::new(0x6963_6f6e)
        .u64(u64::from(ch))
        .f32(px)
        .color(ink)
        .font(font.as_ref())
        .finish();
    canvas_keyed(key, move |r| {
        let Some((path, b)) = font.as_ref().and_then(|f| outline(f, &ch.to_string(), px)) else {
            return vec![];
        };
        vec![fill_at(
            &path,
            r.x + (r.w - b.w) / 2.0 - b.x,
            r.y + (r.h - b.h) / 2.0 - b.y,
            ink,
        )]
    })
    .size(side, side)
}

/// Text in a type role and face, in an exact colour.
#[must_use]
pub fn ink_text(t: &Tokens, s: impl Into<String>, ty: Type, face: Face, ink: Color) -> El {
    let el = text(s)
        .text_size(t.text.get(ty))
        .axes(&[("wght", default_weight(ty))])
        .fill(ink);
    match t.fonts.get(face) {
        Some(f) => el.font(f.clone()),
        None => el,
    }
}

/// Line end-cap style for [`ArtStroke`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ArtCap {
    /// Flat cap ending exactly at the endpoint.
    #[default]
    Butt,
    /// Semicircular cap extending half the stroke width past the endpoint.
    Round,
    /// Square cap extending half the stroke width past the endpoint.
    Square,
}

impl ArtCap {
    const fn to_raw(self) -> Cap {
        match self {
            Self::Butt => Cap::Butt,
            Self::Round => Cap::Round,
            Self::Square => Cap::Square,
        }
    }
}

/// Segment join style for [`ArtStroke`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ArtJoin {
    /// Sharp corner clipped at the default miter limit.
    #[default]
    Miter,
    /// Circular fillet around each corner.
    Round,
    /// Flat bevel across each corner.
    Bevel,
}

impl ArtJoin {
    const fn to_raw(self) -> Join {
        match self {
            Self::Miter => Join::Miter,
            Self::Round => Join::Round,
            Self::Bevel => Join::Bevel,
        }
    }
}

/// Stroke style for [`Shape::Stroke`] in [`art`] view coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtStroke {
    /// Stroke thickness in view units.
    pub width: f32,
    /// End-cap geometry.
    pub cap: ArtCap,
    /// Corner join geometry.
    pub join: ArtJoin,
    /// Alternating dash and gap lengths in view units (`empty` renders a solid stroke).
    pub dash: Vec<f32>,
    /// Starting phase offset into [`Self::dash`] in view units.
    pub dash_offset: f32,
}

impl ArtStroke {
    /// Creates a solid stroke of `width` view units with butt caps and miter joins.
    #[must_use]
    pub const fn solid(width: f32) -> Self {
        Self {
            width,
            cap: ArtCap::Butt,
            join: ArtJoin::Miter,
            dash: Vec::new(),
            dash_offset: 0.0,
        }
    }

    /// Creates a dashed stroke of `width` view units using alternating `dash` lengths.
    #[must_use]
    pub fn dashed(width: f32, dash: impl Into<Vec<f32>>) -> Self {
        Self {
            dash: dash.into(),
            ..Self::solid(width)
        }
    }

    /// Sets the stroke end-cap style.
    #[must_use]
    pub const fn cap(mut self, cap: ArtCap) -> Self {
        self.cap = cap;
        self
    }

    /// Uses round end-caps and round joins.
    #[must_use]
    pub const fn round(mut self) -> Self {
        self.cap = ArtCap::Round;
        self.join = ArtJoin::Round;
        self
    }

    /// Sets the stroke corner join style.
    #[must_use]
    pub const fn join(mut self, join: ArtJoin) -> Self {
        self.join = join;
        self
    }

    /// Sets the dash phase offset in view units.
    #[must_use]
    pub const fn dash_offset(mut self, offset: f32) -> Self {
        self.dash_offset = offset;
        self
    }
}

/// One token-driven colour stop in an [`ArtGradient`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArtStop {
    /// Normalized position along the gradient axis (`0.0..=1.0`).
    pub offset: f32,
    /// Palette ink resolved through [`Tokens::ink`].
    pub ink: Ink,
    /// Alpha multiplier in `0.0..=1.0`.
    pub alpha: f32,
}

impl ArtStop {
    /// Creates a stop at `offset` (`0.0..=1.0`) with `ink` and `alpha`.
    #[must_use]
    pub fn new(offset: f32, ink: impl Into<Ink>, alpha: f32) -> Self {
        Self {
            offset,
            ink: ink.into(),
            alpha,
        }
    }
}

/// A token-driven linear gradient in [`art`] view coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtGradient {
    /// Start point in view coordinates.
    pub start: (f32, f32),
    /// End point in view coordinates.
    pub end: (f32, f32),
    /// Colour stops along `start..=end`.
    pub stops: Vec<ArtStop>,
}

impl ArtGradient {
    /// Creates a two-stop linear gradient from `start` (`from`) to `end` (`to`).
    #[must_use]
    pub fn linear(
        start: (f32, f32),
        end: (f32, f32),
        from: (impl Into<Ink>, f32),
        to: (impl Into<Ink>, f32),
    ) -> Self {
        Self {
            start,
            end,
            stops: vec![
                ArtStop::new(0.0, from.0, from.1),
                ArtStop::new(1.0, to.0, to.1),
            ],
        }
    }

    /// Creates a multi-stop linear gradient from `start` to `end`.
    #[must_use]
    pub fn stops(start: (f32, f32), end: (f32, f32), stops: Vec<ArtStop>) -> Self {
        Self { start, end, stops }
    }
}

/// Token-driven fill or stroke paint for [`art`] shapes.
#[derive(Debug, Clone, PartialEq)]
pub enum ArtPaint {
    /// Flat palette ink with an alpha multiplier (`0.0..=1.0`).
    Solid { ink: Ink, alpha: f32 },
    /// Linear gradient whose stops resolve through [`Tokens::ink`].
    Linear(ArtGradient),
}

impl ArtPaint {
    /// Creates a flat palette-ink paint with an alpha multiplier (`0.0..=1.0`).
    #[must_use]
    pub fn solid(ink: impl Into<Ink>, alpha: f32) -> Self {
        Self::Solid {
            ink: ink.into(),
            alpha,
        }
    }

    /// Creates a token-driven linear gradient paint.
    #[must_use]
    pub const fn linear(gradient: ArtGradient) -> Self {
        Self::Linear(gradient)
    }
}

impl From<Ink> for ArtPaint {
    fn from(ink: Ink) -> Self {
        Self::Solid { ink, alpha: 1.0 }
    }
}

impl From<Tone> for ArtPaint {
    fn from(tone: Tone) -> Self {
        Self::Solid {
            ink: Ink::Tone(tone),
            alpha: 1.0,
        }
    }
}

impl From<ArtGradient> for ArtPaint {
    fn from(gradient: ArtGradient) -> Self {
        Self::Linear(gradient)
    }
}

/// A 2D affine transform mapping `(x, y)` to `(a*x + c*y + tx, b*x + d*y + ty)` in [`art`] view
/// coordinates.
///
/// Elements are stored in column-major 2×3 order `[a, b, c, d, tx, ty]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2D {
    /// Matrix entries `[a, b, c, d, tx, ty]`.
    pub m: [f32; 6],
}

impl Transform2D {
    /// The identity transform.
    pub const IDENTITY: Self = Self {
        m: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };

    /// Constructs a transform from column-major entries `[a, b, c, d, tx, ty]`.
    #[must_use]
    pub const fn new(a: f32, b: f32, c: f32, d: f32, tx: f32, ty: f32) -> Self {
        Self {
            m: [a, b, c, d, tx, ty],
        }
    }

    /// Translates by `(tx, ty)` view units.
    #[must_use]
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    /// Scales by `(sx, sy)` around the origin.
    #[must_use]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    /// Uniformly scales by `s` around the origin.
    #[must_use]
    pub const fn uniform_scale(s: f32) -> Self {
        Self::scale(s, s)
    }

    /// Rotates clockwise in screen (Y-down) view coordinates by `radians` around the origin.
    #[must_use]
    pub fn rotate(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self::new(cos, sin, -sin, cos, 0.0, 0.0)
    }

    /// Rotates clockwise in screen (Y-down) view coordinates by `radians` around `(cx, cy)`.
    #[must_use]
    pub fn rotate_around(cx: f32, cy: f32, radians: f32) -> Self {
        Self::translate(cx, cy)
            .concat(Self::rotate(radians))
            .concat(Self::translate(-cx, -cy))
    }

    /// Shears by `(shx, shy)` (`x' = x + shx * y`, `y' = shy * x + y`).
    #[must_use]
    pub const fn shear(shx: f32, shy: f32) -> Self {
        Self::new(1.0, shy, shx, 1.0, 0.0, 0.0)
    }

    /// Returns `true` if every matrix entry is finite.
    #[must_use]
    pub const fn is_finite(self) -> bool {
        self.m[0].is_finite()
            && self.m[1].is_finite()
            && self.m[2].is_finite()
            && self.m[3].is_finite()
            && self.m[4].is_finite()
            && self.m[5].is_finite()
    }

    /// Returns `true` when this transform is the exact identity matrix.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        self.m[0] == 1.0
            && self.m[1] == 0.0
            && self.m[2] == 0.0
            && self.m[3] == 1.0
            && self.m[4] == 0.0
            && self.m[5] == 0.0
    }

    /// Matrix product `self * rhs`: applies `rhs` first, then `self`.
    #[must_use]
    pub fn concat(self, rhs: Self) -> Self {
        let [a1, b1, c1, d1, tx1, ty1] = self.m;
        let [a2, b2, c2, d2, tx2, ty2] = rhs.m;
        Self::new(
            a1 * a2 + c1 * b2,
            b1 * a2 + d1 * b2,
            a1 * c2 + c1 * d2,
            b1 * c2 + d1 * d2,
            a1 * tx2 + c1 * ty2 + tx1,
            b1 * tx2 + d1 * ty2 + ty1,
        )
    }

    /// Pipeline composition: applies `self` first, then `next` (`next.concat(self)`).
    #[must_use]
    pub fn then(self, next: Self) -> Self {
        next.concat(self)
    }

    /// Transforms view-space point `(x, y)`.
    #[must_use]
    pub const fn apply(self, (x, y): (f32, f32)) -> (f32, f32) {
        let [a, b, c, d, tx, ty] = self.m;
        (a * x + c * y + tx, b * x + d * y + ty)
    }

    /// Root-mean-square linear scale factor for sizing strokes and dash patterns.
    #[must_use]
    pub fn scale_factor(self) -> f32 {
        let [a, b, c, d, _, _] = self.m;
        let rms = (((a * a + b * b) + (c * c + d * d)) * 0.5).sqrt();
        if rms.is_finite() { rms } else { 0.0 }
    }

    fn is_axis_aligned_positive_uniform(self) -> bool {
        let [a, b, c, d, _, _] = self.m;
        b == 0.0 && c == 0.0 && a > 0.0 && (a - d).abs() <= 1e-6
    }
}

impl Default for Transform2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// One shape of vector [`art`], in the art's view units.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// A filled circle.
    Dot {
        at: (f32, f32),
        r: f32,
        ink: Ink,
        alpha: f32,
    },
    /// An open (or closed) stroked polyline.
    Line {
        pts: Vec<(f32, f32)>,
        width: f32,
        closed: bool,
        ink: Ink,
        alpha: f32,
    },
    /// Closed polygons filled together under the renderer's fill rule: a hole is a contour wound
    /// the other way round (a glyph's counter, a ring).
    Fill {
        contours: Vec<Vec<(f32, f32)>>,
        ink: Ink,
        alpha: f32,
    },
    /// One glyph of the `Music` face (a SMuFL font), `em` view units to the em, its origin (the
    /// SMuFL origin: left edge, on the baseline) at `at`. It is set as a text run, as text is.
    Glyph {
        ch: char,
        at: (f32, f32),
        em: f32,
        ink: Ink,
    },
    /// An open or closed stroked polyline with dash, cap, join, and solid or linear-gradient paint.
    Stroke {
        pts: Vec<(f32, f32)>,
        closed: bool,
        style: ArtStroke,
        paint: ArtPaint,
    },
    /// Closed polygons filled with a flat token ink or token-driven linear gradient.
    PaintedFill {
        contours: Vec<Vec<(f32, f32)>>,
        paint: ArtPaint,
    },
    /// A group of child shapes transformed by a 2D affine matrix (composable when nested).
    Transform {
        transform: Transform2D,
        shapes: Vec<Shape>,
    },
}

impl Shape {
    /// Wraps this shape in a [`Shape::Transform`].
    #[must_use]
    pub fn transformed(self, transform: Transform2D) -> Self {
        Self::Transform {
            transform,
            shapes: vec![self],
        }
    }

    /// Groups `shapes` under a shared 2D affine `transform`.
    #[must_use]
    pub const fn group(transform: Transform2D, shapes: Vec<Self>) -> Self {
        Self::Transform { transform, shapes }
    }

    /// Convenience constructor for a dashed open polyline in a flat token ink.
    #[must_use]
    pub fn dashed_line(
        pts: Vec<(f32, f32)>,
        width: f32,
        dash: impl Into<Vec<f32>>,
        ink: impl Into<Ink>,
        alpha: f32,
    ) -> Self {
        Self::Stroke {
            pts,
            closed: false,
            style: ArtStroke::dashed(width, dash),
            paint: ArtPaint::solid(ink, alpha),
        }
    }

    /// Convenience constructor for a closed polygon filled with a token-driven linear gradient.
    #[must_use]
    pub const fn gradient_fill(contours: Vec<Vec<(f32, f32)>>, gradient: ArtGradient) -> Self {
        Self::PaintedFill {
            contours,
            paint: ArtPaint::Linear(gradient),
        }
    }

    /// Convenience constructor for a stroked polyline painted with a token-driven linear gradient.
    #[must_use]
    pub const fn gradient_stroke(
        pts: Vec<(f32, f32)>,
        closed: bool,
        style: ArtStroke,
        gradient: ArtGradient,
    ) -> Self {
        Self::Stroke {
            pts,
            closed,
            style,
            paint: ArtPaint::Linear(gradient),
        }
    }
}

#[derive(Debug, Clone)]
enum ResolvedPaint {
    Solid(Color),
    Linear {
        start: (f32, f32),
        end: (f32, f32),
        stops: Vec<(f32, Color)>,
    },
}

impl ResolvedPaint {
    fn from_ink(t: &Tokens, ink: Ink, alpha: f32) -> Self {
        let a = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let c = t.ink(ink);
        Self::Solid(c.with_alpha(c.0.a * a))
    }

    fn from_art(t: &Tokens, paint: &ArtPaint) -> Self {
        match paint {
            ArtPaint::Solid { ink, alpha } => Self::from_ink(t, *ink, *alpha),
            ArtPaint::Linear(g) => {
                let mut stops: Vec<(f32, Color)> = g
                    .stops
                    .iter()
                    .filter(|s| s.offset.is_finite())
                    .map(|s| {
                        let a = if s.alpha.is_finite() {
                            s.alpha.clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let c = t.ink(s.ink);
                        (s.offset.clamp(0.0, 1.0), c.with_alpha(c.0.a * a))
                    })
                    .collect();
                stops.sort_by(|a, b| a.0.total_cmp(&b.0));
                Self::Linear {
                    start: g.start,
                    end: g.end,
                    stops,
                }
            }
        }
    }

    fn key(&self, k: CanvasKey) -> CanvasKey {
        match self {
            Self::Solid(c) => k.u64(1).color(*c),
            Self::Linear { start, end, stops } => stops.iter().fold(
                k.u64(2)
                    .f32(start.0)
                    .f32(start.1)
                    .f32(end.0)
                    .f32(end.1)
                    .u64(stops.len() as u64),
                |k, &(o, c)| k.f32(o).color(c),
            ),
        }
    }

    fn to_paint(&self, xf: Transform2D, px: impl Fn((f32, f32)) -> Point) -> Option<Paint> {
        match self {
            Self::Solid(c) => Some(solid(*c)),
            Self::Linear { start, end, stops } => {
                let first = stops.first()?;
                if !start.0.is_finite()
                    || !start.1.is_finite()
                    || !end.0.is_finite()
                    || !end.1.is_finite()
                {
                    return None;
                }
                if stops.len() == 1 {
                    return Some(solid(first.1));
                }
                let p0 = px(xf.apply(*start));
                let p1 = px(xf.apply(*end));
                if (p1.x - p0.x).hypot(p1.y - p0.y) <= 1e-4 {
                    let last = stops.last().map_or(first.1, |s| s.1);
                    return Some(solid(last));
                }
                Some(linear_stops(p0, p1, stops))
            }
        }
    }
}

#[derive(Debug, Clone)]
enum DrawnItem {
    Dot {
        at: (f32, f32),
        r: f32,
        paint: ResolvedPaint,
    },
    Stroke {
        pts: Vec<(f32, f32)>,
        closed: bool,
        style: ArtStroke,
        paint: ResolvedPaint,
    },
    Fill {
        contours: Vec<Vec<(f32, f32)>>,
        paint: ResolvedPaint,
    },
    TransformedGlyph {
        ch: char,
        at: (f32, f32),
        em: f32,
        color: Color,
    },
}

fn transform_key(k: CanvasKey, xf: Transform2D) -> CanvasKey {
    xf.m.into_iter().fold(k, CanvasKey::f32)
}

fn item_key(k: CanvasKey, xf: Transform2D, item: &DrawnItem) -> CanvasKey {
    let pts = |k: CanvasKey, pts: &[(f32, f32)]| {
        pts.iter()
            .fold(k.u64(pts.len() as u64), |k, &(x, y)| k.f32(x).f32(y))
    };
    let k = transform_key(k, xf);
    match item {
        DrawnItem::Dot { at, r, paint } => paint.key(k.u64(1).f32(at.0).f32(at.1).f32(*r)),
        DrawnItem::Stroke {
            pts: p,
            closed,
            style,
            paint,
        } => {
            let k = pts(k.u64(2), p)
                .bool(*closed)
                .f32(style.width)
                .u64(style.cap as u64)
                .u64(style.join as u64)
                .f32(style.dash_offset);
            let k = style
                .dash
                .iter()
                .fold(k.u64(style.dash.len() as u64), |k, &d| k.f32(d));
            paint.key(k)
        }
        DrawnItem::Fill { contours, paint } => {
            let k = contours
                .iter()
                .fold(k.u64(3).u64(contours.len() as u64), |k, c| pts(k, c));
            paint.key(k)
        }
        DrawnItem::TransformedGlyph { ch, at, em, color } => k
            .u64(4)
            .u64(u64::from(*ch))
            .f32(at.0)
            .f32(at.1)
            .f32(*em)
            .color(*color),
    }
}

/// Vector art (a brand mark, a drawn symbol, a staff of music) in palette inks: `shapes` in a
/// `view` of `(w, h)` units, scaled evenly to fit a `size` box from its top-left corner and clipped
/// to it. Axis-aligned glyphs draw as text runs over the other shapes; rotated or sheared glyphs
/// render as transformed outlines. `snap` rounds each point to a whole pixel.
#[must_use]
pub fn art(t: &Tokens, shapes: Vec<Shape>, view: (f32, f32), size: (f32, f32), snap: bool) -> El {
    let safe_w = if size.0.is_finite() {
        size.0.max(0.0)
    } else {
        0.0
    };
    let safe_h = if size.1.is_finite() {
        size.1.max(0.0)
    } else {
        0.0
    };
    if !view.0.is_finite()
        || !view.1.is_finite()
        || view.0 <= 0.0
        || view.1 <= 0.0
        || safe_w <= 0.0
        || safe_h <= 0.0
    {
        return block(safe_w, safe_h).clip();
    }
    let k = (safe_w / view.0).min(safe_h / view.1);
    let music = t.fonts.music.clone();
    let mut glyphs = Vec::new();
    let mut drawn: Vec<(Transform2D, DrawnItem)> = Vec::new();
    let mut has_transformed_glyph = false;

    // Iterative traversal preserves draw order while preventing unbounded recursion on nested
    // transforms.
    let mut stack_items: Vec<(Transform2D, Shape)> = shapes
        .into_iter()
        .rev()
        .map(|s| (Transform2D::IDENTITY, s))
        .collect();
    while let Some((xf, s)) = stack_items.pop() {
        if !xf.is_finite() {
            continue;
        }
        match s {
            Shape::Transform { transform, shapes } => {
                if !transform.is_finite() {
                    continue;
                }
                let combined = xf.concat(transform);
                if !combined.is_finite() {
                    continue;
                }
                for child in shapes.into_iter().rev() {
                    stack_items.push((combined, child));
                }
            }
            Shape::Glyph { ch, at, em, ink: i } => {
                let Some(font) = music.as_ref().filter(|f| f.face.is_some()) else {
                    continue;
                };
                if !at.0.is_finite() || !at.1.is_finite() || !em.is_finite() || em <= 0.0 {
                    continue;
                }
                if xf.is_axis_aligned_positive_uniform() {
                    let px = em * xf.m[0] * k;
                    let ascent = font.face.as_deref().map_or(0.0, |f| {
                        f32::from(f.ascent.max(0)) * px / f32::from(f.units_per_em.max(1))
                    });
                    let pos = xf.apply(at);
                    let (x, y) = (pos.0 * k, pos.1 * k);
                    let (x, y) = if snap { (x.round(), y.round()) } else { (x, y) };
                    glyphs.push(
                        text(ch.to_string())
                            .font(font.clone())
                            .text_size(px)
                            .fill(t.ink(i))
                            .nudge(x, y - ascent),
                    );
                } else {
                    has_transformed_glyph = true;
                    drawn.push((
                        xf,
                        DrawnItem::TransformedGlyph {
                            ch,
                            at,
                            em,
                            color: t.ink(i),
                        },
                    ));
                }
            }
            Shape::Dot { at, r, ink, alpha } => {
                drawn.push((
                    xf,
                    DrawnItem::Dot {
                        at,
                        r,
                        paint: ResolvedPaint::from_ink(t, ink, alpha),
                    },
                ));
            }
            Shape::Line {
                pts,
                width,
                closed,
                ink,
                alpha,
            } => {
                drawn.push((
                    xf,
                    DrawnItem::Stroke {
                        pts,
                        closed,
                        style: ArtStroke::solid(width),
                        paint: ResolvedPaint::from_ink(t, ink, alpha),
                    },
                ));
            }
            Shape::Fill {
                contours,
                ink,
                alpha,
            } => {
                drawn.push((
                    xf,
                    DrawnItem::Fill {
                        contours,
                        paint: ResolvedPaint::from_ink(t, ink, alpha),
                    },
                ));
            }
            Shape::Stroke {
                pts,
                closed,
                style,
                paint,
            } => {
                drawn.push((
                    xf,
                    DrawnItem::Stroke {
                        pts,
                        closed,
                        style,
                        paint: ResolvedPaint::from_art(t, &paint),
                    },
                ));
            }
            Shape::PaintedFill { contours, paint } => {
                drawn.push((
                    xf,
                    DrawnItem::Fill {
                        contours,
                        paint: ResolvedPaint::from_art(t, &paint),
                    },
                ));
            }
        }
    }

    let key = {
        let base = CanvasKey::new(0x0061_7274).f32(k).bool(snap);
        let base = if has_transformed_glyph {
            base.font(music.as_ref())
        } else {
            base
        };
        drawn
            .iter()
            .fold(base, |key, (xf, item)| item_key(key, *xf, item))
            .finish()
    };
    let canvas_font = has_transformed_glyph.then_some(music).flatten();
    let canvas = canvas_keyed(key, move |r| {
        if !r.w.is_finite() || !r.h.is_finite() || r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let px = |(x, y): (f32, f32)| {
            let (x, y) = (r.x + x * k, r.y + y * k);
            if snap {
                Point::new(x.round(), y.round())
            } else {
                Point::new(x, y)
            }
        };
        drawn
            .iter()
            .filter_map(|(xf, item)| match item {
                DrawnItem::Dot {
                    at,
                    r: radius,
                    paint,
                } => {
                    if !at.0.is_finite()
                        || !at.1.is_finite()
                        || !radius.is_finite()
                        || *radius <= 0.0
                    {
                        return None;
                    }
                    let paint = paint.to_paint(*xf, px)?;
                    let pts: Vec<Point> = (0..24)
                        .map(|i| {
                            let a = i as f32 * std::f32::consts::TAU / 24.0;
                            px(xf.apply((at.0 + radius * a.cos(), at.1 + radius * a.sin())))
                        })
                        .collect();
                    let mut p = Path::polyline(&pts);
                    p.close();
                    Some(Draw::fill(p, paint))
                }
                DrawnItem::Stroke {
                    pts,
                    closed,
                    style,
                    paint,
                } => {
                    if pts.len() < 2 || !style.width.is_finite() || style.width <= 0.0 {
                        return None;
                    }
                    let scale = k * xf.scale_factor();
                    if !scale.is_finite() || scale <= 0.0 {
                        return None;
                    }
                    let mapped: Vec<Point> = pts
                        .iter()
                        .filter(|&&(x, y)| x.is_finite() && y.is_finite())
                        .map(|&q| px(xf.apply(q)))
                        .collect();
                    if mapped.len() < 2 {
                        return None;
                    }
                    let paint = paint.to_paint(*xf, px)?;
                    let mut p = Path::polyline(&mapped);
                    if *closed {
                        p.close();
                    }
                    let dash: Vec<f32> = style
                        .dash
                        .iter()
                        .copied()
                        .filter(|d| d.is_finite() && *d >= 0.0)
                        .map(|d| d * scale)
                        .collect();
                    let dash_offset = if style.dash_offset.is_finite() {
                        style.dash_offset * scale
                    } else {
                        0.0
                    };
                    let raw_style = if dash.is_empty()
                        && style.cap == ArtCap::Butt
                        && style.join == ArtJoin::Miter
                    {
                        stroke(style.width * scale, false)
                    } else {
                        StrokeStyle {
                            width: style.width * scale,
                            cap: style.cap.to_raw(),
                            join: style.join.to_raw(),
                            dash,
                            dash_offset,
                            ..StrokeStyle::default()
                        }
                    };
                    Some(Draw::stroke(p, paint, raw_style))
                }
                DrawnItem::Fill { contours, paint } => {
                    let paint = paint.to_paint(*xf, px)?;
                    let mut p = Path::new();
                    let mut any = false;
                    for contour in contours {
                        let mut pts = contour
                            .iter()
                            .filter(|&&(x, y)| x.is_finite() && y.is_finite())
                            .map(|&q| px(xf.apply(q)));
                        let Some(first) = pts.next() else { continue };
                        p.move_to(first);
                        for q in pts {
                            p.line_to(q);
                        }
                        p.close();
                        any = true;
                    }
                    any.then(|| Draw::fill(p, paint))
                }
                DrawnItem::TransformedGlyph { ch, at, em, color } => {
                    let font = canvas_font.as_ref()?;
                    let (path, _) = outline(font, &ch.to_string(), *em)?;
                    let mapped = path.map_points(|pt| px(xf.apply((at.0 + pt.x, at.1 + pt.y))));
                    Some(Draw::fill(mapped, solid(*color)))
                }
            })
            .collect()
    })
    .size(safe_w, safe_h);
    stack(std::iter::once(canvas).chain(glyphs).collect::<Vec<_>>())
        .size(safe_w, safe_h)
        .clip()
}

/// A status lamp in `tone`.
#[must_use]
pub fn dot(t: &Tokens, tone: Tone) -> El {
    block(t.size.dot, t.size.dot).pill().fill(t.tone(tone))
}

/// A colour sample a control high and square, with a hairline edge: `color` is data (a theme
/// colour the user picked), not a role.
#[must_use]
pub fn swatch(t: &Tokens, color: Color) -> El {
    block(t.size.control, t.size.control)
        .radius(t.chrome.field.radius)
        .fill(color)
        .stroke(t.tone(Tone::Hairline), t.stroke.hairline)
}

/// A hairline rule across its parent.
#[must_use]
pub fn rule(t: &Tokens) -> El {
    block(Len::Fill, t.stroke.hairline).fill(t.tone(Tone::Hairline))
}

/// A 1px luminous horizontal 5-stop spectral gradient seam across its parent (`0.0 => c0@0`,
/// `0.20 => c0@alpha`, `0.50 => c1@alpha`, `0.80 => c2@alpha`, `1.0 => c2@0`).
#[must_use]
pub fn spectral_seam(t: &Tokens, tones: [Tone; 3], alpha: f32) -> El {
    let a = alpha.clamp(0.0, 1.0);
    let [c0, c1, c2] = tones.map(|tone| t.tone(tone));
    let key = CanvasKey::new(0x7365_616d)
        .color(c0)
        .color(c1)
        .color(c2)
        .f32(a)
        .finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let mut p = Path::new();
        p.rect(Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        });
        let mid_y = r.y + r.h * 0.5;
        let paint = linear_stops(
            Point::new(r.x, mid_y),
            Point::new(r.x + r.w, mid_y),
            &[
                (0.0, c0.with_alpha(0.0)),
                (0.20, c0.with_alpha(a)),
                (0.50, c1.with_alpha(a)),
                (0.80, c2.with_alpha(a)),
                (1.0, c2.with_alpha(0.0)),
            ],
        );
        vec![Draw::fill(p, paint)]
    })
    .w(Len::Fill)
    .h(1.0)
}

/// `children` in a column over `color`, which is data (a part's tint, a warning line), not a role.
/// Surfaces that are roles come from [`crate::container`].
#[must_use]
pub fn plate(color: Color, children: impl IntoIterator<Item = El>) -> El {
    col(children).align(Align::Stretch).fill(color)
}

/// `s` read bottom to top in the `face` at the caption size, shrunk to the micro size and then cut
/// with an ellipsis until it fits the rail it is given.
#[must_use]
pub fn vertical_label(t: &Tokens, s: &str, face: Face, tone: Tone) -> El {
    vertical_label_aligned(t, s, face, tone, false)
}

/// Like [`vertical_label`], centred vertically along the rail instead of anchored to the bottom.
#[must_use]
pub fn vertical_label_centered(t: &Tokens, s: &str, face: Face, tone: Tone) -> El {
    vertical_label_aligned(t, s, face, tone, true)
}

fn vertical_label_aligned(t: &Tokens, s: &str, face: Face, tone: Tone, centered: bool) -> El {
    let (font, label, ink) = (t.fonts.get(face).cloned(), s.to_owned(), t.tone(tone));
    let (big, small, margin, edge) = (t.text.caption, t.text.micro, t.space.m, t.space.xs);
    let key = CanvasKey::new(0x766c_6162)
        .font(font.as_ref())
        .str(&label)
        .color(ink)
        .f32(big)
        .f32(small)
        .f32(margin)
        .f32(edge)
        .bool(centered)
        .finish();
    canvas_keyed(key, move |r| {
        let Some(font) = &font else { return vec![] };
        let (mut shown, mut size) = (label.clone(), big);
        loop {
            let text = if shown.len() < label.len() {
                format!("{shown}…")
            } else {
                shown.clone()
            };
            if let Some((path, b)) = outline(font, &text, size)
                && b.w <= r.h - margin
                && b.h <= r.w - edge
            {
                // A quarter turn anticlockwise: (x, y) -> (y, -x).
                let ty = if centered {
                    r.y + (r.h + b.w) * 0.5 + b.x
                } else {
                    r.y + r.h - edge + b.x
                };
                let tx = r.x + (r.w - b.h) * 0.5 - b.y;
                return vec![Draw::fill(
                    path.map_points(|p| Point::new(p.y + tx, -p.x + ty)),
                    solid(ink),
                )];
            }
            if size > small {
                size -= 1.0;
            } else if shown.pop().is_none() {
                return vec![];
            }
        }
    })
    .grow(1.0)
    .clip()
}
