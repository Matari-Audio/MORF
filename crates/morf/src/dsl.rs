#![forbid(unsafe_code)]
//! Declarative MORF DSL, `Font`, fluent `El` builder, and presets.

use std::sync::Arc;

use morf_core::{Rect, Size};
use morf_geometry::vector::{BorderAlign, Draw, Gradient, Paint, Path};
pub use morf_layout::{Pin, PinAlign, PinAnchor, PinEdge};
pub use morf_theme::{AccentScope, Color, Corners, Plane, PlaneContext, PlaneRole};

pub use crate::image::{Fit, Image, ImageFilter, ImageFormat, ImageStyle, ValueToneMap};

#[derive(Debug, Clone)]
pub struct Font {
    pub face: Option<Arc<morf_font::FontFace>>,
    pub family: Arc<str>,
    pub size_px: f32,
    pub weight: u16,
}

impl PartialEq for Font {
    fn eq(&self, other: &Self) -> bool {
        let faces_eq = match (&self.face, &other.face) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.content_hash() == b.content_hash(),
            (None, None) => true,
            _ => false,
        };
        faces_eq
            && self.family == other.family
            && self.size_px == other.size_px
            && self.weight == other.weight
    }
}

impl Font {
    pub fn new(family: impl Into<String>, size_px: f32, weight: u16) -> Self {
        Self {
            face: None,
            family: Arc::from(family.into()),
            size_px,
            weight,
        }
    }
    pub fn from_bytes(name: impl Into<String>, bytes: &[u8]) -> Result<Self, String> {
        Ok(Self {
            face: Some(Arc::new(
                morf_font::FontFace::from_bytes(bytes).map_err(|e| format!("{e:?}"))?,
            )),
            family: Arc::from(name.into()),
            size_px: 14.0,
            weight: 400,
        })
    }
    #[inline]
    pub fn system_ui() -> Self {
        Self::new("system-ui", 14.0, 400)
    }
    #[inline]
    pub fn mono() -> Self {
        Self::new("monospace", 14.0, 400)
    }
    #[inline]
    pub fn with_size(mut self, px: f32) -> Self {
        self.size_px = px;
        self
    }
    #[inline]
    pub fn with_weight(mut self, weight: u16) -> Self {
        self.weight = weight;
        self
    }
    /// Chains `fallback`'s face onto this font for glyphs this face lacks (e.g. `♯`, arrows).
    pub fn with_fallback(mut self, fallback: &Self) -> Self {
        if let Some(fb) = &fallback.face {
            self.face = Some(match self.face.take() {
                Some(p) => Arc::new(p.with_fallback(Arc::clone(fb))),
                None => Arc::clone(fb),
            });
        }
        self
    }
    pub fn measure(&self, text: &str, size_px: f32, axes: &[([u8; 4], f32)]) -> Size {
        measure_text_with_face(self.face.as_deref(), text, size_px, axes)
    }

    /// Wraps this font's parsed face into a [`morf_geometry::DrawFont`] for [`morf_geometry::Draw::Text`].
    #[must_use]
    pub fn draw_font(&self) -> Option<morf_geometry::DrawFont> {
        self.face.as_ref().map(draw_font)
    }
}

/// Wraps a parsed [`morf_font::FontFace`] into a [`morf_geometry::DrawFont`] for [`morf_geometry::Draw::Text`].
#[must_use]
pub fn draw_font(face: &Arc<morf_font::FontFace>) -> morf_geometry::DrawFont {
    fn measure(
        any: &(dyn std::any::Any + Send + Sync),
        text: &str,
        size_px: f32,
        axes: &[([u8; 4], f32)],
        weight: u16,
    ) -> f32 {
        let Some(f) = any.downcast_ref::<morf_font::FontFace>() else {
            return morf_font::placement::FallbackLineMetrics::measure_width(text, size_px);
        };
        let packed = morf_font::placement::PackedAxes::pack(axes, weight);
        f.measure_text_width(text, size_px, packed.as_slice())
    }
    let mut ink_ascent = face.ink_ascent();
    let mut ink_descent = face.ink_descent();
    let mut x_min = face.x_min;
    let mut x_max = face.x_max;
    if face.units_per_em > 0 {
        for sub in face.faces().skip(1) {
            if sub.units_per_em == 0 {
                continue;
            }
            let ratio = f32::from(face.units_per_em) / f32::from(sub.units_per_em);
            let clamp_i16 = |v: f32| v.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            ink_ascent = ink_ascent.max(clamp_i16((f32::from(sub.ink_ascent()) * ratio).ceil()));
            ink_descent =
                ink_descent.min(clamp_i16((f32::from(sub.ink_descent()) * ratio).floor()));
            if sub.is_system() {
                continue;
            }
            x_min = x_min.min(clamp_i16((f32::from(sub.x_min) * ratio).floor()));
            x_max = x_max.max(clamp_i16((f32::from(sub.x_max) * ratio).ceil()));
        }
    }
    let metrics = morf_geometry::DrawFontMetrics {
        units_per_em: face.units_per_em,
        ascent: face.ascent,
        ink_ascent,
        descent: face.descent,
        ink_descent,
        x_min,
        x_max,
        line_gap: face.line_gap,
    };
    morf_geometry::DrawFont::new(Arc::clone(face), face.content_hash(), metrics, measure)
}

/// Compact UTF-8 string for [`ElKind::Text`] and [`crate::PaintCmd::Text`]: up to 22 bytes inline (0 heap allocs),
/// `Arc<str>` above 22 bytes (0 allocs on clone/replay). 24 bytes total, `#![forbid(unsafe_code)]`.
#[derive(Clone)]
pub enum TextStr {
    Inline { len: u8, buf: [u8; 22] },
    Shared(Arc<str>),
}

impl Default for TextStr {
    #[inline]
    fn default() -> Self {
        Self::Inline {
            len: 0,
            buf: [0; 22],
        }
    }
}

impl TextStr {
    #[inline]
    pub fn from_str_slice(s: &str) -> Self {
        let b = s.as_bytes();
        if b.len() <= 22 {
            let mut buf = [0u8; 22];
            buf[..b.len()].copy_from_slice(b);
            Self::Inline {
                len: b.len() as u8,
                buf,
            }
        } else {
            Self::Shared(Arc::from(s))
        }
    }
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Inline { len, buf } => {
                core::str::from_utf8(&buf[..(*len as usize).min(22)]).unwrap_or("")
            }
            Self::Shared(s) => s,
        }
    }
    #[inline]
    pub fn is_inline(&self) -> bool {
        matches!(self, Self::Inline { .. })
    }
}

macro_rules! impl_from {
    ($dst:ty: $($src:ty => |$v:pat_param| $body:expr),* $(,)?) => {
        $(impl From<$src> for $dst { #[inline] fn from($v: $src) -> Self { $body } })*
    };
}

impl core::ops::Deref for TextStr {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl AsRef<str> for TextStr {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl core::fmt::Debug for TextStr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self.as_str(), f)
    }
}
impl core::fmt::Display for TextStr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}
impl PartialEq for TextStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}
impl Eq for TextStr {}
impl PartialEq<str> for TextStr {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}
impl PartialEq<&str> for TextStr {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}
impl PartialEq<String> for TextStr {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}
impl core::hash::Hash for TextStr {
    #[inline]
    fn hash<H: core::hash::Hasher>(&self, h: &mut H) {
        self.as_str().hash(h);
    }
}
impl_from!(TextStr:
    &str => |s| Self::from_str_slice(s),
    String => |s| if s.len() <= 22 { Self::from_str_slice(&s) } else { Self::Shared(Arc::from(s)) },
    &String => |s| Self::from_str_slice(s.as_str()),
    std::borrow::Cow<'_, str> => |s| Self::from_str_slice(&s),
    Arc<str> => |s| if s.len() <= 22 { Self::from_str_slice(&s) } else { Self::Shared(s) },
    Box<str> => |s| if s.len() <= 22 { Self::from_str_slice(&s) } else { Self::Shared(Arc::from(s)) },
    char => |c| { let mut b = [0u8; 4]; Self::from_str_slice(c.encode_utf8(&mut b)) },
);

#[derive(Clone, Copy, Default)]
pub(crate) struct FastHasher(u64);
impl std::hash::Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }
    /// A whole word in one folded multiply (both halves of the 128-bit product), so map keys made of words (an
    /// interned id, a type id, a content key) hash in a few cycles with their bits spread high and low.
    #[inline]
    fn write_u64(&mut self, x: u64) {
        let m = u128::from(self.0 ^ x) * 0x9e37_79b9_7f4a_7c15;
        self.0 = (m as u64) ^ ((m >> 64) as u64);
    }
    #[inline]
    fn write_usize(&mut self, x: usize) {
        self.write_u64(x as u64);
    }
    #[inline]
    fn write_u32(&mut self, x: u32) {
        self.write_u64(u64::from(x));
    }
}
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct FastBuildHasher;
impl std::hash::BuildHasher for FastBuildHasher {
    type Hasher = FastHasher;
    #[inline]
    fn build_hasher(&self) -> FastHasher {
        FastHasher(0xcbf2_9ce4_8422_2325)
    }
}
pub(crate) type FastMap<K, V> = std::collections::HashMap<K, V, FastBuildHasher>;

const TEXT_CACHE_CAP: usize = 2048;
struct MeasureEntry {
    hash: u64,
    face_hash: u64,
    size_bits: u32,
    axes: Box<[([u8; 4], u32)]>,
    text: Box<str>,
    size: Size,
}
struct TextMeasureCache {
    slots: Vec<Option<MeasureEntry>>,
    len: usize,
}
impl TextMeasureCache {
    fn new() -> Self {
        Self {
            slots: (0..TEXT_CACHE_CAP).map(|_| None).collect(),
            len: 0,
        }
    }
    #[inline]
    fn get(
        &self,
        hash: u64,
        fh: u64,
        sb: u32,
        text: &str,
        axes: &[([u8; 4], f32)],
    ) -> Option<Size> {
        let mut idx = (hash as usize) & (TEXT_CACHE_CAP - 1);
        while let Some(e) = &self.slots[idx] {
            if e.hash == hash
                && e.face_hash == fh
                && e.size_bits == sb
                && e.text.as_ref() == text
                && e.axes.len() == axes.len()
                && e.axes
                    .iter()
                    .zip(axes)
                    .all(|(&(et, ev), &(at, av))| et == at && ev == f32_bits(av))
            {
                return Some(e.size);
            }
            idx = (idx + 1) & (TEXT_CACHE_CAP - 1);
        }
        None
    }
    fn insert(&mut self, entry: MeasureEntry) {
        if self.len >= TEXT_CACHE_CAP / 2 {
            self.slots.fill_with(|| None);
            self.len = 0;
        }
        let mut idx = (entry.hash as usize) & (TEXT_CACHE_CAP - 1);
        while self.slots[idx].is_some() {
            idx = (idx + 1) & (TEXT_CACHE_CAP - 1);
        }
        self.slots[idx] = Some(entry);
        self.len += 1;
    }
}

#[inline]
pub(crate) fn f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

#[inline]
fn hash_text_key(face_hash: u64, size_bits: u32, text: &str, axes: &[([u8; 4], f32)]) -> u64 {
    let mut k = CanvasKey::new(face_hash)
        .u64(u64::from(size_bits))
        .str(text);
    for &(tag, val) in axes {
        k = k
            .u64(u64::from(u32::from_le_bytes(tag)))
            .u64(u64::from(f32_bits(val)));
    }
    k.finish()
}

thread_local! {
    static TEXT_MEASURE_CACHE: std::cell::RefCell<TextMeasureCache> =
        std::cell::RefCell::new(TextMeasureCache::new());
}

pub(crate) fn measure_text_with_face(
    face: Option<&morf_font::FontFace>,
    text: &str,
    size_px: f32,
    axes: &[([u8; 4], f32)],
) -> Size {
    if !size_px.is_finite() || size_px <= 0.0 {
        return Size::new(0.0, 0.0);
    }
    let Some(face) = face else {
        return Size::new(text.chars().count() as f32 * size_px * 0.56, size_px * 1.25);
    };
    let (fh, sb) = (face.content_hash(), f32_bits(size_px));
    let hash = hash_text_key(fh, sb, text, axes);
    if let Some(hit) = TEXT_MEASURE_CACHE.with(|c| c.borrow().get(hash, fh, sb, text, axes)) {
        return hit;
    }
    let axis_pairs: Vec<(&str, f32)> = axes
        .iter()
        .filter_map(|(tag, val)| std::str::from_utf8(tag).ok().map(|s| (s, *val)))
        .collect();
    let w = face.measure_text_width(text, size_px, &axis_pairs).max(0.0);
    let h = if face.units_per_em > 0 {
        ((f32::from(face.ascent) - f32::from(face.descent) + f32::from(face.line_gap.max(0)))
            * (size_px / f32::from(face.units_per_em)))
        .max(size_px)
    } else {
        size_px * 1.25
    };
    let out = Size::new(w, h);
    let entry = MeasureEntry {
        hash,
        face_hash: fh,
        size_bits: sb,
        axes: axes.iter().map(|&(t, v)| (t, f32_bits(v))).collect(),
        text: text.into(),
        size: out,
    };
    TEXT_MEASURE_CACHE.with(|c| c.borrow_mut().insert(entry));
    out
}

pub use morf_interact::Id;

pub use morf_core::A11yRole;

/// Keyboard focus without a name, for a component that builds names only while a screen reader is
/// attached ([`crate::Ui::accessibility`]). Everything else uses [`El::control`].
pub trait Focus {
    #[must_use]
    fn focusable(self) -> Self;
}
impl Focus for El {
    #[inline]
    fn focusable(mut self) -> Self {
        self.focusable = true;
        self
    }
}

/// How a screen reader announces an element: its name, what it is and its value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct A11y {
    pub name: String,
    pub role: A11yRole,
    pub value: Option<String>,
}
impl A11y {
    #[inline]
    pub fn new(name: impl Into<String>, role: impl Into<A11yRole>) -> Self {
        Self {
            name: name.into(),
            role: role.into(),
            value: None,
        }
    }
    #[inline]
    #[must_use]
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Background,
    Surface,
    Raised,
    Field,
    Level(i32),
    Lift(i32),
    Primary,
    Secondary,
    Tertiary,
    Accent,
    Success,
    Warning,
    Danger,
    Ink,
    Dim,
    /// The surface of the plane the element sits on.
    Plane,
    /// [`Self::Plane`] washed toward the ink by `n / 255`: hover and press feedback.
    Wash(u8),
    /// The inherited accent's fill washed away from its label by `n / 255`.
    AccentWash(u8),
    /// The inherited accent as text.
    AccentText,
    /// Text on the inherited accent's fill.
    OnAccent,
    /// A neutral boundary at 3:1 on every plane.
    Edge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpacingToken {
    Xs,
    S,
    M,
    L,
    Xl,
}
impl SpacingToken {
    #[inline]
    pub const fn px(self) -> f32 {
        match self {
            Self::Xs => 4.0,
            Self::S => 8.0,
            Self::M => 12.0,
            Self::L => 16.0,
            Self::Xl => 24.0,
        }
    }
}
pub use SpacingToken::{L, M, S, Xl, Xs};
pub const XS: SpacingToken = SpacingToken::Xs;
pub const XL: SpacingToken = SpacingToken::Xl;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PxVal(pub f32);
impl_from!(PxVal: f32 => |v| Self(v), f64 => |v| Self(v as f32), i32 => |v| Self(v as f32), u32 => |v| Self(v as f32), SpacingToken => |t| Self(t.px()));

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Len {
    Px(f32),
    Fill,
    #[default]
    Fit,
    Pct(f32),
    Container(f32),
    Clamp {
        min: f32,
        pct: f32,
        max: f32,
    },
}
impl_from!(Len: f32 => |v| Self::Px(v), i32 => |v| Self::Px(v as f32), f64 => |v| Self::Px(v as f32), SpacingToken => |t| Self::Px(t.px()));

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrack {
    Px(f32),
    Fr(f32),
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Padding(pub [f32; 4]);
impl Padding {
    #[inline]
    pub const fn all(v: f32) -> Self {
        Self([v, v, v, v])
    }
    #[inline]
    pub const fn xy(x: f32, y: f32) -> Self {
        Self([y, x, y, x])
    }
    #[inline]
    pub const fn trbl(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self([top, right, bottom, left])
    }
}
impl_from!(Padding:
    SpacingToken => |t| Self::all(t.px()), f32 => |v| Self::all(v), i32 => |v| Self::all(v as f32),
    (f32, f32) => |(x, y)| Self::xy(x, y), (i32, i32) => |(x, y)| Self::xy(x as f32, y as f32),
    (SpacingToken, SpacingToken) => |(x, y)| Self::xy(x.px(), y.px()),
    (f32, f32, f32, f32) => |(t, r, b, l)| Self::trbl(t, r, b, l),
);

#[derive(Debug, Clone, PartialEq)]
pub enum Fill {
    Role(Role),
    Color(Color),
    Paint(Box<Paint>),
}
impl_from!(Fill: Role => |r| Self::Role(r), Color => |c| Self::Color(c), Paint => |p| Self::Paint(Box::new(p)), Gradient => |g| Self::Paint(Box::new(Paint::Gradient(g))));

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Radius {
    Px(f32),
    Pill,
    Corners([f32; 4]),
}
impl_from!(Radius: f32 => |v| Self::Px(v), i32 => |v| Self::Px(v as f32), [f32; 4] => |c| Self::Corners(c));

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowSpec {
    pub offset: [f32; 2],
    pub blur: f32,
    pub spread: f32,
    pub color: Fill,
    pub inset: bool,
}

impl ShadowSpec {
    #[inline]
    pub fn drop(offset: [f32; 2], blur: f32, spread: f32, color: impl Into<Fill>) -> Self {
        Self {
            offset,
            blur,
            spread,
            color: color.into(),
            inset: false,
        }
    }
    #[inline]
    pub fn inset(offset: [f32; 2], blur: f32, spread: f32, color: impl Into<Fill>) -> Self {
        Self {
            offset,
            blur,
            spread,
            color: color.into(),
            inset: true,
        }
    }
    /// Soft drop shadow below the box, quarter-strength black (MORF 1 `Shadow::soft`).
    #[inline]
    pub fn soft(blur: f32) -> Self {
        Self {
            offset: [0.0, blur * 0.5],
            blur,
            spread: 0.0,
            color: Fill::Color(Color::oklcha(0.0, 0.0, 0.0, 0.25)),
            inset: false,
        }
    }
    /// Centred halo shadow around the box (MORF 1 `Shadow::halo`).
    #[inline]
    pub fn halo(blur: f32) -> Self {
        Self {
            offset: [0.0, 0.0],
            blur,
            spread: 0.0,
            color: Fill::Color(Color::oklcha(0.0, 0.0, 0.0, 0.25)),
            inset: false,
        }
    }
}

/// Elevation steps represented as contact + ambient shadow pairs (MORF 1 parity).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Elevation {
    #[default]
    Flat,
    Raised,
    Floating,
    Halo,
}

impl Elevation {
    /// The contact and ambient shadow pair for this elevation step.
    pub fn shadows(self) -> &'static [ShadowSpec] {
        const fn cast(blur: f32, dy: f32, a: f32) -> ShadowSpec {
            ShadowSpec {
                offset: [0.0, dy],
                blur,
                spread: 0.0,
                color: Fill::Color(Color::oklcha(0.0, 0.0, 0.0, a)),
                inset: false,
            }
        }
        static RAISED: [ShadowSpec; 2] = [cast(2.0, 1.0, 0.30), cast(8.0, 4.0, 0.18)];
        static FLOATING: [ShadowSpec; 2] = [cast(4.0, 2.0, 0.34), cast(24.0, 12.0, 0.26)];
        static HALO: [ShadowSpec; 2] = [cast(2.0, 0.0, 0.30), cast(8.0, 0.0, 0.18)];
        match self {
            Self::Flat => &[],
            Self::Raised => &RAISED,
            Self::Floating => &FLOATING,
            Self::Halo => &HALO,
        }
    }
}

/// Horizontal gradient border across an element's frame (MORF 1 `BorderRamp`).
#[derive(Debug, Clone, PartialEq)]
pub struct BorderRamp {
    pub align: BorderAlign,
    pub from: (Fill, f32),
    pub to: (Fill, f32),
    pub start: f32,
    pub end: f32,
}

impl BorderRamp {
    #[inline]
    #[must_use]
    pub fn horizontal(
        from: (impl Into<Fill>, impl Into<PxVal>),
        to: (impl Into<Fill>, impl Into<PxVal>),
    ) -> Self {
        Self {
            align: BorderAlign::Inside,
            from: (from.0.into(), from.1.into().0),
            to: (to.0.into(), to.1.into().0),
            start: 0.0,
            end: 1.0,
        }
    }
    #[inline]
    #[must_use]
    pub fn align(mut self, align: BorderAlign) -> Self {
        self.align = align;
        self
    }
    #[inline]
    #[must_use]
    pub fn transition(mut self, start: impl Into<PxVal>, end: impl Into<PxVal>) -> Self {
        self.start = start.into().0;
        self.end = end.into().0;
        self
    }
}

/// Allocation-free shadow storage for up to 2 shadows (single shadows and every 2-shadow
/// [`Elevation`] preset); spills to `Vec` only for 3+.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum ShadowList {
    #[default]
    Empty,
    One(ShadowSpec),
    Two([ShadowSpec; 2]),
    Many(Vec<ShadowSpec>),
}

impl ShadowList {
    #[inline]
    pub fn as_slice(&self) -> &[ShadowSpec] {
        match self {
            Self::Empty => &[],
            Self::One(s) => core::slice::from_ref(s),
            Self::Two(s) => s,
            Self::Many(v) => v,
        }
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [ShadowSpec] {
        match self {
            Self::Empty => &mut [],
            Self::One(s) => core::slice::from_mut(s),
            Self::Two(s) => s,
            Self::Many(v) => v,
        }
    }
    #[inline]
    pub fn iter(&self) -> core::slice::Iter<'_, ShadowSpec> {
        self.as_slice().iter()
    }
    #[inline]
    pub fn is_inline(&self) -> bool {
        !matches!(self, Self::Many(_))
    }
    pub fn push(&mut self, s: ShadowSpec) {
        match core::mem::take(self) {
            Self::Empty => *self = Self::One(s),
            Self::One(a) => *self = Self::Two([a, s]),
            Self::Two([a, b]) => *self = Self::Many(vec![a, b, s]),
            Self::Many(mut v) => {
                v.push(s);
                *self = Self::Many(v);
            }
        }
    }
}

impl core::ops::Deref for ShadowList {
    type Target = [ShadowSpec];
    #[inline]
    fn deref(&self) -> &[ShadowSpec] {
        self.as_slice()
    }
}

impl<'a> IntoIterator for &'a ShadowList {
    type Item = &'a ShadowSpec;
    type IntoIter = core::slice::Iter<'a, ShadowSpec>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl FromIterator<ShadowSpec> for ShadowList {
    fn from_iter<T: IntoIterator<Item = ShadowSpec>>(iter: T) -> Self {
        let mut out = Self::Empty;
        for s in iter {
            out.push(s);
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StyleExtra {
    pub stroke: Option<Fill>,
    pub stroke_width: Option<f32>,
    pub border_align: Option<BorderAlign>,
    pub border_ramp: Option<BorderRamp>,
    pub squircle_n: Option<f32>,
    pub shadows: Option<ShadowList>,
    pub backdrop_blur: Option<f32>,
    pub image_fit: Option<Fit>,
    pub image_filter: Option<ImageFilter>,
    pub image_tint: Option<Fill>,
    pub image_nine_slice: Option<[f32; 4]>,
    /// A custom fill drawn in place of `fill` ([`El::shader`]).
    pub shader: Option<crate::shader::ShaderPaint>,
    pub opacity: Option<f32>,
    pub blend: Option<crate::BlendMode>,
    pub alpha_mask: Option<Paint>,
    pub effects: Option<crate::EffectChain>,
    pub backdrop_effects: Option<crate::EffectChain>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Style {
    pub fill: Option<Fill>,
    pub radius: Option<Radius>,
    pub extra: Option<Box<StyleExtra>>,
}

macro_rules! impl_style_builders {
    ($s:ident => $st:expr) => {
        #[inline] pub fn fill(mut $s, f: impl Into<Fill>) -> Self { ($st).fill = Some(f.into()); $s }
        #[inline] pub fn fill_paint(mut $s, p: Paint) -> Self { ($st).fill = Some(Fill::Paint(take_paint(p))); $s }
        #[inline] pub fn fill_gradient(mut $s, g: Gradient) -> Self { ($st).fill = Some(Fill::Paint(take_paint(Paint::Gradient(g)))); $s }
        #[inline] pub fn stroke(mut $s, st: impl Into<Fill>, width: impl Into<PxVal>) -> Self {
            let e = ($st).extra_mut(); e.stroke = Some(st.into()); e.stroke_width = Some(width.into().0); $s
        }
        #[inline] pub fn no_stroke(mut $s) -> Self {
            if let Some(e) = ($st).extra.as_deref_mut() { e.stroke = None; e.stroke_width = None; e.border_ramp = None; }
            $s
        }
        #[inline] pub fn border_align(mut $s, v: BorderAlign) -> Self { ($st).extra_mut().border_align = Some(v); $s }
        #[inline] pub fn border_ramp(mut $s, v: BorderRamp) -> Self { ($st).extra_mut().border_ramp = Some(v); $s }
        #[inline] pub fn fit(mut $s, v: Fit) -> Self { ($st).extra_mut().image_fit = Some(v); $s }
        #[inline] pub fn filter(mut $s, v: ImageFilter) -> Self { ($st).extra_mut().image_filter = Some(v); $s }
        #[inline] pub fn tint(mut $s, v: impl Into<Fill>) -> Self { ($st).extra_mut().image_tint = Some(v.into()); $s }
        #[inline] pub fn nine_slice(mut $s, v: [f32; 4]) -> Self { ($st).extra_mut().image_nine_slice = Some(v); $s }
        #[inline] pub fn radius(mut $s, v: impl Into<Radius>) -> Self { ($st).radius = Some(v.into()); $s }
        #[inline] pub fn radii(mut $s, tl: f32, tr: f32, br: f32, bl: f32) -> Self { ($st).radius = Some(Radius::Corners([tl, tr, br, bl])); $s }
        #[inline] pub fn squircle(mut $s, v: f32) -> Self { ($st).extra_mut().squircle_n = Some(v); $s }
        #[inline] pub fn pill(mut $s) -> Self { ($st).radius = Some(Radius::Pill); $s }
        #[inline] pub fn backdrop_blur(mut $s, v: impl Into<PxVal>) -> Self { ($st).extra_mut().backdrop_blur = Some(v.into().0); $s }
        #[inline] pub fn opacity(mut $s, v: f32) -> Self { ($st).extra_mut().opacity = Some(v); $s }
        #[inline] pub fn blend(mut $s, v: crate::BlendMode) -> Self { ($st).extra_mut().blend = Some(v); $s }
        #[inline] pub fn alpha_mask(mut $s, v: Paint) -> Self { ($st).extra_mut().alpha_mask = Some(v); $s }
        #[inline] pub fn effect(mut $s, v: crate::Effect) -> Self { ($st).extra_mut().effects.get_or_insert_with(crate::EffectChain::new).effects.push(v); $s }
        #[inline] pub fn effects(mut $s, v: crate::EffectChain) -> Self { ($st).extra_mut().effects = Some(v); $s }
        #[inline] pub fn backdrop_effect(mut $s, v: crate::Effect) -> Self { ($st).extra_mut().backdrop_effects.get_or_insert_with(crate::EffectChain::new).effects.push(v); $s }
        #[inline] pub fn backdrop_effects(mut $s, v: crate::EffectChain) -> Self { ($st).extra_mut().backdrop_effects = Some(v); $s }
        #[inline] pub fn shadow(mut $s, ox: f32, oy: f32, blur: f32, spread: f32, color: impl Into<Fill>) -> Self {
            ($st).extra_mut().shadows.get_or_insert_with(ShadowList::default).push(ShadowSpec::drop([ox, oy], blur, spread, color)); $s
        }
        #[inline] pub fn inset_shadow(mut $s, ox: f32, oy: f32, blur: f32, spread: f32, color: impl Into<Fill>) -> Self {
            ($st).extra_mut().shadows.get_or_insert_with(ShadowList::default).push(ShadowSpec::inset([ox, oy], blur, spread, color)); $s
        }
        #[inline] pub fn shadows(mut $s, v: impl IntoIterator<Item = ShadowSpec>) -> Self { ($st).extra_mut().shadows = Some(v.into_iter().collect()); $s }
        #[inline] pub fn elevation(self, e: Elevation) -> Self { self.shadows(e.shadows().iter().cloned()) }
    };
}

macro_rules! merge_opts {
    ($dst:expr, $src:expr, $($f:ident),* $(,)?) => { $(if $src.$f.is_some() { $dst.$f = $src.$f; })* };
}

macro_rules! style_extra_fields {
    ($m:ident, $d:expr, $s:expr) => {
        $m!(
            $d,
            $s,
            stroke,
            stroke_width,
            border_align,
            border_ramp,
            squircle_n,
            shadows,
            backdrop_blur,
            image_fit,
            image_filter,
            image_tint,
            image_nine_slice,
            shader,
            opacity,
            blend,
            alpha_mask,
            effects,
            backdrop_effects
        )
    };
}

macro_rules! merge_ref_opts {
    ($d:expr, $s:expr, $($f:ident),* $(,)?) => { $(clone_into_opt(&mut $d.$f, &$s.$f);)* };
}

impl Style {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }
    #[inline]
    pub fn extra_mut(&mut self) -> &mut StyleExtra {
        self.extra
            .get_or_insert_with(|| pool_take(&STYLE_EXTRA_POOL))
    }
    #[inline]
    pub fn stroke_fill(&self) -> Option<&Fill> {
        self.extra.as_ref().and_then(|e| e.stroke.as_ref())
    }
    #[inline]
    pub fn take_stroke(&mut self) -> Option<Fill> {
        self.extra.as_mut().and_then(|e| e.stroke.take())
    }
    #[inline]
    pub fn set_stroke(&mut self, fill: Fill) {
        self.extra_mut().stroke = Some(fill);
    }
    impl_style_builders!(self => self);

    pub fn merge(mut self, other: Style) -> Self {
        merge_opts!(self, other, fill, radius);
        if let Some(oe) = other.extra {
            let e = self.extra_mut();
            style_extra_fields!(merge_opts, e, oe);
        }
        self
    }

    pub(crate) fn merge_ref(&mut self, other: &Style) {
        clone_into_opt(&mut self.fill, &other.fill);
        if other.radius.is_some() {
            self.radius = other.radius;
        }
        if let Some(oe) = &other.extra {
            let e = self.extra_mut();
            style_extra_fields!(merge_ref_opts, e, oe);
        }
    }

    #[inline]
    pub(crate) fn copy_from(&mut self, src: &Style) {
        self.fill.clone_from(&src.fill);
        self.radius = src.radius;
        copy_pooled_box(
            &mut self.extra,
            &src.extra,
            &STYLE_EXTRA_POOL,
            recycle_style_extra,
        );
    }

    #[inline]
    pub(crate) fn has_overrides(&self) -> bool {
        self.fill.is_some() || self.radius.is_some() || self.extra.is_some()
    }
}

#[inline]
fn clone_into_opt<T: Clone>(dst: &mut Option<T>, src: &Option<T>) {
    if let Some(s) = src {
        match dst {
            Some(d) => d.clone_from(s),
            None => *dst = Some(s.clone()),
        }
    }
}

#[inline]
fn copy_pooled_box<T: Clone + Default + 'static>(
    dst: &mut Option<Box<T>>,
    src: &Option<Box<T>>,
    pool: &'static std::thread::LocalKey<std::cell::RefCell<Vec<Box<T>>>>,
    recycle: fn(Box<T>),
) {
    match (dst, src) {
        (Some(d), Some(s)) => d.clone_from(s),
        (d @ None, Some(s)) => {
            let mut b = pool_take(pool);
            b.clone_from(s);
            *d = Some(b);
        }
        (d, None) => {
            if let Some(old) = d.take() {
                recycle(old);
            }
        }
    }
}

#[inline]
pub fn divider_hairline() -> El {
    block(Len::Fill, Len::Px(1.0)).fill(Role::Dim)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
    Stretch,
    Baseline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
}

impl From<TextAlign> for morf_font::placement::TextAlignMode {
    #[inline]
    fn from(a: TextAlign) -> Self {
        match a {
            TextAlign::Start => Self::Start,
            TextAlign::Center => Self::Center,
            TextAlign::End => Self::End,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

pub use morf_os::native_window::NativeCursor as Cursor;

#[derive(Clone)]
pub struct SizedCanvas(pub Arc<dyn Fn(Rect) -> Vec<Draw> + Send + Sync>);
impl std::fmt::Debug for SizedCanvas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SizedCanvas(..)")
    }
}

/// Custom closed outline shape in local logical coordinates (`(0, 0)..(size.w, size.h)`), driving an
/// element's fill, stroke, `.clip()` mask, and pointer hit-testing. Use opposite contour winding for holes.
#[derive(Clone)]
pub enum Outline {
    Path(Arc<Path>),
    Sized(Arc<dyn Fn(Size) -> Path + Send + Sync>),
}

impl std::fmt::Debug for Outline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Outline(..)")
    }
}

impl Outline {
    /// Resolves this outline into local-space geometry for an element of laid-out `size`.
    #[must_use]
    pub fn resolve(&self, size: Size) -> Path {
        match self {
            Self::Path(p) => (**p).clone(),
            Self::Sized(f) => f(size),
        }
    }
}

/// Accepts either a fixed [`Path`] or a layout-sized closure `Fn(Size) -> Path` for [`El::outline`].
pub trait IntoOutline {
    fn into_outline(self) -> Outline;
}
impl IntoOutline for Path {
    #[inline]
    fn into_outline(self) -> Outline {
        Outline::Path(Arc::new(self))
    }
}
impl IntoOutline for Arc<Path> {
    #[inline]
    fn into_outline(self) -> Outline {
        Outline::Path(self)
    }
}
impl IntoOutline for Outline {
    #[inline]
    fn into_outline(self) -> Outline {
        self
    }
}
impl<F: Fn(Size) -> Path + Send + Sync + 'static> IntoOutline for F {
    #[inline]
    fn into_outline(self) -> Outline {
        Outline::Sized(Arc::new(self))
    }
}

/// `Keyed(key, f)`: drawn by `f` like `Sized`, but kept across frames while `key` and the rect stay the same
/// ([`canvas_keyed`]).
#[derive(Debug, Clone)]
pub enum CanvasContent {
    Fixed(Vec<Draw>),
    Unit(Vec<Draw>),
    Sized(SizedCanvas),
    Keyed(u64, SizedCanvas),
}

/// Builds a [`canvas_keyed`] key from everything a drawing reads: each call mixes one value into the key.
/// Floats mix by their bits, so `0.0` and `-0.0` are different keys (a redraw, never a stale drawing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct CanvasKey(u64);
impl CanvasKey {
    #[inline]
    pub(crate) const fn raw(seed: u64) -> Self {
        Self(seed)
    }
    #[inline]
    pub const fn opt_f32(self, v: Option<f32>) -> Self {
        match v {
            Some(x) => self.u64(1).f32(x),
            None => self.u64(0),
        }
    }
    #[inline]
    pub(crate) fn f32_norm(self, v: f32) -> Self {
        self.u64(u64::from(f32_bits(v)))
    }
    #[inline]
    pub(crate) fn opt_f32_norm(self, v: Option<f32>) -> Self {
        match v {
            Some(x) => self.u64(1).f32_norm(x),
            None => self.u64(0),
        }
    }
    /// A key seeded with `tag`, which tells drawings of different kinds apart.
    pub const fn new(tag: u64) -> Self {
        Self(0x2545_f491_4f6c_dd1d ^ tag)
    }
    pub const fn u64(self, v: u64) -> Self {
        Self((self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95))
    }
    pub const fn f32(self, v: f32) -> Self {
        self.u64(v.to_bits() as u64)
    }
    pub const fn bool(self, v: bool) -> Self {
        self.u64(v as u64)
    }
    pub const fn color(self, c: Color) -> Self {
        self.f32(c.0.l).f32(c.0.c).f32(c.0.h).f32(c.0.a)
    }
    pub const fn opt_color(self, c: Option<Color>) -> Self {
        match c {
            Some(c) => self.u64(1).color(c),
            None => self.u64(0),
        }
    }
    #[inline]
    pub(crate) fn bytes(self, bs: &[u8]) -> Self {
        let mut k = self.u64(bs.len() as u64);
        let (words, tail) = bs.as_chunks::<8>();
        for w in words {
            k = k.u64(u64::from_le_bytes(*w));
        }
        if !tail.is_empty() {
            let mut b = [0u8; 8];
            b[..tail.len()].copy_from_slice(tail);
            k = k.u64(u64::from_le_bytes(b));
        }
        k
    }
    /// Length first, so `("ab", "c")` and `("a", "bc")` mix to different keys.
    pub fn str(self, s: &str) -> Self {
        self.bytes(s.as_bytes())
    }
    pub(crate) fn len(self, l: Len) -> Self {
        match l {
            Len::Px(v) => self.u64(1).f32_norm(v),
            Len::Fill => self.u64(2),
            Len::Fit => self.u64(3),
            Len::Pct(v) => self.u64(4).f32_norm(v),
            Len::Container(v) => self.u64(5).f32_norm(v),
            Len::Clamp { min, pct, max } => self.u64(6).f32_norm(min).f32_norm(pct).f32_norm(max),
        }
    }
    /// A font by its face's content, family, size and weight.
    pub fn font(self, f: Option<&Font>) -> Self {
        match f {
            Some(f) => self
                .u64(1)
                .u64(f.face.as_ref().map_or(0, |x| x.content_hash()))
                .str(&f.family)
                .f32(f.size_px)
                .u64(u64::from(f.weight)),
            None => self.u64(0),
        }
    }
    pub fn of(self, v: &impl std::hash::Hash) -> Self {
        let mut h = std::hash::DefaultHasher::new();
        v.hash(&mut h);
        self.u64(std::hash::Hasher::finish(&h))
    }
    #[must_use]
    pub const fn finish(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone)]
pub enum ElKind {
    Col,
    Row,
    Stack,
    Grid(usize),
    Fits,
    Block,
    Spacer,
    Text(TextStr),
    Icon(char),
    Image(Image),
    Canvas(CanvasContent),
    Memo(u64, u64),
    GeometryLane(crate::geometry_lane::LaneId),
}

/// Which axis (or axes) a scroll container scrolls along.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollAxis {
    /// Default axis for the container kind: `Horizontal` on non-wrapping `Row`, `Both` on `Stack`/`Block`,
    /// and `Vertical` on `Col`, `Grid`, and wrapping `Row`.
    #[default]
    Auto,
    Vertical,
    Horizontal,
    Both,
}

#[derive(Debug, Clone, Default)]
pub struct ElRare {
    pub min_w: Option<f32>,
    pub min_h: Option<f32>,
    pub max_w: Option<f32>,
    pub max_h: Option<f32>,
    pub text_size: Option<f32>,
    pub text_align: TextAlign,
    pub wrap_text: bool,
    pub max_lines: Option<usize>,
    pub scroll_key: Option<u64>,
    pub scroll_axis: ScrollAxis,
    pub wrap: bool,
    pub aspect: Option<f32>,
    pub weld_k: Option<f32>,
    pub cursor: Option<Cursor>,
    pub centered: bool,
    pub font: Option<Font>,
    pub axes: Vec<([u8; 4], f32)>,
    pub overlay_pos: Option<(f32, f32)>,
    pub pin_to: Option<Pin>,
    pub min_col: Option<f32>,
    pub grid_tracks: Vec<GridTrack>,
    pub reserve: Option<String>,
    pub reserve_all: Vec<String>,
    pub line_gap: Option<f32>,
    pub rotation: Option<f32>,
    pub no_scrollbar: bool,
    pub layout_spring: Option<(f32, f32)>,
    pub anchor: Option<(Align, Align)>,
    pub union_weld: bool,
    pub concave_radius: Option<f32>,
    pub nudge: (f32, f32),
    pub outline: Option<Outline>,
    pub capture_buttons: Option<morf_interact::Buttons>,
    pub pass_through_buttons: Option<morf_interact::Buttons>,
}

#[derive(Debug, Clone)]
pub struct El {
    pub kind: ElKind,
    pub id: Option<Id>,
    pub children: Vec<El>,
    pub style: Style,
    pub gap: f32,
    pub pad: [f32; 4],
    pub width: Len,
    pub height: Len,
    pub grow: f32,
    pub shrink: f32,
    pub basis: Option<f32>,
    pub align: Option<Align>,
    pub align_self: Option<Align>,
    pub justify: Option<Justify>,
    pub scroll: bool,
    pub clip: bool,
    pub disabled: bool,
    pub focusable: bool,
    pub pass_through: bool,
    pub overlay: bool,
    pub plane: PlaneRole,
    pub accent: Option<AccentScope>,
    pub tip: Option<String>,
    pub a11y: Option<Box<A11y>>,
    pub rare: Option<Box<ElRare>>,
}

macro_rules! el_bools { ($($f:ident),*) => { $(#[inline] pub fn $f(mut self) -> Self { self.$f = true; self })* }; }
macro_rules! el_rare_bools { ($($f:ident),*) => { $(#[inline] pub fn $f(mut self) -> Self { self.rare_mut().$f = true; self })* }; }
macro_rules! el_rare_px { ($($f:ident),*) => { $(#[inline] pub fn $f(mut self, v: impl Into<PxVal>) -> Self { self.rare_mut().$f = Some(v.into().0); self })* }; }
macro_rules! el_rare_opt { ($($m:ident => $f:ident : $t:ty),*) => { $(#[inline] pub fn $m(mut self, v: $t) -> Self { self.rare_mut().$f = Some(v); self })* }; }

impl El {
    #[inline]
    pub fn new(kind: ElKind) -> Self {
        Self {
            kind,
            id: None,
            children: Vec::new(),
            style: Style::default(),
            gap: 0.0,
            pad: [0.0; 4],
            width: Len::Fit,
            height: Len::Fit,
            grow: 0.0,
            shrink: 1.0,
            basis: None,
            align: None,
            align_self: None,
            justify: None,
            scroll: false,
            clip: false,
            disabled: false,
            focusable: false,
            pass_through: false,
            overlay: false,
            plane: PlaneRole::Inherit,
            accent: None,
            tip: None,
            a11y: None,
            rare: None,
        }
    }

    #[inline]
    pub fn rare_mut(&mut self) -> &mut ElRare {
        self.rare.get_or_insert_with(|| pool_take(&RARE_POOL))
    }
    #[inline]
    pub fn text_size_px(&self) -> Option<f32> {
        self.rare.as_ref().and_then(|r| r.text_size)
    }
    #[inline]
    pub fn empty() -> Self {
        Self::new(ElKind::Block)
    }
    #[inline]
    pub fn is_container(&self) -> bool {
        matches!(
            self.kind,
            ElKind::Col
                | ElKind::Row
                | ElKind::Stack
                | ElKind::Grid(_)
                | ElKind::Fits
                | ElKind::Canvas(_)
                | ElKind::GeometryLane(_)
        )
    }

    impl_style_builders!(self => self.style);
    el_bools!(clip, disabled, pass_through);
    el_rare_bools!(centered, wrap_text, wrap);
    el_rare_px!(min_w, min_h, max_w, max_h, text_size, min_col);
    el_rare_opt!(weld => weld_k: f32, lines => max_lines: usize, aspect => aspect: f32, font => font: Font, cursor => cursor: Cursor);

    /// Promotes this subtree into its own overlay stacking context painted above base content
    /// and earlier overlays, escaping any enclosing clip.
    ///
    /// By default an overlay blocks pointer events to base content and earlier overlays across its
    /// laid-out rect. Mark purely decorative overlays with [`El::pass_through`] (or selective
    /// [`El::pass_through_buttons`]) so pointer input reaches underlying layers.
    #[inline]
    pub fn overlay(mut self) -> Self {
        self.overlay = true;
        self
    }

    /// Moves this subtree to another tonal plane, resolved against the parent's when the frame is
    /// emitted. Without a fill of its own the element paints that plane's surface.
    #[inline]
    pub fn plane(mut self, role: PlaneRole) -> Self {
        self.plane = role;
        self
    }
    /// Sets the accent every [`Role::Accent`] in this subtree resolves to.
    #[inline]
    pub fn accent(mut self, scope: AccentScope) -> Self {
        self.accent = Some(scope);
        self
    }
    #[inline]
    pub fn gap(mut self, v: impl Into<PxVal>) -> Self {
        self.gap = v.into().0;
        self
    }
    #[inline]
    pub fn pad(mut self, p: impl Into<Padding>) -> Self {
        self.pad = p.into().0;
        self
    }
    /// Fills the element with a custom shader (`morf_shade::shader!`) and its parameters, in place of `fill`. A
    /// shader that reads `in.time` keeps the frame animating while the element is drawn.
    pub fn shader<P: crate::ShaderParams>(
        mut self,
        fill: &'static crate::ShaderFill<P>,
        params: P,
    ) -> Self {
        let mut packed = Vec::with_capacity(P::LEN);
        params.pack(&mut packed);
        self.style.fill = None;
        self.style.extra_mut().shader = Some(crate::shader::ShaderPaint {
            shader: &fill.desc,
            params: packed,
            data: None,
            image: None,
            ramp: None,
        });
        self
    }
    #[inline]
    pub fn shader_data(mut self, data: crate::ShaderData) -> Self {
        if let Some(sp) = self.style.extra_mut().shader.as_mut() {
            sp.data = Some(data);
        }
        self
    }
    #[inline]
    pub fn shader_image(mut self, image: Image) -> Self {
        if let Some(sp) = self.style.extra_mut().shader.as_mut() {
            sp.image = Some(image);
        }
        self
    }
    #[inline]
    pub fn shader_ramp(mut self, stops: impl Into<Vec<morf_geometry::vector::ColorStop>>) -> Self {
        if let Some(sp) = self.style.extra_mut().shader.as_mut() {
            sp.ramp = Some(stops.into());
        }
        self
    }
    #[inline]
    pub fn preset(mut self, style: Style) -> Self {
        self.style = self.style.merge(style);
        self
    }
    #[inline]
    pub fn base(mut self, style: Style) -> Self {
        self.style = style.merge(self.style);
        self
    }
    #[inline]
    pub fn outline(mut self, shape: impl IntoOutline) -> Self {
        self.rare_mut().outline = Some(shape.into_outline());
        self
    }
    /// Pointer buttons that capture this element on press (starting drag and gesture tracking).
    ///
    /// Elements without an explicit mask inherit [`crate::Ui::default_capture_buttons`]
    /// (which defaults to [`morf_interact::Buttons::PRIMARY`]). Non-captured buttons pass
    /// through without activating or dragging this element.
    #[inline]
    pub fn capture_buttons(mut self, buttons: impl Into<morf_interact::Buttons>) -> Self {
        self.rare_mut().capture_buttons = Some(buttons.into());
        self
    }
    /// Pointer buttons that pass through this element (and its overlay barrier) during press
    /// and release hit-testing, while other buttons and hover remain intercepted.
    #[inline]
    pub fn pass_through_buttons(mut self, buttons: impl Into<morf_interact::Buttons>) -> Self {
        self.rare_mut().pass_through_buttons = Some(buttons.into());
        self
    }
    #[inline]
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }
    #[inline]
    pub fn tip(mut self, tip: impl Into<String>) -> Self {
        self.tip = Some(tip.into());
        self
    }
    #[inline]
    pub fn w(mut self, len: impl Into<Len>) -> Self {
        self.width = len.into();
        self
    }
    #[inline]
    pub fn h(mut self, len: impl Into<Len>) -> Self {
        self.height = len.into();
        self
    }
    #[inline]
    pub fn size(mut self, w: impl Into<PxVal>, h: impl Into<PxVal>) -> Self {
        (self.width, self.height) = (Len::Px(w.into().0), Len::Px(h.into().0));
        self
    }
    #[inline]
    pub fn grow(mut self, v: impl Into<PxVal>) -> Self {
        self.grow = v.into().0.max(0.0);
        self
    }
    #[inline]
    pub fn shrink(mut self, v: impl Into<PxVal>) -> Self {
        self.shrink = v.into().0.max(0.0);
        self
    }
    #[inline]
    pub fn basis(mut self, v: impl Into<PxVal>) -> Self {
        self.basis = Some(v.into().0);
        self
    }
    #[inline]
    pub fn fixed(mut self) -> Self {
        (self.grow, self.shrink) = (0.0, 0.0);
        self
    }
    #[inline]
    pub fn flex(mut self, w: impl Into<PxVal>) -> Self {
        (self.grow, self.basis) = (w.into().0.max(0.0), Some(0.0));
        self
    }
    #[inline]
    pub fn full(mut self) -> Self {
        (self.width, self.height) = (Len::Fill, Len::Fill);
        self
    }
    #[inline]
    pub fn full_w(mut self) -> Self {
        self.width = Len::Fill;
        self
    }
    #[inline]
    pub fn full_h(mut self) -> Self {
        self.height = Len::Fill;
        self
    }
    #[inline]
    pub fn center(mut self) -> Self {
        self.rare_mut().centered = true;
        (self.align, self.justify) = (Some(Align::Center), Some(Justify::Center));
        self
    }
    #[inline]
    pub fn baseline(mut self) -> Self {
        self.align = Some(Align::Baseline);
        self
    }
    #[inline]
    pub fn justify(mut self, j: Justify) -> Self {
        self.justify = Some(j);
        self
    }
    #[inline]
    pub fn align(mut self, a: Align) -> Self {
        self.align = Some(a);
        self
    }
    #[inline]
    pub fn align_self(mut self, a: Align) -> Self {
        self.align_self = Some(a);
        self
    }
    #[inline]
    pub fn text_align(mut self, a: TextAlign) -> Self {
        self.rare_mut().text_align = a;
        self
    }
    #[inline]
    pub fn scroll(mut self) -> Self {
        (self.scroll, self.clip) = (true, true);
        self
    }
    /// Enables horizontal scrolling on this container (also enables clipping).
    #[inline]
    pub fn scroll_x(mut self) -> Self {
        (self.scroll, self.clip) = (true, true);
        self.rare_mut().scroll_axis = ScrollAxis::Horizontal;
        self
    }
    /// Enables vertical scrolling on this container (also enables clipping).
    #[inline]
    pub fn scroll_y(mut self) -> Self {
        (self.scroll, self.clip) = (true, true);
        self.rare_mut().scroll_axis = ScrollAxis::Vertical;
        self
    }
    /// Enables 2D (both horizontal and vertical) scrolling on this container (also enables clipping).
    #[inline]
    pub fn scroll_both(mut self) -> Self {
        (self.scroll, self.clip) = (true, true);
        self.rare_mut().scroll_axis = ScrollAxis::Both;
        self
    }
    /// Enables scrolling along the specified [`ScrollAxis`] (also enables clipping).
    #[inline]
    pub fn scroll_axis(mut self, axis: ScrollAxis) -> Self {
        (self.scroll, self.clip) = (true, true);
        self.rare_mut().scroll_axis = axis;
        self
    }
    /// Returns `(scroll_x, scroll_y)` resolved for this element's kind and configured [`ScrollAxis`].
    #[inline]
    #[must_use]
    pub fn resolved_scroll_axes(&self) -> (bool, bool) {
        if !self.scroll {
            return (false, false);
        }
        let axis = self
            .rare
            .as_deref()
            .map_or(ScrollAxis::Auto, |r| r.scroll_axis);
        match axis {
            ScrollAxis::Auto => match self.kind {
                ElKind::Row if !self.rare.as_deref().is_some_and(|r| r.wrap) => (true, false),
                ElKind::Stack | ElKind::Block => (true, true),
                _ => (false, true),
            },
            ScrollAxis::Horizontal => (true, false),
            ScrollAxis::Vertical => (false, true),
            ScrollAxis::Both => (true, true),
        }
    }
    /// Associates a content key with this scroll container; when the key changes, scroll resets to 0.
    pub fn scroll_key(mut self, key: impl std::hash::Hash) -> Self {
        use std::hash::Hasher;
        let mut h = FastHasher(0xcbf2_9ce4_8422_2325);
        key.hash(&mut h);
        self.rare_mut().scroll_key = Some(h.finish());
        self
    }
    #[inline]
    pub fn grid_tracks(mut self, tracks: impl IntoIterator<Item = GridTrack>) -> Self {
        self.rare_mut().grid_tracks = tracks.into_iter().collect();
        self
    }
    #[inline]
    pub fn reserve(mut self, sample: impl Into<String>) -> Self {
        self.rare_mut().reserve = Some(sample.into());
        self
    }
    #[inline]
    pub fn reserve_all(mut self, samples: Vec<String>) -> Self {
        self.rare_mut().reserve_all = samples;
        self
    }
    #[inline]
    pub fn line_gap(mut self, gap: impl Into<PxVal>) -> Self {
        self.rare_mut().line_gap = Some(gap.into().0);
        self
    }
    #[inline]
    pub fn rotation(mut self, radians: impl Into<PxVal>) -> Self {
        let r = radians.into().0;
        self.rare_mut().rotation = (r.is_finite() && r != 0.0).then_some(r);
        self
    }
    #[inline]
    pub fn no_scrollbar(mut self) -> Self {
        self.rare_mut().no_scrollbar = true;
        self
    }
    #[inline]
    pub fn anchor_xy(mut self, x: Align, y: Align) -> Self {
        self.rare_mut().anchor = Some((x, y));
        self
    }
    #[inline]
    pub fn union_weld(mut self) -> Self {
        self.rare_mut().union_weld = true;
        self
    }
    #[inline]
    pub fn concave_radius(mut self, r: impl Into<PxVal>) -> Self {
        let v = r.into().0;
        if v.is_finite() && v >= 0.0 {
            self.rare_mut().concave_radius = Some(v);
        }
        self
    }
    #[inline]
    pub fn animate_layout_spring(mut self, period_s: f32, damping: f32) -> Self {
        if period_s.is_finite() && period_s > 0.0 && damping.is_finite() && damping > 0.0 {
            self.rare_mut().layout_spring = Some((period_s, damping));
        }
        self
    }
    #[inline]
    pub fn axes(mut self, axes: &[(&str, f32)]) -> Self {
        self.rare_mut().axes = axes
            .iter()
            .filter_map(|&(tag, val)| {
                let b = tag.as_bytes();
                (b.len() == 4).then_some(([b[0], b[1], b[2], b[3]], val))
            })
            .collect();
        self
    }
    #[inline]
    pub fn a11y(mut self, a11y: A11y) -> Self {
        self.a11y = Some(Box::new(a11y));
        self
    }
    /// Makes this something to operate: it takes the keyboard, shows a hand under the pointer
    /// unless it has a [`Self::cursor`], and a screen reader says what it is.
    ///
    /// There is no way to take the keyboard without a name, short of [`crate::raw::Focus`].
    #[inline]
    pub fn control(mut self, a11y: A11y) -> Self {
        self.focusable = true;
        self.a11y(a11y)
    }
    /// Promotes this subtree into an overlay stacking context positioned at `(x, y)` in viewport
    /// coordinates. See [`El::overlay`] for pointer blocking and [`El::pass_through`] semantics.
    #[inline]
    pub fn overlay_at(mut self, x: f32, y: f32) -> Self {
        self.overlay = true;
        self.rare_mut().overlay_pos = Some((x, y));
        self
    }
    #[inline]
    pub fn nudge(mut self, dx: f32, dy: f32) -> Self {
        self.rare_mut().nudge = (
            if dx.is_finite() { dx } else { 0.0 },
            if dy.is_finite() { dy } else { 0.0 },
        );
        self
    }
    #[inline]
    pub fn pin(mut self, pin: impl IntoPin) -> Self {
        self.overlay = true;
        self.rare_mut().pin_to = Some(pin.into_pin());
        self
    }
    #[inline]
    pub fn when(self, cond: bool, f: impl FnOnce(El) -> El) -> Self {
        if cond { f(self) } else { self }
    }
    #[inline]
    pub fn children(&self) -> &[El] {
        &self.children
    }
    #[inline]
    pub fn style_mut(&mut self) -> &mut Style {
        &mut self.style
    }
}

pub trait IntoEl {
    fn into_el(self) -> El;
}
pub trait IntoPin {
    fn into_pin(self) -> Pin;
}
impl IntoPin for Pin {
    #[inline]
    fn into_pin(self) -> Pin {
        self
    }
}
macro_rules! pin_from_id { ($($t:ty),*) => { $(impl IntoPin for $t { #[inline] fn into_pin(self) -> Pin { Pin::to(Id::from(self).as_str()) } })* } }
pin_from_id!(&str, String, &String, Id);
impl IntoEl for El {
    #[inline]
    fn into_el(self) -> El {
        self
    }
}
impl IntoEl for &str {
    #[inline]
    fn into_el(self) -> El {
        text(self)
    }
}
impl IntoEl for String {
    #[inline]
    fn into_el(self) -> El {
        text(self)
    }
}
impl IntoEl for Option<El> {
    #[inline]
    fn into_el(self) -> El {
        self.unwrap_or_else(El::empty)
    }
}

#[inline]
fn container(kind: ElKind, children: impl IntoIterator<Item = El>) -> El {
    let mut el = El::new(kind);
    let children = children.into_iter();
    let (lo, hi) = children.size_hint();
    el.children = child_list(hi.unwrap_or(lo));
    el.children.extend(children);
    el
}

/// Child lists of painted containers, kept for later containers on the thread: bucket `b` holds empty lists of
/// capacity at least `2^b`, so a steady frame's containers allocate nothing.
type ChildLists = [Vec<Vec<El>>; CHILD_BUCKETS];
const CHILD_BUCKETS: usize = 24;
/// Lists kept per bucket; more are freed.
const CHILD_KEEP: usize = 8192;
thread_local! { static CHILD_LISTS: std::cell::RefCell<ChildLists> = std::cell::RefCell::new(std::array::from_fn(|_| Vec::new())); }
/// An empty list with room for `n` children: a kept one if any is large enough, else a new one.
fn child_list(n: usize) -> Vec<El> {
    if n == 0 {
        return Vec::new();
    }
    let cap = n.next_power_of_two();
    let b = cap.trailing_zeros() as usize;
    let kept = CHILD_LISTS
        .try_with(|p| p.borrow_mut().iter_mut().skip(b).find_map(Vec::pop))
        .ok()
        .flatten();
    // A new list takes the whole bucket's capacity, so once kept it serves every request of that bucket.
    kept.unwrap_or_else(|| Vec::with_capacity(cap))
}
/// Keeps a painted container's list (its children already moved out) for [`child_list`].
pub(crate) fn recycle_children(mut v: Vec<El>) {
    v.clear();
    if v.capacity() == 0 {
        return;
    }
    let b = ((usize::BITS - 1 - v.capacity().leading_zeros()) as usize).min(CHILD_BUCKETS - 1);
    let _ = CHILD_LISTS.try_with(|p| {
        let mut p = p.borrow_mut();
        if p[b].len() < CHILD_KEEP {
            p[b].push(v);
        }
    });
}
/// Frees every kept list and pooled rare/style box (a `Ui` closed).
pub(crate) fn child_lists_clear() {
    drop(CHILD_LISTS.try_with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(RARE_POOL.try_with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(STYLE_EXTRA_POOL.try_with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(PAINT_POOL.try_with(|p| std::mem::take(&mut *p.borrow_mut())));
    drop(TEXT_SCRATCH.try_with(|p| std::mem::take(&mut *p.borrow_mut())));
}
const BOX_KEEP: usize = 512;
thread_local! {
    #[allow(clippy::vec_box)] // Pools recycle Box<T> heap allocations across frames; Vec<T> would re-box on every take.
    static RARE_POOL: std::cell::RefCell<Vec<Box<ElRare>>> = const { std::cell::RefCell::new(Vec::new()) };
    #[allow(clippy::vec_box)]
    static STYLE_EXTRA_POOL: std::cell::RefCell<Vec<Box<StyleExtra>>> = const { std::cell::RefCell::new(Vec::new()) };
    #[allow(clippy::vec_box)]
    static PAINT_POOL: std::cell::RefCell<Vec<Box<Paint>>> = const { std::cell::RefCell::new(Vec::new()) };
    static TEXT_SCRATCH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}
#[inline]
fn pool_take<T: Default + 'static>(
    pool: &'static std::thread::LocalKey<std::cell::RefCell<Vec<Box<T>>>>,
) -> Box<T> {
    pool.try_with(|p| p.borrow_mut().pop())
        .ok()
        .flatten()
        .unwrap_or_else(|| Box::new(T::default()))
}
#[inline]
fn pool_put<T: 'static>(
    pool: &'static std::thread::LocalKey<std::cell::RefCell<Vec<Box<T>>>>,
    b: Box<T>,
) {
    let _ = pool.try_with(|p| {
        let mut p = p.borrow_mut();
        if p.len() < BOX_KEEP {
            p.push(b);
        }
    });
}
pub(crate) fn recycle_rare(mut r: Box<ElRare>) {
    *r = ElRare::default();
    pool_put(&RARE_POOL, r);
}
pub(crate) fn recycle_style_extra(mut e: Box<StyleExtra>) {
    if let Some(Fill::Paint(p)) = e.stroke.take() {
        recycle_paint(p);
    }
    if let Some(Fill::Paint(p)) = e.image_tint.take() {
        recycle_paint(p);
    }
    *e = StyleExtra::default();
    pool_put(&STYLE_EXTRA_POOL, e);
}
#[inline]
fn take_paint(paint: Paint) -> Box<Paint> {
    match PAINT_POOL.try_with(|p| p.borrow_mut().pop()).ok().flatten() {
        Some(mut b) => {
            *b = paint;
            b
        }
        None => Box::new(paint),
    }
}
pub(crate) fn recycle_paint(mut b: Box<Paint>) {
    *b = Paint::Solid([0.0; 4]);
    pool_put(&PAINT_POOL, b);
}

/// Lightweight `Copy` handle minted by [`crate::Ui::memo_token`] that lets pure builders (such as `morf-kits`
/// controls whose `IntoEl::into_el(self)` does not take `&mut Ui`) memoize their subtrees into the owning `Ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoToken {
    pub(crate) ui_id: u64,
    pub(crate) frame: u64,
    pub(crate) theme_gen: u64,
}

impl MemoToken {
    #[inline]
    pub(crate) const fn new(ui_id: u64, frame: u64, theme_gen: u64) -> Self {
        Self {
            ui_id,
            frame,
            theme_gen,
        }
    }

    /// Monotonic frame sequence number of the owning [`crate::Ui`], incremented once per completed
    /// frame.
    #[inline]
    #[must_use]
    pub const fn frame(self) -> u64 {
        self.frame
    }

    /// Reuses `build`'s subtree, layout key, and emitted commands/hits across frames while `key`
    /// and the owning `Ui`'s `theme_gen` are unchanged.
    pub fn memo(self, id: u64, key: u64, build: impl FnOnce() -> El) -> El {
        if self.ui_id == 0 {
            return build();
        }
        enum Action {
            Hit,
            Dup,
            Build,
        }
        let mut old_el = None;
        let Ok(action) = MEMO_SHARED.try_with(|m| {
            let mut m = m.borrow_mut();
            match m.get_mut(&(self.ui_id, id)) {
                Some(entry) if entry.built_frame == self.frame => Action::Dup,
                Some(entry) if entry.key == key && entry.theme_gen == self.theme_gen => {
                    (entry.built_frame, entry.dirty) = (self.frame, false);
                    Action::Hit
                }
                Some(entry) => {
                    entry.built_frame = self.frame;
                    old_el = Some(std::mem::replace(&mut entry.el, El::empty()));
                    Action::Build
                }
                None => Action::Build,
            }
        }) else {
            return build();
        };
        match action {
            Action::Hit => El::new(ElKind::Memo(self.ui_id, id)),
            Action::Dup => build(),
            Action::Build => {
                if let Some(old) = old_el {
                    recycle_el(old);
                }
                let el = build();
                let _ = MEMO_SHARED.try_with(|m| {
                    m.borrow_mut().insert(
                        (self.ui_id, id),
                        MemoSlot::new(key, self.frame, self.theme_gen, false, el),
                    );
                });
                El::new(ElKind::Memo(self.ui_id, id))
            }
        }
    }
}

pub(crate) fn next_memo_rev() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct MemoSlot {
    pub(crate) key: u64,
    pub(crate) built_frame: u64,
    pub(crate) theme_gen: u64,
    pub(crate) rev: u64,
    pub(crate) dirty: bool,
    pub(crate) meta_valid: bool,
    pub(crate) has_scroll_key: bool,
    pub(crate) outer_key: Option<u64>,
    pub(crate) outer_base: Option<Box<El>>,
    pub(crate) el: El,
}

impl MemoSlot {
    pub(crate) fn new(
        key: u64,
        built_frame: u64,
        theme_gen: u64,
        meta_valid: bool,
        el: El,
    ) -> Self {
        Self {
            key,
            built_frame,
            theme_gen,
            rev: next_memo_rev(),
            dirty: true,
            meta_valid,
            has_scroll_key: false,
            outer_key: None,
            outer_base: None,
            el,
        }
    }
}

thread_local! {
    static MEMO_SHARED: std::cell::RefCell<FastMap<(u64, u64), MemoSlot>> = std::cell::RefCell::new(FastMap::default());
}

pub(crate) fn take_memo_shared() -> FastMap<(u64, u64), MemoSlot> {
    MEMO_SHARED
        .try_with(|m| std::mem::take(&mut *m.borrow_mut()))
        .unwrap_or_default()
}
pub(crate) fn restore_memo_shared(map: FastMap<(u64, u64), MemoSlot>) {
    let _ = MEMO_SHARED.try_with(|m| {
        let mut cur = m.borrow_mut();
        if cur.is_empty() {
            *cur = map;
        } else {
            cur.extend(map);
        }
    });
}
pub(crate) fn memo_shared_clear_ui(ui_id: u64) {
    let _ = MEMO_SHARED.try_with(|m| {
        m.borrow_mut().retain(|&(uid, _), entry| {
            if uid != ui_id {
                return true;
            }
            recycle_el(std::mem::replace(&mut entry.el, El::empty()));
            false
        });
    });
}

trait KeyField {
    fn hash_key(&self, k: CanvasKey) -> Option<CanvasKey>;
}
macro_rules! impl_key_field {
    ($($t:ty => |$v:ident, $k:ident| $body:expr),* $(,)?) => {
        $(impl KeyField for $t { #[inline] fn hash_key(&self, $k: CanvasKey) -> Option<CanvasKey> { let $v = self; $body } })*
    };
}
impl_key_field!(
    f32 => |v, k| Some(k.f32(*v)),
    [f32; 4] => |v, k| Some(k.f32(v[0]).f32(v[1]).f32(v[2]).f32(v[3])),
    (f32, f32) => |v, k| Some(k.f32(v.0).f32(v.1)),
    Len => |v, k| Some(k.len(*v)),
    Id => |v, k| Some(k.of(v)),
    Align => |v, k| Some(k.u64(*v as u64 + 1)),
    Justify => |v, k| Some(k.u64(*v as u64 + 1)),
    Cursor => |v, k| Some(k.u64(*v as u64 + 1)),
    morf_interact::Buttons => |v, k| Some(k.u64(u64::from(v.to_bits()) + 1)),
    PlaneRole => |v, k| Some(k.u64(*v as u64)),
    AccentScope => |v, k| Some(k.u64(*v as u64 + 1)),
    String => |v, k| Some(k.str(v)),
    Box<A11y> => |v, k| v.value.hash_key(k.str(&v.name).str(v.role.as_str())),
);
impl<T: KeyField> KeyField for Option<T> {
    #[inline]
    fn hash_key(&self, k: CanvasKey) -> Option<CanvasKey> {
        match self {
            Some(v) => v.hash_key(k.u64(1)),
            None => Some(k.u64(0)),
        }
    }
}
impl KeyField for Style {
    fn hash_key(&self, k: CanvasKey) -> Option<CanvasKey> {
        if self.extra.is_some() {
            return None;
        }
        let k = match &self.fill {
            None => k.u64(0),
            Some(Fill::Color(c)) => k.u64(1).color(*c),
            Some(Fill::Role(r)) => k.u64(2).of(r),
            Some(Fill::Paint(_)) => return None,
        };
        Some(match self.radius {
            None => k.u64(0),
            Some(Radius::Px(r)) => k.u64(1).f32(r),
            Some(Radius::Corners(c)) => k.u64(2).f32(c[0]).f32(c[1]).f32(c[2]).f32(c[3]),
            Some(Radius::Pill) => k.u64(3),
        })
    }
}

macro_rules! impl_el_rare_ops {
    (
        hash_opt: [$($ho:ident),*], hash_bool: [$($hb:ident),*], hash_val: [$(($hv:ident, $hd:expr)),*],
        bypass_opt: [$($bo:ident),*], bypass_clone: [$($bc:ident),*],
        bypass_bool: [$($bb:ident),*], bypass_val: [$(($bv:ident, $bd:expr)),*], bypass_vec: [$($bvec:ident),*] $(,)?
    ) => {
        impl ElRare {
            /// Hashes fast-path `ElRare` fields or returns `None` when any complex field is non-default.
            /// Exhaustive destructuring enforces compile-time sync when fields are added to `ElRare`.
            fn hash_override(&self, mut k: CanvasKey) -> Option<CanvasKey> {
                let Self { $($ho,)* $($hb,)* $($hv,)* $($bo,)* $($bc,)* $($bb,)* $($bv,)* $($bvec,)* } = self;
                if false $(|| $bo.is_some())* $(|| $bc.is_some())* $(|| *$bb)* $(|| *$bv != $bd)* $(|| !$bvec.is_empty())* {
                    return None;
                }
                $(k = $ho.hash_key(k)?;)* $(k = k.bool(*$hb);)* $(k = $hv.hash_key(k)?;)*
                Some(k)
            }
            fn apply_from(&mut self, src: &Self) {
                merge_opts!(self, src, $($ho,)* $($bo,)*);
                $(if src.$hb { self.$hb = true; })* $(if src.$bb { self.$bb = true; })*
                $(if src.$hv != $hd { self.$hv = src.$hv; })* $(if src.$bv != $bd { self.$bv = src.$bv; })*
                $(clone_into_opt(&mut self.$bc, &src.$bc);)*
                $(if !src.$bvec.is_empty() { self.$bvec.clone_from(&src.$bvec); })*
            }
        }
    };
}

impl_el_rare_ops!(
    hash_opt: [min_w, min_h, max_w, max_h, aspect, cursor, capture_buttons, pass_through_buttons],
    hash_bool: [centered],
    hash_val: [(nudge, (0.0, 0.0))],
    bypass_opt: [text_size, max_lines, scroll_key, weld_k, overlay_pos, min_col, line_gap, rotation, layout_spring, anchor, concave_radius],
    bypass_clone: [font, pin_to, reserve, outline],
    bypass_bool: [wrap_text, wrap, no_scrollbar, union_weld],
    bypass_val: [(text_align, TextAlign::Start), (scroll_axis, ScrollAxis::Auto)],
    bypass_vec: [axes, grid_tracks, reserve_all],
);

macro_rules! impl_el_header_ops {
    (opt: [$($oc:ident),*], val: [$(($vc:ident, $vd:expr)),*], bools: [$($b:ident),*], clone: [$($ocl:ident),*] $(,)?) => {
        impl El {
            pub(crate) fn copy_header_from(&mut self, src: &El) {
                $(self.$oc = src.$oc;)* $(self.$vc = src.$vc;)* $(self.$b = src.$b;)*
                $(self.$ocl.clone_from(&src.$ocl);)*
                self.style.copy_from(&src.style);
                copy_pooled_box(&mut self.rare, &src.rare, &RARE_POOL, recycle_rare);
            }
            pub(crate) fn clone_header(&self) -> El { let mut h = El::empty(); h.copy_header_from(self); h }
            /// True when any layout, style, or interaction modifier was chained onto an `ElKind::Memo` wrapper.
            #[inline]
            pub(crate) fn has_overrides(&self) -> bool {
                self.style.has_overrides() || self.rare.is_some()
                    $(|| self.$oc.is_some())* $(|| self.$vc != $vd)* $(|| self.$b)* $(|| self.$ocl.is_some())*
            }
            /// Fast O(1) hash of common chained outer modifiers (`None` when rare `style.extra` or complex `ElRare` fields
            /// are set, which still apply cleanly via [`Self::apply_overrides`] without risking hash drift).
            pub(crate) fn override_key(&self) -> Option<u64> {
                let mut k = self.style.hash_key(CanvasKey::new(0x4d4f_5652))?;
                $(k = self.$oc.hash_key(k)?;)* $(k = self.$vc.hash_key(k)?;)*
                $(k = k.bool(self.$b);)* $(k = self.$ocl.hash_key(k)?;)*
                k = match &self.rare { Some(r) => r.hash_override(k.u64(1))?, None => k.u64(0) };
                Some(k.finish())
            }
            /// Overlays non-default fields from `outer` (an `ElKind::Memo` wrapper) onto `self`.
            pub(crate) fn apply_overrides(&mut self, outer: &El) {
                merge_opts!(self, outer, $($oc,)*);
                $(if outer.$vc != $vd { self.$vc = outer.$vc; })*
                $(if outer.$b { self.$b = true; })*
                $(clone_into_opt(&mut self.$ocl, &outer.$ocl);)*
                if outer.style.has_overrides() { self.style.merge_ref(&outer.style); }
                if let Some(or) = &outer.rare { self.rare_mut().apply_from(or); }
            }
        }
    };
}

impl_el_header_ops!(
    opt: [id, basis, align, align_self, justify, accent],
    val: [(gap, 0.0), (pad, [0.0; 4]), (width, Len::Fit), (height, Len::Fit), (grow, 0.0), (shrink, 1.0), (plane, PlaneRole::Inherit)],
    bools: [scroll, clip, disabled, focusable, pass_through, overlay],
    clone: [tip, a11y],
);

pub(crate) fn recycle_el(mut el: El) {
    let mut kids = std::mem::take(&mut el.children);
    for c in kids.drain(..) {
        recycle_el(c);
    }
    recycle_children(kids);
    if let Some(r) = el.rare.take() {
        recycle_rare(r);
    }
    if let Some(Fill::Paint(p)) = el.style.fill.take() {
        recycle_paint(p);
    }
    if let Some(e) = el.style.extra.take() {
        recycle_style_extra(e);
    }
}

#[inline]
pub fn col(children: impl IntoIterator<Item = El>) -> El {
    container(ElKind::Col, children)
}
#[inline]
pub fn row(children: impl IntoIterator<Item = El>) -> El {
    container(ElKind::Row, children)
}
#[inline]
pub fn stack(children: impl IntoIterator<Item = El>) -> El {
    container(ElKind::Stack, children)
}
#[inline]
pub fn grid(cols: usize, children: impl IntoIterator<Item = El>) -> El {
    container(ElKind::Grid(cols.max(1)), children)
}
#[inline]
pub fn fits(children: impl IntoIterator<Item = El>) -> El {
    container(ElKind::Fits, children)
}
#[inline]
pub fn block(w: impl Into<Len>, h: impl Into<Len>) -> El {
    let mut el = El::new(ElKind::Block);
    (el.width, el.height) = (w.into(), h.into());
    el
}
#[inline]
pub fn spacer() -> El {
    El::new(ElKind::Spacer).grow(1.0)
}
#[inline]
pub fn bar(start: impl IntoEl, middle: impl IntoEl, end: impl IntoEl) -> El {
    row([
        start.into_el(),
        spacer(),
        middle.into_el(),
        spacer(),
        end.into_el(),
    ])
    .gap(S)
    .pad((M, S))
    .fill(Role::Surface)
    .w(Len::Fill)
}
#[inline]
pub fn text(s: impl Into<String>) -> El {
    El::new(ElKind::Text(TextStr::from(s.into())))
}
/// Builds a [`text`] element directly from `&str` with 0 heap allocations for strings up to 22 UTF-8 bytes.
#[inline]
pub fn text_str(s: &str) -> El {
    El::new(ElKind::Text(TextStr::from_str_slice(s)))
}
/// Formats into a thread-local scratch buffer and builds a [`text`] element with 0 allocs for `<= 22` bytes (1 alloc above).
#[inline]
pub fn text_fmt(args: core::fmt::Arguments<'_>) -> El {
    let ts = TEXT_SCRATCH
        .try_with(|buf| {
            let mut buf = buf.borrow_mut();
            buf.clear();
            let _ = core::fmt::Write::write_fmt(&mut *buf, args);
            TextStr::from_str_slice(&buf)
        })
        .unwrap_or_else(|_| TextStr::from(format!("{args}")));
    El::new(ElKind::Text(ts))
}
#[inline]
pub fn title(s: impl Into<String>) -> El {
    text(s).text_size(20.0)
}
#[inline]
pub fn body(s: impl Into<String>) -> El {
    text(s).text_size(14.0)
}
#[inline]
pub fn caption(s: impl Into<String>) -> El {
    text(s).text_size(11.0).fill(Role::Dim)
}
#[inline]
pub fn icon(ch: char) -> El {
    El::new(ElKind::Icon(ch))
}
#[inline]
pub fn image(img: Image) -> El {
    El::new(ElKind::Image(img))
}
#[inline]
pub fn icon_glyph(ligature_or_text: impl Into<String>, size_px: f32) -> El {
    El::new(ElKind::Text(TextStr::from(ligature_or_text.into())))
        .text_size(size_px)
        .size(size_px, size_px)
}
#[inline]
pub fn canvas(draws: Vec<Draw>) -> El {
    El::new(ElKind::Canvas(CanvasContent::Fixed(draws)))
}
#[inline]
pub fn canvas_unit(draws: Vec<Draw>) -> El {
    El::new(ElKind::Canvas(CanvasContent::Unit(draws)))
}
/// Builds a zero-rebuild typed Geometry Lane placeholder bound to `id`.
///
/// Updates pushed via [`crate::Ui::set_lane`] or [`crate::host::Driver::set_lane`] patch this
/// lane's emitted [`crate::PaintCmd::Draws`] directly in place without rebuilding the `El` tree
/// or re-running layout.
#[inline]
pub fn geometry_lane(id: impl Into<crate::geometry_lane::LaneId>) -> El {
    El::new(ElKind::GeometryLane(id.into()))
}
#[inline]
pub fn canvas_sized(f: impl Fn(Rect) -> Vec<Draw> + Send + Sync + 'static) -> El {
    El::new(ElKind::Canvas(CanvasContent::Sized(SizedCanvas(Arc::new(
        f,
    )))))
}
/// A [`canvas_sized`] whose draws are kept across frames at a local `(0, 0)` origin and shifted to the laid-out
/// `(rect.x, rect.y)` when drawn: while `key` and `(rect.w, rect.h)` stay the same, `f` is not called and the cached
/// draws are reused even if the canvas moves or another canvas shares the same `(key, w, h)`. `key` must cover
/// everything `f` reads besides the rect's size (value, state, theme colours, style); build it with [`CanvasKey`].
/// The draws are in logical px, so the scale factor cannot make them stale.
/// Equal keys draw the same, so a key built again takes the closure kept from its first build and `f` is dropped
/// unboxed: a steady frame allocates nothing for its keyed canvases.
pub fn canvas_keyed(key: u64, f: impl Fn(Rect) -> Vec<Draw> + Send + Sync + 'static) -> El {
    let cb = KEYED_FNS.with(|k| {
        let mut k = k.borrow_mut();
        let epoch = k.epoch;
        if let Some((cb, used)) = k.map.get_mut(&key) {
            *used = epoch;
            return cb.clone();
        }
        let cb = SizedCanvas(Arc::new(f));
        k.map.insert(key, (cb.clone(), epoch));
        cb
    });
    El::new(ElKind::Canvas(CanvasContent::Keyed(key, cb)))
}

thread_local! {
    static PLANE_CONTEXT: std::cell::Cell<PlaneContext> = const {
        std::cell::Cell::new(PlaneContext { plane: Plane::Page, accent: None })
    };
}
/// The plane and accent scope of the canvas being drawn, for painters that shade against their
/// ground. Canvas caches are kept apart per context; outside a painter this is the page.
#[must_use]
pub fn plane_context() -> PlaneContext {
    PLANE_CONTEXT.with(std::cell::Cell::get)
}
/// Sets [`plane_context`] until the guard drops.
pub(crate) struct PaintingOn(PlaneContext);
impl PaintingOn {
    pub(crate) fn enter(ctx: PlaneContext) -> Self {
        Self(PLANE_CONTEXT.with(|c| c.replace(ctx)))
    }
}
impl Drop for PaintingOn {
    fn drop(&mut self) {
        PLANE_CONTEXT.with(|c| c.set(self.0));
    }
}

/// [`canvas_keyed`]'s closures by key, each with the epoch (painted frame) it was last built in.
#[derive(Default)]
struct KeyedFns {
    map: FastMap<u64, (SizedCanvas, u64)>,
    epoch: u64,
}
thread_local! { static KEYED_FNS: std::cell::RefCell<KeyedFns> = std::cell::RefCell::default(); }
/// A closure not built for this many painted frames (of any `Ui` on the thread) is dropped, with what it holds.
const KEYED_FN_EPOCHS: u64 = 4;
/// A `Ui` closed: drop every kept closure, so nothing they hold outlives the editor on its thread.
/// The closures drop after the borrow ends (one may own a `Ui`), and not at all once the thread's locals are gone.
pub(crate) fn keyed_fns_clear() {
    drop(KEYED_FNS.try_with(|k| std::mem::take(&mut k.borrow_mut().map)));
}
/// A `Ui` painted a frame: advance the epoch and, every [`KEYED_FN_EPOCHS`], drop closures not built since.
pub(crate) fn keyed_fns_frame() {
    KEYED_FNS.with(|k| {
        let mut k = k.borrow_mut();
        k.epoch += 1;
        let e = k.epoch;
        if e.is_multiple_of(KEYED_FN_EPOCHS) {
            k.map.retain(|_, (_, used)| e - *used <= KEYED_FN_EPOCHS);
        }
    });
}

pub fn icon_svg(anim: &morf_geometry::AnimatedSvg, time_s: f32, size_px: f32) -> El {
    let sampled = anim.sample(time_s);
    let draw = if anim.width > 0.0 && anim.height > 0.0 {
        sampled.transform(size_px / anim.width, size_px / anim.height, 0.0, 0.0)
    } else {
        sampled
    };
    canvas(vec![draw]).size(size_px, size_px)
}

pub fn icon_morph(from: &Path, to: &Path, t: f32, size_px: f32, color: Color) -> El {
    let mut morphed = morf_geometry::morph_paths(from, to, t, 32);
    let b = morphed.bounds();
    if b.w > 0.0 && b.h > 0.0 && b.max_x() <= 1.05 && b.max_y() <= 1.05 && size_px > 1.5 {
        morphed = morphed.map_points(|p| morf_geometry::Point::new(p.x * size_px, p.y * size_px));
    }
    canvas(vec![Draw::fill(
        morphed,
        Paint::Solid(color.to_linear_rgba().to_array()),
    )])
    .size(size_px, size_px)
}

#[inline]
pub const fn pct(v: f32) -> Len {
    Len::Pct(v)
}
#[inline]
pub const fn cq(v: f32) -> Len {
    Len::Container(v)
}
#[inline]
pub const fn clamp_len(min: f32, pct: f32, max: f32) -> Len {
    Len::Clamp { min, pct, max }
}

#[macro_export]
macro_rules! col {
    () => { $crate::dsl::col(::core::iter::empty()) };
    ($($item:expr),+ $(,)?) => { $crate::dsl::col(::std::vec![$( $crate::dsl::IntoEl::into_el($item) ),+]) };
}
#[macro_export]
macro_rules! row {
    () => { $crate::dsl::row(::core::iter::empty()) };
    ($($item:expr),+ $(,)?) => { $crate::dsl::row(::std::vec![$( $crate::dsl::IntoEl::into_el($item) ),+]) };
}
#[macro_export]
macro_rules! stack {
    () => { $crate::dsl::stack(::core::iter::empty()) };
    ($($item:expr),+ $(,)?) => { $crate::dsl::stack(::std::vec![$( $crate::dsl::IntoEl::into_el($item) ),+]) };
}
#[macro_export]
macro_rules! grid {
    ($cols:expr $(;)?) => { $crate::dsl::grid($cols, ::core::iter::empty()) };
    ($cols:expr; $($item:expr),+ $(,)?) => { $crate::dsl::grid($cols, ::std::vec![$( $crate::dsl::IntoEl::into_el($item) ),+]) };
}
#[macro_export]
macro_rules! fits {
    () => { $crate::dsl::fits(::core::iter::empty()) };
    ($($item:expr),+ $(,)?) => { $crate::dsl::fits(::std::vec![$( $crate::dsl::IntoEl::into_el($item) ),+]) };
}

#[cfg(test)]
mod size_tests {
    use super::*;
    #[test]
    fn el_and_style_stay_compact() {
        let (el, style, fill) = (
            std::mem::size_of::<El>(),
            std::mem::size_of::<Style>(),
            std::mem::size_of::<Fill>(),
        );
        eprintln!("SIZE El={el} Style={style} Fill={fill}");
        assert!(el <= 256, "El grew to {el} bytes (budget <= 256; was 760)");
        assert!(
            style <= 64,
            "Style grew to {style} bytes (budget <= 64; was 248)"
        );
        assert!(
            fill <= 24,
            "Fill grew to {fill} bytes (budget <= 24; was 48)"
        );
        assert_eq!(
            std::mem::size_of::<TextStr>(),
            24,
            "TextStr must stay 24 bytes"
        );
    }
}
