//! MORF 1's canvas call shape: `canvas(|size| vec![Draw::stroke(path, Role::Primary, 1.7)])`,
//! with `f64` points from the canvas's top-left and role paints. Roles become the current theme's
//! colours over its surface when the canvas is built; draws are offset into the canvas's rect.

use std::sync::Arc;

use morf::Color;
use morf::font::Segment;
use morf::geometry::{Gradient as NGradient, Point as NPoint};
use morf::prelude::{
    Cap, Draw as NDraw, El, Join, Paint as NPaint, Path as NPath, Rect, Role, StrokeStyle,
    canvas_sized, parse_svg_path_data,
};

use crate::roles::{self, over};
use crate::theme::Palette;

pub use morf_kit_classic_compat::{Point, Size};

#[derive(Debug, Clone, PartialEq)]
enum PathData {
    Polyline { points: Vec<Point>, closed: bool },
    Native(NPath),
}

/// A vector path, built from polylines, arcs, circles or SVG path data.
#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    data: PathData,
}

impl Default for Path {
    fn default() -> Self {
        Self {
            data: PathData::Polyline {
                points: Vec::new(),
                closed: false,
            },
        }
    }
}

impl Path {
    /// Straight segments through `points`, closed back to the first when `closed`.
    pub fn polyline(points: impl IntoIterator<Item = Point>, closed: bool) -> Self {
        Self {
            data: PathData::Polyline {
                points: points.into_iter().collect(),
                closed,
            },
        }
    }
    /// A circular arc from `start` to `end` radians around `center`.
    pub fn arc(center: Point, r: f64, start: f64, end: f64) -> Self {
        if !(r.is_finite() && r > 0.0 && start.is_finite() && end.is_finite()) {
            return Self::default();
        }
        let steps = (((end - start).abs() / std::f64::consts::TAU) * 64.0)
            .ceil()
            .clamp(2.0, 128.0) as u32;
        Self::polyline(
            (0..=steps).map(|i| {
                let a = start + (end - start) * f64::from(i) / f64::from(steps);
                Point::new(center.x + a.cos() * r, center.y + a.sin() * r)
            }),
            false,
        )
    }
    /// A circle of `r` around `center`.
    ///
    /// # Errors
    /// `r` is not a positive finite radius.
    pub fn circle(center: Point, r: f64) -> Result<Self, &'static str> {
        if !(r.is_finite() && r > 0.0) {
            return Err("radius must be positive");
        }
        Ok(Self::polyline(
            (0..64).map(|i| {
                let a = std::f64::consts::TAU * f64::from(i) / 64.0;
                Point::new(center.x + a.cos() * r, center.y + a.sin() * r)
            }),
            true,
        ))
    }
    /// Parses SVG path `d` commands (MORF 1's `Path::from_svg_data`).
    ///
    /// # Errors
    /// `data` is not valid SVG path data.
    pub fn from_svg_data(data: &str) -> Result<Self, String> {
        parse_svg_path_data(data)
            .map(|p| Self {
                data: PathData::Native(p),
            })
            .map_err(|e| format!("{e:?}"))
    }
    fn at(&self, dx: f64, dy: f64) -> NPath {
        match &self.data {
            PathData::Polyline { points, closed } => {
                let pts: Vec<NPoint> = points
                    .iter()
                    .map(|p| NPoint {
                        x: (p.x + dx) as f32,
                        y: (p.y + dy) as f32,
                    })
                    .collect();
                let mut path = NPath::polyline(&pts);
                if *closed && !pts.is_empty() {
                    path.close();
                }
                path
            }
            PathData::Native(p) => p.map_points(|q| NPoint {
                x: q.x + dx as f32,
                y: q.y + dy as f32,
            }),
        }
    }
    /// Lowers this Classic path into a native morf-next [`NPath`].
    pub fn to_native(&self) -> NPath {
        self.at(0.0, 0.0)
    }
    fn ensure_native(&mut self) -> &mut NPath {
        if !matches!(self.data, PathData::Native(_)) {
            let n = self.at(0.0, 0.0);
            self.data = PathData::Native(n);
        }
        match &mut self.data {
            PathData::Native(n) => n,
            PathData::Polyline { .. } => unreachable!(),
        }
    }
    fn pt(p: Point) -> NPoint {
        NPoint {
            x: p.x as f32,
            y: p.y as f32,
        }
    }
    pub fn move_to(mut self, p: Point) -> Self {
        self.ensure_native().move_to(Self::pt(p));
        self
    }
    pub fn line_to(mut self, p: Point) -> Self {
        self.ensure_native().line_to(Self::pt(p));
        self
    }
    pub fn quad_to(mut self, c: Point, p: Point) -> Self {
        self.ensure_native().quad_to(Self::pt(c), Self::pt(p));
        self
    }
    pub fn cubic_to(mut self, c1: Point, c2: Point, p: Point) -> Self {
        self.ensure_native()
            .cubic_to(Self::pt(c1), Self::pt(c2), Self::pt(p));
        self
    }
    pub fn close(mut self) -> Self {
        self.ensure_native().close();
        self
    }
}

/// What a draw is painted with.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Role(Role),
    Color(Color),
    /// The paint at `alpha` times its opacity.
    Faded(Box<Paint>, f32),
    /// A native `morf` paint (solid linear RGBA or multi-stop GPU gradient).
    Native(NPaint),
}

impl From<Role> for Paint {
    fn from(r: Role) -> Self {
        Self::Role(r)
    }
}
impl From<Color> for Paint {
    fn from(c: Color) -> Self {
        Self::Color(c)
    }
}
impl From<NPaint> for Paint {
    fn from(p: NPaint) -> Self {
        Self::Native(p)
    }
}

fn linear_rgba_to_color(rgba: [f32; 4]) -> Color {
    Color::from_linear_rgba(morf::theme::LinearRgba::new(
        rgba[0], rgba[1], rgba[2], rgba[3],
    ))
}

fn native_fallback_color(paint: &NPaint) -> Color {
    match paint {
        NPaint::Solid(rgba) => linear_rgba_to_color(*rgba),
        NPaint::Gradient(g) => {
            let stops = match g {
                NGradient::Linear { stops, .. }
                | NGradient::Radial { stops, .. }
                | NGradient::Conic { stops, .. }
                | NGradient::LinearEx { stops, .. }
                | NGradient::FocalRadial { stops, .. }
                | NGradient::ConicEx { stops, .. }
                | NGradient::BoxLinear { stops, .. }
                | NGradient::BoxRadial { stops, .. } => stops,
            };
            stops
                .first()
                .map_or(Color::TRANSPARENT, |s| linear_rgba_to_color(s.rgba))
        }
    }
}

fn scale_native_alpha(paint: &NPaint, alpha: f32) -> NPaint {
    paint.with_alpha(alpha)
}

impl Paint {
    /// This paint at `alpha` times its opacity.
    pub fn faded(self, alpha: f32) -> Self {
        Self::Faded(Box::new(self), alpha)
    }
    /// The colour over `under` in `p`.
    pub fn color(&self, p: &Palette, under: Color) -> Color {
        match self {
            Self::Role(r) => p.color(*r, under),
            Self::Color(c) => *c,
            Self::Faded(inner, a) => {
                let c = inner.color(p, under);
                c.with_alpha(c.0.a * a)
            }
            Self::Native(np) => native_fallback_color(np),
        }
    }
    /// Returns a resolved native paint when backed by [`Self::Native`].
    /// Object-bounding-box gradients resolve against `bounds` (`[x0, y0, x1, y1]`);
    /// pixel-space gradients translate by `(dx, dy)`.
    fn native_paint(&self, dx: f64, dy: f64, bounds: Option<[f32; 4]>) -> Option<NPaint> {
        match self {
            Self::Native(np) => Some(match bounds {
                Some(b) => {
                    np.resolve_in_rect(b[0], b[1], (b[2] - b[0]).max(1e-4), (b[3] - b[1]).max(1e-4))
                }
                None => np.resolve_in_rect(dx as f32, dy as f32, 1.0, 1.0),
            }),
            Self::Faded(inner, a) => {
                Some(scale_native_alpha(&inner.native_paint(dx, dy, bounds)?, *a))
            }
            Self::Role(_) | Self::Color(_) => None,
        }
    }
}

fn solid(c: Color) -> NPaint {
    let l = c.to_linear_rgba();
    NPaint::Solid([l.r, l.g, l.b, l.a])
}

#[derive(Debug, Clone, PartialEq)]
enum Op {
    Fill,
    Stroke(f64, Cap),
    /// A soft shadow `blur` wide, offset by `(dx, dy)`.
    Shadow(f64, (f64, f64)),
    /// Non-painting hit region (MORF 1's `Draw::hit`).
    Hit(String),
}

/// One thing a canvas paints.
#[derive(Debug, Clone, PartialEq)]
pub struct Draw {
    path: Path,
    paint: Paint,
    op: Op,
    origin: Point,
}

impl From<Arc<Path>> for Path {
    fn from(path: Arc<Path>) -> Self {
        (*path).clone()
    }
}

impl From<&Path> for Path {
    fn from(path: &Path) -> Self {
        path.clone()
    }
}

/// A shaped canvas text run with baseline at `y = 0` (MORF 1's `TextRun`).
#[derive(Debug, Clone)]
pub struct TextRun {
    pub path: Arc<Path>,
    pub advance: f64,
    pub ascent: f64,
    pub descent: f64,
    pub line_height: f64,
}

/// Shapes `text` into a vector outline [`TextRun`] with baseline at `y = 0`.
pub(crate) fn shape_text_run(font: &morf::Font, text: &str, size_px: f64) -> Option<Arc<TextRun>> {
    let face = font.face.as_deref()?;
    if face.units_per_em == 0 || !size_px.is_finite() || size_px <= 0.0 {
        return None;
    }
    let sz = size_px as f32;
    let sc = sz / f32::from(face.units_per_em);
    let shaped = face.shape_text_with_fallbacks(text, sz, &[]);
    let mut path = NPath::new();
    for (fi, g) in &shaped {
        let gface = face.face_at(*fi);
        if gface.units_per_em == 0 {
            continue;
        }
        let gsc = sz / f32::from(gface.units_per_em);
        let Ok(outline) = gface.outline_glyph(g.glyph_id) else {
            continue;
        };
        let ox = g.x_offset;
        for c in &outline.contours {
            let at = |p: morf::font::Point| NPoint::new(ox + p.x * gsc, -p.y * gsc);
            path.move_to(at(c.start));
            for seg in &c.segments {
                match *seg {
                    Segment::Line { to } => {
                        path.line_to(at(to));
                    }
                    Segment::Quad { ctrl, to } => {
                        path.quad_to(at(ctrl), at(to));
                    }
                }
            }
            path.close();
        }
    }
    let advance = shaped
        .last()
        .map_or(0.0, |(_, g)| f64::from(g.x_offset + g.x_advance));
    let ascent = f64::from(face.ascent.max(0)) * f64::from(sc);
    let descent = f64::from((-face.descent).max(0)) * f64::from(sc);
    let line_gap = f64::from(face.line_gap.max(0)) * f64::from(sc);
    Some(Arc::new(TextRun {
        path: Arc::new(Path {
            data: PathData::Native(path),
        }),
        advance,
        ascent,
        descent,
        line_height: ascent + descent + line_gap,
    }))
}

impl Draw {
    /// `path`'s outline, `width` wide.
    pub fn stroke(path: impl Into<Path>, paint: impl Into<Paint>, width: f64) -> Self {
        Self {
            path: path.into(),
            paint: paint.into(),
            op: Op::Stroke(width, Cap::Round),
            origin: Point::default(),
        }
    }
    /// `path`'s inside.
    pub fn fill(path: impl Into<Path>, paint: impl Into<Paint>) -> Self {
        Self {
            path: path.into(),
            paint: paint.into(),
            op: Op::Fill,
            origin: Point::default(),
        }
    }
    /// A soft shadow of `path`. morf-next has no blur, so it is a few fading rings.
    pub fn shadow(
        path: impl Into<Path>,
        blur: f64,
        offset: (f64, f64),
        paint: impl Into<Paint>,
    ) -> Self {
        Self {
            path: path.into(),
            paint: paint.into(),
            op: Op::Shadow(blur, offset),
            origin: Point::default(),
        }
    }
    /// A non-painting hit region (MORF 1's `Draw::hit`).
    pub fn hit(path: impl Into<Path>, tag: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            paint: Paint::Color(Color::TRANSPARENT),
            op: Op::Hit(tag.into()),
            origin: Point::default(),
        }
    }
    /// Translates the draw by `origin` within the canvas (MORF 1's `Draw::at`).
    pub const fn at(mut self, origin: Point) -> Self {
        self.origin.x += origin.x;
        self.origin.y += origin.y;
        self
    }
    /// The stroke's ends.
    pub fn cap(mut self, cap: Cap) -> Self {
        if let Op::Stroke(_, c) = &mut self.op {
            *c = cap;
        }
        self
    }
    /// Associates a hit-test tag string with this draw (MORF 1's `Draw::tag`).
    pub fn tag(self, _tag: impl Into<String>) -> Self {
        self
    }
    fn lower(
        &self,
        p: &Palette,
        under: Color,
        x: f64,
        y: f64,
        fills: &mut Vec<([f32; 4], Color)>,
        out: &mut Vec<NDraw>,
    ) {
        let (x, y) = (x + self.origin.x, y + self.origin.y);
        match &self.op {
            Op::Hit(tag) => {
                out.push(NDraw::Hit {
                    path: self.path.at(x, y),
                    tag: tag.clone(),
                });
            }
            Op::Fill => {
                let np = self.path.at(x, y);
                let bb = path_bounds(&np);
                if let Some(paint) = self.paint.native_paint(x, y, bb) {
                    if let (NPaint::Solid(rgba), Some(b)) = (&paint, bb) {
                        if rgba[3] <= 0.0 {
                            return;
                        }
                        let base = backdrop_at(fills, bb, under);
                        fills.push((b, over(linear_rgba_to_color(*rgba), base)));
                    }
                    out.push(NDraw::fill(np, paint));
                    return;
                }
                let c = self.paint.color(p, under);
                if c.0.a <= 0.0 {
                    return;
                }
                let base = backdrop_at(fills, bb, under);
                if let Some(b) = bb {
                    fills.push((b, over(c, base)));
                }
                let eff = if c.0.a < 1.0 {
                    roles::srgb_alpha_for_linear(c, base)
                } else {
                    c
                };
                out.push(NDraw::fill(np, solid(eff)));
            }
            Op::Stroke(w, cap) => {
                let np = self.path.at(x, y);
                let bb = path_bounds(&np);
                let style = StrokeStyle {
                    width: *w as f32,
                    cap: *cap,
                    ..StrokeStyle::default()
                };
                let paint = self.paint.native_paint(x, y, bb).unwrap_or_else(|| {
                    let c = self.paint.color(p, under);
                    let eff = if c.0.a < 1.0 {
                        roles::srgb_alpha_for_linear(c, under)
                    } else {
                        c
                    };
                    solid(eff)
                });
                out.push(NDraw::stroke(np, paint, style));
            }
            Op::Shadow(blur, (dx, dy)) => {
                let c = self.paint.color(p, under);
                for (width, alpha) in shadow_bands(*blur, c.0.a, under) {
                    let style = StrokeStyle {
                        width: width as f32,
                        cap: Cap::Round,
                        join: Join::Round,
                        ..StrokeStyle::default()
                    };
                    out.push(NDraw::stroke(
                        self.path.at(x + dx, y + dy),
                        solid(c.with_alpha(alpha)),
                        style,
                    ));
                }
            }
        }
    }
}

/// `erfc`, Abramowitz and Stegun 7.1.26 (error below 1.5e-7).
fn erfc(x: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let poly = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let e = poly * (-x * x).exp();
    if x >= 0.0 { e } else { 2.0 - e }
}

/// MORF 1's soft shadow outside a filled shape, as strokes over its outline from the widest
/// in: `(width, alpha)`. MORF 1 blurred the shape (vello's Gaussian, standard deviation about
/// 0.6 `blur`), so `d` px outside the edge the shadow covers `peak · erfc(d / σ√2) / 2`. Each
/// band's alpha is chosen so the stacked strokes reach that cover, then raised so that, blended
/// in linear light as morf-next blends, a dark shadow darkens `under` as much as MORF 1's sRGB
/// blend did.
fn shadow_bands(blur: f64, peak: f32, under: Color) -> Vec<(f64, f32)> {
    const BANDS: u32 = 16;
    let sigma = (blur * 0.6).max(1e-3);
    let reach = 3.0 * sigma;
    let cover = |d: f64| f64::from(peak) * 0.5 * erfc(d / (sigma * std::f64::consts::SQRT_2));
    // sRGB-space darkening of `under` by `a`, re-expressed as a linear-light alpha.
    // Floor at 0.05 linear (~0.25 sRGB) so shadows falling on raised tracks stay out of the sRGB linear toe.
    let u = under.to_linear_rgba();
    let lum = f64::from(0.2126 * u.r + 0.7152 * u.g + 0.0722 * u.b).max(0.05);
    let enc = |l: f64| f64::from(roles::encode(l as f32));
    let dec = |v: f64| f64::from(roles::decode(v as f32));
    let linear = |a: f64| 1.0 - dec(enc(lum) * (1.0 - a)) / lum;
    let mut out = Vec::new();
    let mut outer = 0.0;
    for k in (1..=BANDS).rev() {
        let d = reach * f64::from(k) / f64::from(BANDS);
        let mid = reach * (f64::from(k) - 0.5) / f64::from(BANDS);
        let want = linear(cover(mid)).clamp(0.0, 0.999);
        let alpha = 1.0 - (1.0 - want) / (1.0 - outer);
        outer = want;
        out.push((2.0 * d, alpha.clamp(0.0, 1.0) as f32));
    }
    out
}

fn backdrop_at(fills: &[([f32; 4], Color)], bb: Option<[f32; 4]>, under: Color) -> Color {
    bb.and_then(|b| {
        fills
            .iter()
            .rev()
            .find(|(o, _)| b[0] >= o[0] && b[1] >= o[1] && b[2] <= o[2] && b[3] <= o[3])
            .map(|(_, col)| *col)
    })
    .unwrap_or(under)
}

fn path_bounds(p: &NPath) -> Option<[f32; 4]> {
    let mut b = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    let _ = p.map_points(|q| {
        b = [b[0].min(q.x), b[1].min(q.y), b[2].max(q.x), b[3].max(q.y)];
        q
    });
    b[0].is_finite().then_some(b)
}

/// A canvas that paints what `draw` returns for its size.
pub fn canvas(draw: impl Fn(Size) -> Vec<Draw> + Send + Sync + 'static) -> El {
    let p = roles::current().palette;
    let fallback = p.background();
    let ground = roles::ground_slot();
    canvas_sized(move |r: Rect| {
        let under = roles::current_under()
            .or_else(|| roles::unpack_color(ground.load(std::sync::atomic::Ordering::Relaxed)))
            .unwrap_or(fallback);
        let size = Size {
            width: f64::from(r.w),
            height: f64::from(r.h),
        };
        let mut fills = Vec::new();
        let mut out = Vec::new();
        for d in draw(size) {
            d.lower(
                &p,
                under,
                f64::from(r.x),
                f64::from(r.y),
                &mut fills,
                &mut out,
            );
        }
        out
    })
}
