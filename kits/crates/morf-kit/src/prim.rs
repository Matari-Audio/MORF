//! Token-driven building blocks every component and design crate composes: text by type role,
//! icons centred on their ink, vector art in token tones, lamps, panels and placement.

use morf::geometry::{Point, Rect};
use morf::prelude::{
    A11y, Align, CanvasKey, Color, Draw, El, Id, IntoEl, Len, Path, block, canvas_keyed, col,
    spacer, stack, text,
};

use crate::paint::{fill_at, linear_stops, outline, solid, stroke};
use crate::tokens::{ControlStyle, Face, Ink, Tokens, Tone, Type};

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
    el.a11y(A11y::new(name, role)).focusable().id(id)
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
}

/// Vector art (a brand mark, a drawn symbol, a staff of music) in palette inks: `shapes` in a
/// `view` of `(w, h)` units, scaled evenly to fit a `size` box from its top-left corner and clipped
/// to it. Glyphs draw over the other shapes. `snap` rounds each point to a whole pixel.
#[must_use]
pub fn art(t: &Tokens, shapes: Vec<Shape>, view: (f32, f32), size: (f32, f32), snap: bool) -> El {
    let k = (size.0 / view.0.max(f32::EPSILON)).min(size.1 / view.1.max(f32::EPSILON));
    let ink = |i: Ink, alpha: f32| {
        let c = t.ink(i);
        c.with_alpha(c.0.a * alpha.clamp(0.0, 1.0))
    };
    let music = t.fonts.music.clone();
    let mut glyphs = Vec::new();
    let mut drawn: Vec<(Shape, Color)> = Vec::new();
    for s in shapes {
        match s {
            Shape::Glyph { ch, at, em, ink: i } => {
                let Some(font) = music.as_ref().filter(|f| f.face.is_some()) else {
                    continue;
                };
                let px = em * k;
                let ascent = font.face.as_deref().map_or(0.0, |f| {
                    f32::from(f.ascent.max(0)) * px / f32::from(f.units_per_em.max(1))
                });
                let (x, y) = (at.0 * k, at.1 * k);
                let (x, y) = if snap { (x.round(), y.round()) } else { (x, y) };
                glyphs.push(
                    text(ch.to_string())
                        .font(font.clone())
                        .text_size(px)
                        .fill(t.ink(i))
                        .nudge(x, y - ascent),
                );
            }
            Shape::Dot { ink: i, alpha, .. }
            | Shape::Line { ink: i, alpha, .. }
            | Shape::Fill { ink: i, alpha, .. } => {
                let c = ink(i, alpha);
                drawn.push((s, c));
            }
        }
    }
    let key = drawn
        .iter()
        .fold(
            CanvasKey::new(0x0061_7274).f32(k).bool(snap),
            |key, (s, c)| shape_key(key, s).color(*c),
        )
        .finish();
    let canvas = canvas_keyed(key, move |r| {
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
            .filter_map(|(s, c)| match s {
                Shape::Dot { at, r: radius, .. } => {
                    let pts: Vec<Point> = (0..24)
                        .map(|i| {
                            let a = i as f32 * std::f32::consts::TAU / 24.0;
                            px((at.0 + radius * a.cos(), at.1 + radius * a.sin()))
                        })
                        .collect();
                    let mut p = Path::polyline(&pts);
                    p.close();
                    Some(Draw::fill(p, solid(*c)))
                }
                Shape::Line {
                    pts, width, closed, ..
                } => {
                    let mut p = Path::polyline(&pts.iter().map(|&q| px(q)).collect::<Vec<_>>());
                    if *closed {
                        p.close();
                    }
                    Some(Draw::stroke(p, solid(*c), stroke(width * k, false)))
                }
                Shape::Fill { contours, .. } => {
                    let mut p = Path::new();
                    for contour in contours {
                        let mut pts = contour.iter().map(|&q| px(q));
                        let Some(first) = pts.next() else { continue };
                        p.move_to(first);
                        for q in pts {
                            p.line_to(q);
                        }
                        p.close();
                    }
                    Some(Draw::fill(p, solid(*c)))
                }
                Shape::Glyph { .. } => None,
            })
            .collect()
    })
    .size(size.0, size.1);
    stack(std::iter::once(canvas).chain(glyphs).collect::<Vec<_>>())
        .size(size.0, size.1)
        .clip()
}

/// Mixes a shape's geometry into `k` (its ink is keyed as the resolved colour beside it). Every field is named,
/// so a new one must be keyed before this compiles.
fn shape_key(k: CanvasKey, s: &Shape) -> CanvasKey {
    let pts = |k: CanvasKey, pts: &[(f32, f32)]| {
        pts.iter()
            .fold(k.u64(pts.len() as u64), |k, &(x, y)| k.f32(x).f32(y))
    };
    match s {
        Shape::Dot {
            at,
            r,
            ink: _,
            alpha: _,
        } => k.u64(1).f32(at.0).f32(at.1).f32(*r),
        Shape::Line {
            pts: p,
            width,
            closed,
            ink: _,
            alpha: _,
        } => pts(k.u64(2), p).f32(*width).bool(*closed),
        Shape::Fill {
            contours,
            ink: _,
            alpha: _,
        } => contours
            .iter()
            .fold(k.u64(3).u64(contours.len() as u64), |k, c| pts(k, c)),
        Shape::Glyph { ch, at, em, ink: _ } => {
            k.u64(4).u64(u64::from(*ch)).f32(at.0).f32(at.1).f32(*em)
        }
    }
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

/// Applies a [`ControlStyle`] (tonal fill, semantic radius, and policy-gated border) to `el`.
/// Surfaces default to tonal separation without redundant nested hairline `.stroke()` borders.
#[must_use]
pub fn surface(t: &Tokens, style: ControlStyle, el: El) -> El {
    let el = el
        .radius(t.radius_for(style.radius))
        .fill(t.tone(style.fill));
    match style.border.border_tone(style.radius) {
        Some(b) if t.stroke.hairline > 0.0 => el.stroke(t.tone(b), t.stroke.hairline),
        _ => el,
    }
}

/// Tight semantic heading + subtitle pair (`rhythm.pair` gap, `rhythm.group` bottom breathing
/// room) for typography-first Gestalt hierarchy without box borders.
#[must_use]
pub fn heading_pair(t: &Tokens, title: impl Into<String>, subtitle: impl Into<String>) -> El {
    let r = t.rhythm();
    let sub = subtitle.into();
    let mut items = Vec::with_capacity(2);
    items.push(
        label(t, title)
            .ty(Type::Title)
            .face(Face::Head)
            .tone(Tone::Ink)
            .el(),
    );
    if !sub.is_empty() {
        items.push(label(t, sub).ty(Type::Caption).tone(Tone::Dim).el());
    }
    col(items)
        .gap(r.pair)
        .align(Align::Stretch)
        .pad((0.0, 0.0, r.group, 0.0))
}

/// Borderless semantic section: a [`heading_pair`] above `body` controls spaced by `rhythm.peer`,
/// with `rhythm.section` trailing separation replacing structural box borders.
#[must_use]
pub fn section_group(
    t: &Tokens,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    body: impl IntoIterator<Item = El>,
) -> El {
    let r = t.rhythm();
    col([
        heading_pair(t, title, subtitle),
        col(body).gap(r.peer).align(Align::Stretch),
    ])
    .align(Align::Stretch)
    .pad((0.0, 0.0, r.section, 0.0))
}

/// A filled, padded panel of `children` in a column, styled by `t.chrome.panel`.
#[must_use]
pub fn panel(t: &Tokens, tone: Tone, children: impl IntoIterator<Item = El>) -> El {
    let s = t.chrome.panel;
    let el = col(children)
        .gap(t.space.s)
        .pad(t.space.m)
        .align(Align::Stretch)
        .radius(s.radius)
        .fill(t.tone(tone));
    match s.border {
        Some(b) if s.border_width > 0.0 => el.stroke(t.tone(b), s.border_width),
        _ => el,
    }
}

/// `s` read bottom to top in the `face` at the caption size, shrunk to the micro size and then cut
/// with an ellipsis until it fits the rail it is given.
#[must_use]
pub fn vertical_label(t: &Tokens, s: &str, face: Face, tone: Tone) -> El {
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
                let (tx, ty) = (r.x + (r.w - b.h) / 2.0 - b.y, r.y + r.h - edge + b.x);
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
