#![deny(unsafe_code)]
//! `morf-font`: Pure-Rust OpenType (`.ttf` / `.otf`) font engine supporting
//! `cmap` Formats 4 & 12, TrueType `glyf`/`loca`, `CFF ` Type 2 CharStrings,
//! variable fonts (`fvar`/`gvar`/`HVAR`), `GSUB` Type 4 ligatures, `GPOS`
//! Type 2 + `kern` Format 0 kerning, cross-platform `skrifa` hinting, and
//! analytic scanline rasterization.

pub mod cff;
pub mod opentype;
pub mod placement;
pub mod system;
pub mod variable;

pub use opentype::{GposTable, GsubTable, ShapedGlyph};
pub use variable::{
    AxisTag, FontEntry, FontStack, FvarTable, GvarTable, HvarTable, KernPair, KernTable,
    VariationAxis, apply_variation_deltas,
};

use cff::{CffTable, compute_bbox};
use skrifa::instance::{Location, LocationRef, Size};
use skrifa::outline::{
    DrawSettings, Engine, HintingInstance, HintingOptions, OutlinePen, SmoothMode, Target,
};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use std::fmt;
use std::sync::{Arc, Mutex};

const MAX_COMPOUND_DEPTH: u8 = 8;
const HINT_CACHE_CAPACITY: usize = 64;

/// Returns the quantized half-pixel hinting bucket (`hint_px = bucket * 0.5`) for `px_size`,
/// or `0` for unhinted outlines (`px_size <= 0.0`, non-finite, or `px_size > 48.0`).
#[inline]
#[must_use]
pub fn hint_ppem_for_px(px_size: f32) -> u16 {
    if px_size.is_finite() && px_size > 0.0 && px_size <= 48.0 {
        (px_size * 2.0).round().clamp(2.0, 96.0) as u16
    } else {
        0
    }
}

/// Returns the 26.6-precision (`1/64 px`) hinting key for `px_size`, or `0` for unhinted outlines
/// (`px_size <= 0.0`, non-finite, or `px_size > 48.0`).
///
/// Represents standard fractional DPI scales (`1.25x`, `1.5x`, `1.75x`, `2.25x`) bit-exactly and
/// bounds scale mismatch below `0.008 px` so grid-fitted stems are never rescaled off the pixel grid.
#[inline]
#[must_use]
pub fn hint_size_q6(px_size: f32) -> u16 {
    if px_size.is_finite() && px_size > 0.0 && px_size <= 48.0 {
        (px_size * 64.0).round().clamp(64.0, 48.0 * 64.0) as u16
    } else {
        0
    }
}

/// Converts a non-zero `1/64 px` hinting key from [`hint_size_q6`] back to device pixels.
#[inline]
#[must_use]
pub fn hint_px_from_q6(q6: u16) -> f32 {
    f32::from(q6) / 64.0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontError {
    UnexpectedEof,
    InvalidSfntVersion(u32),
    MissingTable([u8; 4]),
    TableOutOfBounds([u8; 4]),
    MalformedTable(&'static str),
    UnsupportedCmap,
    InvalidGlyphId(u16),
    CompoundRecursionLimit(u16),
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for FontError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
    #[inline]
    pub(crate) fn midpoint(self, other: Self) -> Self {
        Self::new(0.5 * (self.x + other.x), 0.5 * (self.y + other.y))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    Line { to: Point },
    Quad { ctrl: Point, to: Point },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Contour {
    pub start: Point,
    pub segments: Vec<Segment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BBox {
    pub x_min: i16,
    pub y_min: i16,
    pub x_max: i16,
    pub y_max: i16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlyphOutline {
    pub glyph_id: u16,
    pub units_per_em: u16,
    pub contours: Vec<Contour>,
    pub bbox: BBox,
    pub advance_width: u16,
    pub left_side_bearing: i16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterizedGlyph {
    pub width: usize,
    pub height: usize,
    pub bearing_x: i32,
    pub bearing_y: i32,
    pub bitmap: Vec<u8>,
}

/// Reusable scratch buffers for zero-allocation glyph and SDF rasterization.
#[derive(Debug, Clone, Default)]
pub struct RasterScratch {
    edges: Vec<(Point, Point)>,
    deltas: Vec<f32>,
    sdf_f: Vec<f32>,
    sdf_v: Vec<usize>,
    sdf_z: Vec<f32>,
    sdf_ext: Vec<f32>,
    sdf_int: Vec<f32>,
}

impl RasterScratch {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[inline]
pub(crate) fn bytes_at<const N: usize>(d: &[u8], o: usize) -> Result<[u8; N], FontError> {
    d.get(o..o.checked_add(N).ok_or(FontError::UnexpectedEof)?)
        .ok_or(FontError::UnexpectedEof)?
        .try_into()
        .map_err(|_| FontError::UnexpectedEof)
}
#[inline]
pub(crate) fn u16_at(d: &[u8], o: usize) -> Result<u16, FontError> {
    Ok(u16::from_be_bytes(bytes_at::<2>(d, o)?))
}
#[inline]
pub(crate) fn i16_at(d: &[u8], o: usize) -> Result<i16, FontError> {
    Ok(u16_at(d, o)? as i16)
}
#[inline]
pub(crate) fn u32_at(d: &[u8], o: usize) -> Result<u32, FontError> {
    Ok(u32::from_be_bytes(bytes_at::<4>(d, o)?))
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn seek(&mut self, offset: usize) -> Result<(), FontError> {
        if offset > self.data.len() {
            return Err(FontError::UnexpectedEof);
        }
        self.pos = offset;
        Ok(())
    }
    fn skip(&mut self, count: usize) -> Result<(), FontError> {
        self.seek(
            self.pos
                .checked_add(count)
                .ok_or(FontError::UnexpectedEof)?,
        )
    }
    fn read_bytes<const N: usize>(&mut self) -> Result<[u8; N], FontError> {
        let out = bytes_at::<N>(self.data, self.pos)?;
        self.pos += N;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, FontError> {
        Ok(self.read_bytes::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, FontError> {
        Ok(u16::from_be_bytes(self.read_bytes::<2>()?))
    }
    fn i8(&mut self) -> Result<i8, FontError> {
        Ok(self.u8()? as i8)
    }
    fn i16(&mut self) -> Result<i16, FontError> {
        Ok(i16::from_be_bytes(self.read_bytes::<2>()?))
    }
    fn f2dot14(&mut self) -> Result<f32, FontError> {
        Ok(f32::from(self.i16()?) / 16384.0)
    }
    fn u32(&mut self) -> Result<u32, FontError> {
        Ok(u32::from_be_bytes(self.read_bytes::<4>()?))
    }
    fn u16_vec(&mut self, n: usize) -> Result<Vec<u16>, FontError> {
        (0..n).map(|_| self.u16()).collect()
    }
    fn i16_vec(&mut self, n: usize) -> Result<Vec<i16>, FontError> {
        (0..n).map(|_| self.i16()).collect()
    }
}

#[derive(Debug, Clone)]
struct CmapFormat4 {
    end_codes: Vec<u16>,
    start_codes: Vec<u16>,
    id_deltas: Vec<i16>,
    id_range_offsets: Vec<u16>,
    glyph_id_array: Vec<u16>,
}

impl CmapFormat4 {
    fn parse(subtable: &[u8]) -> Result<Self, FontError> {
        let mut r = Reader::new(subtable);
        if r.u16()? != 4 {
            return Err(FontError::UnsupportedCmap);
        }
        let length = usize::from(r.u16()?);
        if length > subtable.len() || length < 14 {
            return Err(FontError::MalformedTable("cmap length"));
        }
        r.skip(2)?;
        let seg_x2 = usize::from(r.u16()?);
        if seg_x2 == 0 || seg_x2 % 2 != 0 {
            return Err(FontError::MalformedTable("segCountX2"));
        }
        let seg_count = seg_x2 / 2;
        r.skip(6)?;
        let end_codes = r.u16_vec(seg_count)?;
        r.skip(2)?;
        let (start_codes, id_deltas, id_range_offsets) = (
            r.u16_vec(seg_count)?,
            r.i16_vec(seg_count)?,
            r.u16_vec(seg_count)?,
        );
        let glyph_id_array = r.u16_vec(length.saturating_sub(r.pos) / 2)?;
        Ok(Self {
            end_codes,
            start_codes,
            id_deltas,
            id_range_offsets,
            glyph_id_array,
        })
    }

    fn lookup(&self, ch: char) -> Option<u16> {
        let code = u16::try_from(u32::from(ch)).ok()?;
        let idx = self.end_codes.partition_point(|&end| end < code);
        if idx >= self.start_codes.len() || code < self.start_codes[idx] {
            return None;
        }
        let (range_offset, delta) = (self.id_range_offsets[idx], self.id_deltas[idx]);
        let gid = if range_offset == 0 {
            code.wrapping_add(delta as u16)
        } else {
            let word_off =
                usize::from(range_offset / 2) + usize::from(code - self.start_codes[idx]);
            let raw = *self
                .glyph_id_array
                .get(word_off.checked_sub(self.id_range_offsets.len() - idx)?)?;
            if raw == 0 {
                0
            } else {
                raw.wrapping_add(delta as u16)
            }
        };
        (gid != 0).then_some(gid)
    }
}

#[derive(Debug, Clone)]
struct CmapFormat12 {
    groups: Vec<(u32, u32, u32)>,
}

impl CmapFormat12 {
    fn parse(subtable: &[u8]) -> Result<Self, FontError> {
        let mut r = Reader::new(subtable);
        if r.u16()? != 12 {
            return Err(FontError::UnsupportedCmap);
        }
        r.skip(2)?;
        let length = r.u32()? as usize;
        if length > subtable.len() || length < 16 {
            return Err(FontError::MalformedTable("cmap12 length"));
        }
        r.skip(4)?;
        let num_groups = r.u32()? as usize;
        if num_groups
            .checked_mul(12)
            .and_then(|b| b.checked_add(16))
            .is_none_or(|b| b > length)
        {
            return Err(FontError::UnexpectedEof);
        }
        let mut groups = Vec::with_capacity(num_groups);
        for _ in 0..num_groups {
            groups.push((r.u32()?, r.u32()?, r.u32()?));
        }
        Ok(Self { groups })
    }

    fn lookup(&self, ch: char) -> Option<u16> {
        let code = u32::from(ch);
        let &(start, end, start_gid) = self
            .groups
            .get(self.groups.partition_point(|&(_, e, _)| e < code))?;
        if code < start || code > end {
            return None;
        }
        let gid = u16::try_from(start_gid.checked_add(code - start)?).ok()?;
        (gid != 0).then_some(gid)
    }
}

#[derive(Debug, Clone)]
enum CmapTable {
    Format4(CmapFormat4),
    Format12(CmapFormat12),
}

impl CmapTable {
    fn lookup(&self, ch: char) -> Option<u16> {
        match self {
            Self::Format4(c) => c.lookup(ch),
            Self::Format12(c) => c.lookup(ch),
        }
    }
}

#[derive(Debug, Clone)]
enum GlyphOutlines {
    Truetype {
        loca: Vec<usize>,
        glyf: Vec<u8>,
    },
    Cff(CffTable),
    /// Drawn by `skrifa` from the file's own bytes: a system font may be CID-keyed, and is too big to hold twice.
    System,
}

/// Glyph faces from here up are [`system`] fonts; below are the face itself and its fallbacks.
const SYSTEM_FACES: usize = 1 << 16;

type HintCacheEntry = (u16, u64, Option<Arc<HintingInstance>>);

#[derive(Clone, Default)]
struct HintCache {
    entries: Arc<Mutex<Vec<HintCacheEntry>>>,
}

impl fmt::Debug for HintCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = self.entries.lock().map_or(0, |g| g.len());
        f.debug_struct("HintCache").field("len", &len).finish()
    }
}

#[derive(Debug, Clone)]
pub struct FontFace {
    pub units_per_em: u16,
    pub ascent: i16,
    pub descent: i16,
    pub line_gap: i16,
    pub num_glyphs: u16,
    pub x_min: i16,
    pub y_min: i16,
    pub x_max: i16,
    pub y_max: i16,
    content_hash: u64,
    raw_bytes: Arc<[u8]>,
    face_index: u32,
    hint_cache: HintCache,
    hmtx: Vec<(u16, i16)>,
    cmap: CmapTable,
    ascii_glyphs: [u16; 128],
    outlines: GlyphOutlines,
    fvar: Option<FvarTable>,
    gvar: Option<GvarTable>,
    hvar: Option<HvarTable>,
    gsub: Option<GsubTable>,
    gpos: Option<GposTable>,
    kern: Option<KernTable>,
    fallbacks: Vec<Arc<FontFace>>,
}

impl FontFace {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FontError> {
        Self::parse(bytes)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, FontError> {
        Self::parse_with(bytes, false, 0)
    }

    /// Parses a font file at TrueType Collection index `face_index` (or face `0` for non-TTC fonts).
    pub fn parse_at(bytes: &[u8], face_index: u32) -> Result<Self, FontError> {
        Self::parse_with(bytes, false, face_index)
    }

    /// Parses a font file of this computer. Its outlines stay in the file's bytes.
    pub(crate) fn parse_system(bytes: &[u8]) -> Result<Self, FontError> {
        Self::parse_with(bytes, true, 0)
    }

    /// Parses a font file of this computer at TrueType Collection index `face_index`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn parse_system_at(bytes: &[u8], face_index: u32) -> Result<Self, FontError> {
        Self::parse_with(bytes, true, face_index)
    }

    fn parse_with(bytes: &[u8], system: bool, requested_index: u32) -> Result<Self, FontError> {
        let mut r = Reader::new(bytes);
        let mut ver = r.u32()?;
        let mut resolved_index = 0u32;
        // A collection (`.ttc`) lists its fonts; pick `requested_index` when in range, else 0.
        if ver == 0x7474_6366 {
            r.seek(8)?;
            let num_fonts = r.u32()?;
            if num_fonts == 0 {
                return Err(FontError::MalformedTable("ttc numFonts"));
            }
            resolved_index = if requested_index < num_fonts {
                requested_index
            } else {
                0
            };
            let entry_off = 12usize
                .checked_add((resolved_index as usize).saturating_mul(4))
                .ok_or(FontError::UnexpectedEof)?;
            r.seek(entry_off)?;
            let face_off = r.u32()? as usize;
            r.seek(face_off)?;
            ver = r.u32()?;
        }
        if ver != 0x0001_0000 && ver != 0x7472_7565 && ver != 0x4F54_544F {
            return Err(FontError::InvalidSfntVersion(ver));
        }
        let num_tables = usize::from(r.u16()?);
        r.skip(6)?;
        let mut tables = Vec::with_capacity(num_tables);
        for _ in 0..num_tables {
            let tag = r.read_bytes::<4>()?;
            r.skip(4)?;
            let (offset, length) = (r.u32()? as usize, r.u32()? as usize);
            let end = offset
                .checked_add(length)
                .ok_or(FontError::TableOutOfBounds(tag))?;
            if end > bytes.len() {
                return Err(FontError::TableOutOfBounds(tag));
            }
            tables.push((tag, offset..end));
        }
        let opt_table = |tag: [u8; 4]| {
            tables
                .iter()
                .find(|(t, _)| *t == tag)
                .map(|(_, rng)| &bytes[rng.clone()])
        };
        let table = |tag: [u8; 4]| opt_table(tag).ok_or(FontError::MissingTable(tag));

        let head = table(*b"head")?;
        if head.len() < 54 {
            return Err(FontError::MalformedTable("head"));
        }
        let mut hr = Reader::new(head);
        hr.seek(18)?;
        let units_per_em = hr.u16()?;
        hr.seek(36)?;
        let (x_min, y_min, x_max, y_max) = (hr.i16()?, hr.i16()?, hr.i16()?, hr.i16()?);
        hr.seek(50)?;
        let loca_fmt = hr.i16()?;

        let mut hhr = Reader::new(table(*b"hhea")?);
        hhr.seek(4)?;
        let (mut ascent, mut descent, mut line_gap) = (hhr.i16()?, hhr.i16()?, hhr.i16()?);
        hhr.seek(34)?;
        let num_hmetrics = usize::from(hhr.u16()?);
        // Honor OpenType OS/2 USE_TYPO_METRICS (bit 7 of fsSelection) when present, matching skrifa/HarfBuzz.
        if let Some(os2) = opt_table(*b"OS/2")
            && os2.len() >= 74
        {
            let mut or = Reader::new(os2);
            or.seek(62)?;
            let fs_selection = or.u16()?;
            if (fs_selection & 0x0080) != 0 {
                or.seek(68)?;
                let (ta, td, tg) = (or.i16()?, or.i16()?, or.i16()?);
                if ta > 0 || td < 0 {
                    (ascent, descent, line_gap) = (ta, td, tg);
                }
            }
        }

        let mut mr = Reader::new(table(*b"maxp")?);
        mr.seek(4)?;
        let num_glyphs = mr.u16()?;

        let mut hmr = Reader::new(table(*b"hmtx")?);
        let (mut hmtx, mut last_adv) = (Vec::with_capacity(usize::from(num_glyphs)), 0u16);
        for _ in 0..num_hmetrics {
            last_adv = hmr.u16()?;
            hmtx.push((last_adv, hmr.i16()?));
        }
        for _ in num_hmetrics..usize::from(num_glyphs) {
            hmtx.push((last_adv, hmr.i16()?));
        }

        let cmap = parse_cmap(table(*b"cmap")?)?;
        let mut ascii_glyphs = [0u16; 128];
        for (i, slot) in ascii_glyphs.iter_mut().enumerate() {
            if let Some(gid) = cmap.lookup(char::from(i as u8))
                && gid < num_glyphs
            {
                *slot = gid;
            }
        }
        let outlines = if system {
            GlyphOutlines::System
        } else if let Some(cff_bytes) = opt_table(*b"CFF ") {
            GlyphOutlines::Cff(CffTable::parse(cff_bytes)?)
        } else {
            let (glyf_bytes, mut lr, loca_len) = (
                table(*b"glyf")?,
                Reader::new(table(*b"loca")?),
                usize::from(num_glyphs) + 1,
            );
            let loca = match loca_fmt {
                0 => lr
                    .u16_vec(loca_len)?
                    .into_iter()
                    .map(|v| usize::from(v) * 2)
                    .collect(),
                1 => (0..loca_len)
                    .map(|_| lr.u32().map(|v| v as usize))
                    .collect::<Result<_, _>>()?,
                _ => return Err(FontError::MalformedTable("indexToLocFormat")),
            };
            GlyphOutlines::Truetype {
                loca,
                glyf: glyf_bytes.to_vec(),
            }
        };

        Ok(Self {
            units_per_em,
            ascent,
            descent,
            line_gap,
            num_glyphs,
            x_min,
            y_min,
            x_max,
            y_max,
            content_hash: fnv1a_64_face(bytes, resolved_index),
            raw_bytes: Arc::from(bytes),
            face_index: resolved_index,
            hint_cache: HintCache::default(),
            hmtx,
            cmap,
            ascii_glyphs,
            outlines,
            fvar: opt_table(*b"fvar").and_then(|d| FvarTable::parse(d).ok()),
            gvar: opt_table(*b"gvar").and_then(|d| GvarTable::parse(d).ok()),
            hvar: opt_table(*b"HVAR").and_then(|d| HvarTable::parse(d).ok()),
            gsub: opt_table(*b"GSUB").and_then(|d| GsubTable::parse(d).ok()),
            gpos: opt_table(*b"GPOS").and_then(|d| GposTable::parse(d).ok()),
            kern: opt_table(*b"kern").and_then(|d| KernTable::parse(d).ok()),
            fallbacks: Vec::new(),
        })
    }

    #[inline]
    #[must_use]
    pub const fn content_hash(&self) -> u64 {
        self.content_hash
    }
    /// Resolved TrueType Collection face index (`0` for standalone font files).
    #[inline]
    #[must_use]
    pub const fn face_index(&self) -> u32 {
        self.face_index
    }
    /// Font-wide ink ascent in font units (`ascent.max(y_max)`, clamped against malformed `head.yMax`).
    #[inline]
    #[must_use]
    pub const fn ink_ascent(&self) -> i16 {
        let cap = self.ascent.saturating_add((self.units_per_em / 2) as i16);
        let ym = if self.y_max > cap { cap } else { self.y_max };
        if ym > self.ascent { ym } else { self.ascent }
    }
    /// Font-wide ink descent in font units (`descent.min(y_min)`, clamped against malformed `head.yMin`).
    #[inline]
    #[must_use]
    pub const fn ink_descent(&self) -> i16 {
        let floor = self.descent.saturating_sub((self.units_per_em / 2) as i16);
        let ym = if self.y_min < floor {
            floor
        } else {
            self.y_min
        };
        if ym < self.descent { ym } else { self.descent }
    }
    #[inline]
    #[must_use]
    pub fn fallbacks(&self) -> &[std::sync::Arc<Self>] {
        &self.fallbacks
    }
    /// Returns a cloned face with `fallback` appended to its glyph fallback chain and folded into `content_hash`.
    #[must_use]
    pub fn with_fallback(&self, fallback: std::sync::Arc<Self>) -> Self {
        let mut next = self.clone();
        if fallback.content_hash != next.content_hash
            && !next
                .fallbacks
                .iter()
                .any(|f| f.content_hash == fallback.content_hash)
        {
            next.content_hash =
                (next.content_hash ^ fallback.content_hash).wrapping_mul(0x0100_0000_01b3);
            next.fallbacks.push(fallback);
        }
        next
    }
    /// This face, its fallbacks, and the system fonts in use so far.
    pub fn faces(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self)
            .chain(self.fallbacks.iter().map(Arc::as_ref))
            .chain(system::loaded())
    }
    /// Whether this is a font of the computer, whose widest ornament says nothing about its text.
    #[inline]
    #[must_use]
    pub const fn is_system(&self) -> bool {
        matches!(self.outlines, GlyphOutlines::System)
    }
    #[inline]
    #[must_use]
    pub fn face_at(&self, idx: usize) -> &Self {
        if idx == 0 {
            self
        } else if idx >= SYSTEM_FACES {
            system::face(idx - SYSTEM_FACES).unwrap_or(self)
        } else {
            self.fallbacks
                .get(idx - 1)
                .map_or(self, std::sync::Arc::as_ref)
        }
    }

    #[inline]
    pub fn glyph_index(&self, ch: char) -> Option<u16> {
        if (ch as u32) < 128 {
            let g = self.ascii_glyphs[ch as usize];
            return (g != 0 || self.cmap.lookup(ch) == Some(0)).then_some(g);
        }
        self.cmap.lookup(ch).filter(|&gid| gid < self.num_glyphs)
    }
    #[inline]
    #[must_use]
    pub fn glyph_id(&self, ch: char) -> u16 {
        if (ch as u32) < 128 {
            self.ascii_glyphs[ch as usize]
        } else {
            self.glyph_index(ch).unwrap_or(0)
        }
    }

    #[must_use]
    pub fn kerning(&self, left: u16, right: u16) -> i16 {
        if let Some(ref gpos) = self.gpos
            && let Some(k) = gpos.kerning(left, right)
        {
            return k;
        }
        self.kern.as_ref().map_or(0, |k| k.kerning(left, right))
    }

    #[must_use]
    pub fn shape_ligatures(&self, glyphs: &[u16]) -> Vec<u16> {
        self.gsub
            .as_ref()
            .map_or_else(|| glyphs.to_vec(), |g| g.apply_ligatures(glyphs))
    }

    #[must_use]
    pub fn advance_width_for_axes(&self, gid: u16, axes: &[(&str, f32)]) -> f32 {
        let base = self
            .hmtx
            .get(usize::from(gid))
            .map_or(0.0, |&(adv, _)| f32::from(adv));
        let (Some(fvar), Some(hvar)) = (&self.fvar, &self.hvar) else {
            return base;
        };
        (base + hvar.advance_width_delta(gid, &fvar.normalize_axes(axes))).max(0.0)
    }

    #[must_use]
    pub fn rasterize_glyph_with_axes(
        &self,
        gid: u16,
        px_size: f32,
        axes: &[(&str, f32)],
    ) -> Option<RasterizedGlyph> {
        let mut scratch = RasterScratch::default();
        self.rasterize_glyph_subpixel(gid, px_size, 0.0, axes, &mut scratch)
    }

    #[must_use]
    pub fn rasterize_glyph_subpixel(
        &self,
        gid: u16,
        px_size: f32,
        subpx_x: f32,
        axes: &[(&str, f32)],
        scratch: &mut RasterScratch,
    ) -> Option<RasterizedGlyph> {
        let outline = self.outline_glyph_with_axes(gid, axes).ok()?;
        Some(rasterize_outline_subpixel(
            &outline, px_size, subpx_x, scratch,
        ))
    }

    #[must_use]
    pub fn rasterize_glyph_sdf(
        &self,
        gid: u16,
        px_size: f32,
        spread_px: f32,
        axes: &[(&str, f32)],
        scratch: &mut RasterScratch,
    ) -> Option<RasterizedGlyph> {
        let outline = self.outline_glyph_with_axes(gid, axes).ok()?;
        Some(rasterize_outline_sdf(&outline, px_size, spread_px, scratch))
    }

    #[inline]
    fn advance_with_coords(&self, gid: u16, coords: Option<&[f32]>) -> f32 {
        let base = self
            .hmtx
            .get(usize::from(gid))
            .map_or(0.0, |&(adv, _)| f32::from(adv));
        match (coords, &self.hvar) {
            (Some(c), Some(hvar)) => (base + hvar.advance_width_delta(gid, c)).max(0.0),
            _ => base,
        }
    }

    /// Zero-allocation text width measurement (skips `Vec<ShapedGlyph>` when no GSUB ligatures exist).
    #[must_use]
    pub fn measure_text_width(&self, text: &str, px_size: f32, axes: &[(&str, f32)]) -> f32 {
        if !px_size.is_finite() || px_size <= 0.0 || text.is_empty() || self.units_per_em == 0 {
            return 0.0;
        }
        if morf_text::has_rtl(text)
            || (self.can_fall_back() && text.chars().any(|c| self.glyph_index(c).is_none()))
        {
            return self
                .shape_text_with_fallbacks(text, px_size, axes)
                .last()
                .map_or(0.0, |(_, g)| g.x_offset + g.x_advance)
                .max(0.0);
        }
        let scale = px_size / f32::from(self.units_per_em);
        let norm = if !axes.is_empty() && self.hvar.is_some() {
            self.fvar.as_ref().map(|f| f.normalize_axes(axes))
        } else {
            None
        };
        let (coords, has_kern) = (norm.as_deref(), self.gpos.is_some() || self.kern.is_some());
        if self.gsub.is_none() {
            let (mut total, mut prev) = (0.0f32, None::<u16>);
            for ch in text.chars() {
                let gid = self.glyph_id(ch);
                if has_kern && let Some(p) = prev {
                    total += f32::from(self.kerning(p, gid));
                }
                total += self.advance_with_coords(gid, coords);
                prev = Some(gid);
            }
            return total * scale;
        }
        let glyphs =
            self.shape_ligatures(&text.chars().map(|ch| self.glyph_id(ch)).collect::<Vec<_>>());
        glyphs.iter().enumerate().fold(0.0f32, |total, (i, &gid)| {
            let kern_fu = if has_kern {
                glyphs
                    .get(i + 1)
                    .map_or(0.0, |&next| f32::from(self.kerning(gid, next)))
            } else {
                0.0
            };
            total + self.advance_with_coords(gid, coords) + kern_fu
        }) * scale
    }

    #[must_use]
    pub fn shape_text(&self, text: &str, px_size: f32, axes: &[(&str, f32)]) -> Vec<ShapedGlyph> {
        if !px_size.is_finite() || px_size <= 0.0 || text.is_empty() {
            return Vec::new();
        }
        let scale = if self.units_per_em == 0 {
            0.0
        } else {
            px_size / f32::from(self.units_per_em)
        };
        let norm = if !axes.is_empty() && self.hvar.is_some() {
            self.fvar.as_ref().map(|f| f.normalize_axes(axes))
        } else {
            None
        };
        let (coords, has_kern) = (norm.as_deref(), self.gpos.is_some() || self.kern.is_some());
        let mut out = Vec::with_capacity(text.len());
        let mut cursor_x = 0.0f32;
        let mut emit = |gid: u16, next: Option<u16>| {
            let kern_fu = if has_kern {
                next.map_or(0.0, |n| f32::from(self.kerning(gid, n)))
            } else {
                0.0
            };
            let x_advance = (self.advance_with_coords(gid, coords) + kern_fu) * scale;
            out.push(ShapedGlyph {
                glyph_id: gid,
                x_offset: cursor_x,
                x_advance,
            });
            cursor_x += x_advance;
        };
        if self.gsub.is_none() {
            let mut it = text.chars().peekable();
            while let Some(ch) = it.next() {
                emit(self.glyph_id(ch), it.peek().map(|&nc| self.glyph_id(nc)));
            }
        } else {
            let glyphs =
                self.shape_ligatures(&text.chars().map(|ch| self.glyph_id(ch)).collect::<Vec<_>>());
            for (i, &gid) in glyphs.iter().enumerate() {
                emit(gid, glyphs.get(i + 1).copied());
            }
        }
        out
    }

    #[inline]
    fn can_fall_back(&self) -> bool {
        !self.fallbacks.is_empty() || system::enabled()
    }

    /// Shapes one line of `text` across `self` (face index 0), `self.fallbacks` (`1..=fallbacks.len()`) and
    /// the [`system`] fonts, switching runs to the first face that has a missing glyph. Hebrew and Arabic
    /// come out joined and in visual order.
    #[must_use]
    pub fn shape_text_with_fallbacks(
        &self,
        text: &str,
        px_size: f32,
        axes: &[(&str, f32)],
    ) -> Vec<(usize, ShapedGlyph)> {
        if !px_size.is_finite() || px_size <= 0.0 || text.is_empty() {
            return Vec::new();
        }
        let visual = morf_text::has_rtl(text).then(|| morf_text::visual_order(text));
        let text = visual.as_deref().unwrap_or(text);
        if !self.can_fall_back() || text.chars().all(|c| self.glyph_index(c).is_some()) {
            return self
                .shape_text(text, px_size, axes)
                .into_iter()
                .map(|g| (0, g))
                .collect();
        }
        let pick = |ch: char| -> usize {
            if self.glyph_index(ch).is_some() {
                return 0;
            }
            for (i, fb) in self.fallbacks.iter().enumerate() {
                if fb.glyph_index(ch).is_some() {
                    return i + 1;
                }
            }
            system::slot_with(ch).map_or(0, |s| SYSTEM_FACES + s)
        };
        let (mut out, mut pen_x, mut run_start, mut cur_face) = (
            Vec::with_capacity(text.len()),
            0.0f32,
            0usize,
            None::<usize>,
        );
        let flush = |fi: usize, run: &str, pen: &mut f32, out: &mut Vec<(usize, ShapedGlyph)>| {
            let face = self.face_at(fi);
            let shaped = face.shape_text(run, px_size, axes);
            let run_w = shaped.last().map_or(0.0, |g| g.x_offset + g.x_advance);
            for mut g in shaped {
                g.x_offset += *pen;
                out.push((fi, g));
            }
            *pen += run_w;
        };
        for (idx, ch) in text.char_indices() {
            let fi = pick(ch);
            match cur_face {
                Some(prev) if prev != fi => {
                    flush(prev, &text[run_start..idx], &mut pen_x, &mut out);
                    run_start = idx;
                    cur_face = Some(fi);
                }
                None => {
                    run_start = idx;
                    cur_face = Some(fi);
                }
                _ => {}
            }
        }
        if let Some(fi) = cur_face {
            flush(fi, &text[run_start..], &mut pen_x, &mut out);
        }
        out
    }

    pub fn outline_char(&self, ch: char) -> Result<Option<GlyphOutline>, FontError> {
        self.glyph_index(ch)
            .map(|gid| self.outline_glyph(gid))
            .transpose()
    }
    pub fn outline_glyph(&self, glyph_id: u16) -> Result<GlyphOutline, FontError> {
        self.outline_glyph_with_coords(glyph_id, 0, &[])
    }

    pub fn outline_glyph_with_axes(
        &self,
        glyph_id: u16,
        axes: &[(&str, f32)],
    ) -> Result<GlyphOutline, FontError> {
        let norm = if !axes.is_empty() {
            self.fvar.as_ref().map(|f| f.normalize_axes(axes))
        } else {
            None
        };
        let coords = norm.as_deref().unwrap_or(&[]);
        let mut outline = if self.is_system() {
            self.outline_from_file(glyph_id, axes)?
        } else {
            self.outline_glyph_with_coords(glyph_id, 0, coords)?
        };
        outline.advance_width = self
            .advance_with_coords(glyph_id, norm.as_deref())
            .round()
            .clamp(0.0, f32::from(u16::MAX)) as u16;
        Ok(outline)
    }

    /// The unhinted outline `skrifa` reads from this face's own bytes.
    fn outline_from_file(&self, gid: u16, axes: &[(&str, f32)]) -> Result<GlyphOutline, FontError> {
        let &(advance_width, left_side_bearing) = self
            .hmtx
            .get(usize::from(gid))
            .ok_or(FontError::InvalidGlyphId(gid))?;
        let font = FontRef::from_index(&self.raw_bytes, self.face_index)
            .map_err(|_| FontError::MalformedTable("sfnt"))?;
        let glyph = font
            .outline_glyphs()
            .get(GlyphId::from(gid))
            .ok_or(FontError::InvalidGlyphId(gid))?;
        let location = font
            .axes()
            .location(axes.iter().copied().filter(|&(_, v)| v.is_finite()));
        let mut pen = HintOutlinePen::new(1.0);
        let drawn = glyph.draw(
            DrawSettings::unhinted(Size::unscaled(), LocationRef::from(&location)),
            &mut pen,
        );
        if drawn.is_err() || pen.non_finite {
            return Err(FontError::MalformedTable("glyph"));
        }
        pen.finish_contour();
        let bbox = compute_bbox(&pen.contours);
        Ok(GlyphOutline {
            glyph_id: gid,
            units_per_em: self.units_per_em,
            contours: pen.contours,
            bbox,
            advance_width,
            left_side_bearing,
        })
    }

    /// Returns a pixel-grid-hinted outline for `gid` at `px_size`, scaled back into font-unit space
    /// while preserving linear advance metrics (`preserve_linear_metrics: true`).
    /// Falls back to [`Self::outline_glyph_with_axes`] for non-positive, non-finite, or hero (`> 48 px`) sizes
    /// or when `skrifa` cannot hint a minimal/synthetic SFNT.
    pub fn outline_glyph_hinted(
        &self,
        gid: u16,
        px_size: f32,
        axes: &[(&str, f32)],
    ) -> Result<GlyphOutline, FontError> {
        let idx = usize::from(gid);
        if idx >= usize::from(self.num_glyphs) {
            return Err(FontError::InvalidGlyphId(gid));
        }
        let hint_q6 = hint_size_q6(px_size);
        if hint_q6 == 0 || self.units_per_em == 0 {
            return self.outline_glyph_with_axes(gid, axes);
        }
        let Ok(font_ref) = FontRef::from_index(&self.raw_bytes, self.face_index) else {
            return self.outline_glyph_with_axes(gid, axes);
        };
        let outlines = font_ref.outline_glyphs();
        let Some(glyph) = outlines.get(GlyphId::from(gid)) else {
            return self.outline_glyph_with_axes(gid, axes);
        };
        let location = if !axes.is_empty() && self.fvar.is_some() {
            font_ref
                .axes()
                .location(axes.iter().copied().filter(|&(_, v)| v.is_finite()))
        } else {
            Location::default()
        };
        let loc_ref = LocationRef::from(&location);
        let axes_hash = hash_location_coords(loc_ref);
        let Some(hinter) = self.cached_hinter(&outlines, hint_q6, axes_hash, loc_ref) else {
            return self.outline_glyph_with_axes(gid, axes);
        };
        let hint_px = hint_px_from_q6(hint_q6);
        let inv_scale = f32::from(self.units_per_em) / hint_px;
        let mut pen = HintOutlinePen::new(inv_scale);
        if glyph
            .draw(DrawSettings::hinted(&hinter, false), &mut pen)
            .is_err()
            || pen.non_finite
        {
            return self.outline_glyph_with_axes(gid, axes);
        }
        pen.finish_contour();
        let bbox = compute_bbox(&pen.contours);
        let norm = if !axes.is_empty() {
            self.fvar.as_ref().map(|f| f.normalize_axes(axes))
        } else {
            None
        };
        let advance_width = self
            .advance_with_coords(gid, norm.as_deref())
            .round()
            .clamp(0.0, f32::from(u16::MAX)) as u16;
        let left_side_bearing = self.hmtx[idx].1;
        Ok(GlyphOutline {
            glyph_id: gid,
            units_per_em: self.units_per_em,
            contours: pen.contours,
            bbox,
            advance_width,
            left_side_bearing,
        })
    }

    fn cached_hinter(
        &self,
        outlines: &skrifa::OutlineGlyphCollection<'_>,
        hint_q6: u16,
        axes_hash: u64,
        loc_ref: LocationRef<'_>,
    ) -> Option<Arc<HintingInstance>> {
        let want_coords = if loc_ref.is_default() {
            &[][..]
        } else {
            loc_ref.coords()
        };
        {
            let mut guard = self
                .hint_cache
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = guard.iter().position(|(p, h, inst)| {
                *p == hint_q6
                    && *h == axes_hash
                    && inst
                        .as_ref()
                        .is_none_or(|hi| hi.location().coords() == want_coords)
            }) {
                let hit = guard[pos].2.clone();
                let last = guard.len() - 1;
                if pos != last {
                    let entry = guard.remove(pos);
                    guard.push(entry);
                }
                return hit;
            }
        }
        let hint_px = hint_px_from_q6(hint_q6);
        // Use the vertical-only autohinter for TrueType outlines (matching FreeType's FT_LOAD_TARGET_LIGHT)
        // so modern variable/Google Fonts TTFs that ship a stub `prep` table without glyph bytecode still get
        // crisp horizontal stem snapping; keep `Engine::AutoFallback` for CFF/OTF native stem hinting.
        let engine = match self.outlines {
            GlyphOutlines::Truetype { .. } | GlyphOutlines::System => Engine::Auto(None),
            GlyphOutlines::Cff(_) => Engine::AutoFallback,
        };
        let opts = HintingOptions {
            engine,
            target: Target::Smooth {
                mode: SmoothMode::Light,
                preserve_linear_metrics: true,
                symmetric_rendering: false,
            },
        };
        let built = HintingInstance::new(outlines, Size::new(hint_px), loc_ref, opts)
            .ok()
            .map(Arc::new);
        {
            let mut guard = self
                .hint_cache
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = guard.iter().find(|(p, h, inst)| {
                *p == hint_q6
                    && *h == axes_hash
                    && inst
                        .as_ref()
                        .is_none_or(|hi| hi.location().coords() == want_coords)
            }) {
                return existing.2.clone();
            }
            if guard.len() >= HINT_CACHE_CAPACITY {
                guard.remove(0);
            }
            guard.push((hint_q6, axes_hash, built.clone()));
        }
        built
    }

    fn outline_glyph_with_coords(
        &self,
        glyph_id: u16,
        depth: u8,
        coords: &[f32],
    ) -> Result<GlyphOutline, FontError> {
        if depth > MAX_COMPOUND_DEPTH {
            return Err(FontError::CompoundRecursionLimit(glyph_id));
        }
        let idx = usize::from(glyph_id);
        if idx >= usize::from(self.num_glyphs) {
            return Err(FontError::InvalidGlyphId(glyph_id));
        }
        let (advance_width, left_side_bearing) = self.hmtx[idx];

        match &self.outlines {
            GlyphOutlines::System => self.outline_from_file(glyph_id, &[]),
            GlyphOutlines::Cff(cff) => {
                let (contours, bbox) = cff.outline_glyph(glyph_id)?;
                Ok(GlyphOutline {
                    glyph_id,
                    units_per_em: self.units_per_em,
                    contours,
                    bbox,
                    advance_width,
                    left_side_bearing,
                })
            }
            GlyphOutlines::Truetype { loca, glyf } => {
                let (start, end) = (loca[idx], loca[idx + 1]);
                if start > end || end > glyf.len() {
                    return Err(FontError::MalformedTable("loca"));
                }
                if start == end {
                    return Ok(GlyphOutline {
                        glyph_id,
                        units_per_em: self.units_per_em,
                        contours: Vec::new(),
                        bbox: BBox::default(),
                        advance_width,
                        left_side_bearing,
                    });
                }
                let mut r = Reader::new(&glyf[start..end]);
                let num_contours = r.i16()?;
                let mut bbox = BBox {
                    x_min: r.i16()?,
                    y_min: r.i16()?,
                    x_max: r.i16()?,
                    y_max: r.i16()?,
                };
                let contours = if num_contours < 0 {
                    self.decode_compound_contours(&mut r, depth, coords)?
                } else if num_contours == 0 {
                    Vec::new()
                } else {
                    let end_pts: Vec<usize> = r
                        .u16_vec(num_contours as usize)?
                        .into_iter()
                        .map(usize::from)
                        .collect();
                    let total_pts = end_pts
                        .last()
                        .copied()
                        .and_then(|v| v.checked_add(1))
                        .ok_or(FontError::MalformedTable("glyf"))?;
                    let mut first = 0usize;
                    for &last in &end_pts {
                        if last < first || last >= total_pts {
                            return Err(FontError::MalformedTable("glyf"));
                        }
                        first = last + 1;
                    }
                    let instr_len = usize::from(r.u16()?);
                    r.skip(instr_len)?;
                    let mut flags = Vec::with_capacity(total_pts);
                    while flags.len() < total_pts {
                        let f = r.u8()?;
                        flags.push(f);
                        if f & 0x08 != 0 {
                            let add =
                                usize::from(r.u8()?).min(total_pts.saturating_sub(flags.len()));
                            flags.resize(flags.len() + add, f);
                        }
                    }
                    let (mut xs, mut ys) = (
                        decode_coords(&mut r, &flags, 0x02, 0x10)?,
                        decode_coords(&mut r, &flags, 0x04, 0x20)?,
                    );
                    if let Some(ref gvar) = self.gvar
                        && !coords.is_empty()
                    {
                        for (i, &(dx, dy)) in gvar
                            .compute_deltas(glyph_id, &xs, &ys, &end_pts, coords)
                            .iter()
                            .enumerate()
                        {
                            xs[i] += dx;
                            ys[i] += dy;
                        }
                    }
                    let (mut out, mut first) = (Vec::with_capacity(end_pts.len()), 0usize);
                    for &last in &end_pts {
                        out.push(reconstruct_contour(
                            &flags[first..=last],
                            &xs[first..=last],
                            &ys[first..=last],
                        ));
                        first = last + 1;
                    }
                    out
                };
                if num_contours != 0 && self.gvar.is_some() && !coords.is_empty() {
                    bbox = compute_bbox(&contours);
                }
                Ok(GlyphOutline {
                    glyph_id,
                    units_per_em: self.units_per_em,
                    contours,
                    bbox,
                    advance_width,
                    left_side_bearing,
                })
            }
        }
    }

    fn decode_compound_contours(
        &self,
        r: &mut Reader<'_>,
        depth: u8,
        coords: &[f32],
    ) -> Result<Vec<Contour>, FontError> {
        let mut contours = Vec::new();
        loop {
            let (flags, comp_gid) = (r.u16()?, r.u16()?);
            let (dx, dy) = match (flags & 0x0002 != 0, flags & 0x0001 != 0) {
                (true, true) => (f32::from(r.i16()?), f32::from(r.i16()?)),
                (true, false) => (f32::from(r.i8()?), f32::from(r.i8()?)),
                (false, true) => {
                    let _ = (r.u16()?, r.u16()?);
                    (0.0, 0.0)
                }
                (false, false) => {
                    let _ = (r.u8()?, r.u8()?);
                    (0.0, 0.0)
                }
            };
            let (a, b, c, d) = if flags & 0x0008 != 0 {
                let s = r.f2dot14()?;
                (s, 0.0, 0.0, s)
            } else if flags & 0x0040 != 0 {
                (r.f2dot14()?, 0.0, 0.0, r.f2dot14()?)
            } else if flags & 0x0080 != 0 {
                (r.f2dot14()?, r.f2dot14()?, r.f2dot14()?, r.f2dot14()?)
            } else {
                (1.0, 0.0, 0.0, 1.0)
            };
            let xform = |p: Point| Point::new(a * p.x + c * p.y + dx, b * p.x + d * p.y + dy);
            for contour in self
                .outline_glyph_with_coords(comp_gid, depth + 1, coords)?
                .contours
            {
                let segments = contour
                    .segments
                    .into_iter()
                    .map(|seg| match seg {
                        Segment::Line { to } => Segment::Line { to: xform(to) },
                        Segment::Quad { ctrl, to } => Segment::Quad {
                            ctrl: xform(ctrl),
                            to: xform(to),
                        },
                    })
                    .collect();
                contours.push(Contour {
                    start: xform(contour.start),
                    segments,
                });
            }
            if flags & 0x0020 == 0 {
                break;
            }
        }
        Ok(contours)
    }
}

fn fnv1a_64_face(bytes: &[u8], face_index: u32) -> u64 {
    let h = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    if face_index == 0 {
        h
    } else {
        face_index.to_le_bytes().iter().fold(h, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    }
}

fn hash_location_coords(loc: LocationRef<'_>) -> u64 {
    if loc.is_default() {
        return 0;
    }
    loc.coords().iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, c| {
        let b = c.to_bits().to_le_bytes();
        ((h ^ u64::from(b[0])).wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b[1]))
            .wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn flatten_cubic_to_quads(p0: Point, p1: Point, p2: Point, p3: Point, out: &mut Vec<Segment>) {
    let split = |a: Point, b: Point, c: Point, d: Point| {
        let (ab, bc, cd) = (a.midpoint(b), b.midpoint(c), c.midpoint(d));
        let (abc, bcd) = (ab.midpoint(bc), bc.midpoint(cd));
        let mid = abc.midpoint(bcd);
        ((a, ab, abc, mid), (mid, bcd, cd, d))
    };
    let (l, r) = split(p0, p1, p2, p3);
    let ((ll, lr), (rl, rr)) = (split(l.0, l.1, l.2, l.3), split(r.0, r.1, r.2, r.3));
    for (q0, q1, q2, q3) in [ll, lr, rl, rr] {
        out.push(Segment::Quad {
            ctrl: Point::new(
                0.75 * (q1.x + q2.x) - 0.25 * (q0.x + q3.x),
                0.75 * (q1.y + q2.y) - 0.25 * (q0.y + q3.y),
            ),
            to: q3,
        });
    }
}

struct HintOutlinePen {
    inv_scale: f32,
    contours: Vec<Contour>,
    cur_start: Option<Point>,
    cur_pt: Point,
    cur_segs: Vec<Segment>,
    non_finite: bool,
}

impl HintOutlinePen {
    const fn new(inv_scale: f32) -> Self {
        Self {
            inv_scale,
            contours: Vec::new(),
            cur_start: None,
            cur_pt: Point::new(0.0, 0.0),
            cur_segs: Vec::new(),
            non_finite: false,
        }
    }

    #[inline]
    fn pt(&mut self, x: f32, y: f32) -> Point {
        let (px, py) = (x * self.inv_scale, y * self.inv_scale);
        if !px.is_finite() || !py.is_finite() {
            self.non_finite = true;
        }
        Point::new(px, py)
    }

    fn finish_contour(&mut self) {
        if let Some(start) = self.cur_start.take() {
            if !self.cur_segs.is_empty() {
                if (self.cur_pt.x - start.x).abs() > 1e-4 || (self.cur_pt.y - start.y).abs() > 1e-4
                {
                    self.cur_segs.push(Segment::Line { to: start });
                }
                self.contours.push(Contour {
                    start,
                    segments: std::mem::take(&mut self.cur_segs),
                });
            } else {
                self.cur_segs.clear();
            }
        }
    }
}

impl OutlinePen for HintOutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish_contour();
        let p = self.pt(x, y);
        self.cur_start = Some(p);
        self.cur_pt = p;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        if self.cur_start.is_none() {
            self.cur_start = Some(p);
            self.cur_pt = p;
            return;
        }
        self.cur_segs.push(Segment::Line { to: p });
        self.cur_pt = p;
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let c = self.pt(cx0, cy0);
        let p = self.pt(x, y);
        if self.cur_start.is_none() {
            self.cur_start = Some(self.cur_pt);
        }
        self.cur_segs.push(Segment::Quad { ctrl: c, to: p });
        self.cur_pt = p;
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let p0 = self.cur_pt;
        let p1 = self.pt(cx0, cy0);
        let p2 = self.pt(cx1, cy1);
        let p3 = self.pt(x, y);
        if self.cur_start.is_none() {
            self.cur_start = Some(p0);
        }
        flatten_cubic_to_quads(p0, p1, p2, p3, &mut self.cur_segs);
        self.cur_pt = p3;
    }

    fn close(&mut self) {
        self.finish_contour();
    }
}

fn parse_cmap(cmap_bytes: &[u8]) -> Result<CmapTable, FontError> {
    let mut r = Reader::new(cmap_bytes);
    r.skip(2)?;
    let (num_tables, mut best) = (usize::from(r.u16()?), None::<(u8, u16, usize)>);
    for _ in 0..num_tables {
        let (plat, enc, offset) = (r.u16()?, r.u16()?, r.u32()? as usize);
        if offset.checked_add(2).is_none_or(|e| e > cmap_bytes.len()) {
            continue;
        }
        let fmt = u16::from_be_bytes([cmap_bytes[offset], cmap_bytes[offset + 1]]);
        let rank = match (fmt, plat, enc) {
            (12, 3, 10) => 6,
            (12, 0, 4) => 5,
            (12, _, _) => 4,
            (4, 3, 1) => 3,
            (4, 0, 3) => 2,
            (4, _, _) => 1,
            _ => continue,
        };
        if best.is_none_or(|(br, _, _)| rank > br) {
            best = Some((rank, fmt, offset));
            if rank == 6 {
                break;
            }
        }
    }
    match best.ok_or(FontError::UnsupportedCmap)? {
        (_, 12, off) => Ok(CmapTable::Format12(CmapFormat12::parse(
            &cmap_bytes[off..],
        )?)),
        (_, 4, off) => Ok(CmapTable::Format4(CmapFormat4::parse(&cmap_bytes[off..])?)),
        _ => Err(FontError::UnsupportedCmap),
    }
}

fn decode_coords(
    r: &mut Reader<'_>,
    flags: &[u8],
    short_mask: u8,
    same_or_pos_mask: u8,
) -> Result<Vec<f32>, FontError> {
    let (mut coords, mut cur) = (Vec::with_capacity(flags.len()), 0i32);
    for &f in flags {
        let (short, sop) = (f & short_mask != 0, f & same_or_pos_mask != 0);
        cur += if short {
            let v = i32::from(r.u8()?);
            if sop { v } else { -v }
        } else if sop {
            0
        } else {
            i32::from(r.i16()?)
        };
        coords.push(cur as f32);
    }
    Ok(coords)
}

fn reconstruct_contour(flags: &[u8], xs: &[f32], ys: &[f32]) -> Contour {
    let n = flags.len();
    if n == 0 {
        return Contour {
            start: Point::new(0.0, 0.0),
            segments: Vec::new(),
        };
    }
    let (pt, on) = (
        |i: usize| Point::new(xs[i], ys[i]),
        |i: usize| (flags[i] & 0x01) != 0,
    );
    let (start, s0, s1) = if on(0) {
        (pt(0), 1, n)
    } else if on(n - 1) {
        (pt(n - 1), 0, n - 1)
    } else {
        (pt(n - 1).midpoint(pt(0)), 0, n)
    };
    let (mut segments, mut pending) = (Vec::with_capacity(n), None::<Point>);
    for i in s0..s1 {
        let p = pt(i);
        if on(i) {
            segments.push(match pending.take() {
                Some(ctrl) => Segment::Quad { ctrl, to: p },
                None => Segment::Line { to: p },
            });
        } else if let Some(ctrl) = pending.replace(p) {
            segments.push(Segment::Quad {
                ctrl,
                to: ctrl.midpoint(p),
            });
        }
    }
    segments.push(match pending {
        Some(ctrl) => Segment::Quad { ctrl, to: start },
        None => Segment::Line { to: start },
    });
    Contour { start, segments }
}

/// Analytic anti-aliased scanline coverage rasterizer (exact signed-area edge accumulation).
pub fn rasterize_outline(outline: &GlyphOutline, px_size: f32) -> RasterizedGlyph {
    let mut scratch = RasterScratch::default();
    rasterize_outline_subpixel(outline, px_size, 0.0, &mut scratch)
}

/// Subpixel-shifted analytic anti-aliased scanline coverage rasterizer with reusable scratch buffers.
pub fn rasterize_outline_subpixel(
    outline: &GlyphOutline,
    px_size: f32,
    subpx_x: f32,
    scratch: &mut RasterScratch,
) -> RasterizedGlyph {
    let empty = RasterizedGlyph {
        width: 0,
        height: 0,
        bearing_x: 0,
        bearing_y: 0,
        bitmap: Vec::new(),
    };
    if outline.contours.is_empty()
        || !px_size.is_finite()
        || px_size <= 0.0
        || px_size > 2048.0
        || !subpx_x.is_finite()
        || outline.units_per_em == 0
    {
        return empty;
    }
    let subpx_x = if (0.0..1.0).contains(&subpx_x) {
        subpx_x
    } else {
        let f = subpx_x.rem_euclid(1.0);
        if f < 1.0 { f } else { 0.0 }
    };
    let scale = px_size / f32::from(outline.units_per_em);
    scratch.edges.clear();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    let edges = &mut scratch.edges;
    let mut push = |a: Point, b: Point| {
        min_x = min_x.min(a.x).min(b.x);
        min_y = min_y.min(a.y).min(b.y);
        max_x = max_x.max(a.x).max(b.x);
        max_y = max_y.max(a.y).max(b.y);
        edges.push((a, b));
    };
    for c in &outline.contours {
        let mut cur = Point::new(c.start.x * scale + subpx_x, c.start.y * scale);
        for &seg in &c.segments {
            match seg {
                Segment::Line { to } => {
                    let nxt = Point::new(to.x * scale + subpx_x, to.y * scale);
                    push(cur, nxt);
                    cur = nxt;
                }
                Segment::Quad { ctrl, to } => {
                    let p0 = cur;
                    let p1 = Point::new(ctrl.x * scale + subpx_x, ctrl.y * scale);
                    let p2 = Point::new(to.x * scale + subpx_x, to.y * scale);
                    let (ax, ay) = (p0.x - 2.0 * p1.x + p2.x, p0.y - 2.0 * p1.y + p2.y);
                    let steps = ((0.25 * ax.hypot(ay) / 0.1).sqrt().ceil() as usize).clamp(1, 32);
                    if steps == 1 {
                        push(p0, p2);
                    } else {
                        let dt = 1.0 / steps as f32;
                        let dt2 = dt * dt;
                        let (ddx, ddy) = (2.0 * ax * dt2, 2.0 * ay * dt2);
                        let (mut dx, mut dy) = (
                            2.0 * (p1.x - p0.x) * dt + ax * dt2,
                            2.0 * (p1.y - p0.y) * dt + ay * dt2,
                        );
                        let mut prev = p0;
                        for _ in 1..steps {
                            let nxt = Point::new(prev.x + dx, prev.y + dy);
                            dx += ddx;
                            dy += ddy;
                            push(prev, nxt);
                            prev = nxt;
                        }
                        push(prev, p2);
                    }
                    cur = p2;
                }
            }
        }
    }
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return empty;
    }
    let ((x0_px, x1_px), (y0_px, y1_px)) = (
        (min_x.floor() as i32, max_x.ceil() as i32),
        (min_y.floor() as i32, max_y.ceil() as i32),
    );
    let (Some(w), Some(h)) = (x1_px.checked_sub(x0_px), y1_px.checked_sub(y0_px)) else {
        return empty;
    };
    if w <= 0 || h <= 0 || w > 2048 || h > 2048 {
        return empty;
    }
    let (width, height) = (w as usize, h as usize);

    let stride = width + 1;
    scratch.deltas.clear();
    scratch.deltas.resize(height * stride, 0.0);
    let (x0_f, y1_f) = (x0_px as f32, y1_px as f32);
    for &(a, b) in &scratch.edges {
        let (mut x0, mut y0, mut x1, mut y1) = (a.x - x0_f, y1_f - a.y, b.x - x0_f, y1_f - b.y);
        if (y1 - y0).abs() < 1e-6 {
            continue;
        }
        let dir = if y1 > y0 { 1.0f32 } else { -1.0f32 };
        if y0 > y1 {
            std::mem::swap(&mut x0, &mut x1);
            std::mem::swap(&mut y0, &mut y1);
        }
        let (dx_dy, rs, re) = (
            (x1 - x0) / (y1 - y0),
            (y0.floor() as isize).max(0) as usize,
            (y1.ceil() as isize).clamp(0, height as isize) as usize,
        );
        for row in rs..re {
            let (sy0, sy1) = (y0.max(row as f32), y1.min((row + 1) as f32));
            let dy = sy1 - sy0;
            if dy <= 0.0 {
                continue;
            }
            let (sx0, sx1) = (x0 + (sy0 - y0) * dx_dy, x0 + (sy1 - y0) * dx_dy);
            let (xl, xr) = (sx0.min(sx1), sx0.max(sx1));
            let (span, buf) = (
                xr - xl,
                &mut scratch.deltas[row * stride..(row + 1) * stride],
            );
            if span < 1e-6 {
                let (col, d) = (xl.floor() as isize, dir * dy);
                if col < 0 {
                    buf[0] += d;
                } else if (col as usize) < width {
                    let lx = (xl - col as f32).clamp(0.0, 1.0);
                    buf[col as usize] += d * (1.0 - lx);
                    buf[col as usize + 1] += d * lx;
                }
            } else {
                let inv_span = dir * dy / span;
                let mut cx = xl;
                while cx < xr {
                    let col = cx.floor() as isize;
                    let nx = ((col + 1) as f32).min(xr);
                    let sub = nx - cx;
                    if sub <= 0.0 {
                        break;
                    }
                    let d = sub * inv_span;
                    if col < 0 {
                        buf[0] += d;
                    } else if (col as usize) < width {
                        let mx = (0.5 * (cx + nx) - col as f32).clamp(0.0, 1.0);
                        buf[col as usize] += d * (1.0 - mx);
                        buf[col as usize + 1] += d * mx;
                    }
                    cx = nx;
                }
            }
        }
    }
    let mut bitmap = vec![0u8; width * height];
    for row in 0..height {
        let mut w = 0.0f32;
        let d_row = &scratch.deltas[row * stride..row * stride + width];
        let b_row = &mut bitmap[row * width..(row + 1) * width];
        for x in 0..width {
            w += d_row[x];
            b_row[x] = (w.abs().clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    RasterizedGlyph {
        width,
        height,
        bearing_x: x0_px,
        bearing_y: y1_px,
        bitmap,
    }
}

const EDT_INF: f32 = 1e20;

fn edt_1d(f: &[f32], out: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let mut k = 0usize;
    let mut has_any = false;
    for (q, &fq) in f.iter().enumerate() {
        if fq >= EDT_INF {
            continue;
        }
        if !has_any {
            v[0] = q;
            z[0] = f32::NEG_INFINITY;
            z[1] = f32::INFINITY;
            has_any = true;
            continue;
        }
        let qf = q as f32;
        let fq_q2 = fq + qf * qf;
        loop {
            let vk = v[k];
            let vkf = vk as f32;
            let s = (fq_q2 - (f[vk] + vkf * vkf)) / (2.0 * (qf - vkf));
            if s <= z[k] {
                if k == 0 {
                    break;
                }
                k -= 1;
            } else {
                k += 1;
                v[k] = q;
                z[k] = s;
                z[k + 1] = f32::INFINITY;
                break;
            }
        }
    }
    if !has_any {
        out.fill(EDT_INF);
        return;
    }
    let mut k = 0usize;
    for (q, dst) in out.iter_mut().enumerate() {
        let qf = q as f32;
        while z[k + 1] < qf {
            k += 1;
        }
        let vk = v[k];
        let d = qf - vk as f32;
        *dst = d * d + f[vk];
    }
}

fn edt_2d(grid: &mut [f32], w: usize, h: usize, f_buf: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let dim = w.max(h);
    let (f_in, f_out) = f_buf.split_at_mut(dim);
    for x in 0..w {
        for y in 0..h {
            f_in[y] = grid[y * w + x];
        }
        edt_1d(&f_in[..h], &mut f_out[..h], &mut v[..h], &mut z[..=h]);
        for y in 0..h {
            grid[y * w + x] = f_out[y];
        }
    }
    for y in 0..h {
        let row = &mut grid[y * w..(y + 1) * w];
        edt_1d(row, &mut f_out[..w], &mut v[..w], &mut z[..=w]);
        row.copy_from_slice(&f_out[..w]);
    }
}

/// Signed Distance Field (R8) glyph rasterizer via 2-pass O(W*H) separable squared-Euclidean Distance Transform.
pub fn rasterize_outline_sdf(
    outline: &GlyphOutline,
    px_size: f32,
    spread_px: f32,
    scratch: &mut RasterScratch,
) -> RasterizedGlyph {
    let empty = RasterizedGlyph {
        width: 0,
        height: 0,
        bearing_x: 0,
        bearing_y: 0,
        bitmap: Vec::new(),
    };
    if !spread_px.is_finite() || spread_px <= 0.0 || spread_px > 256.0 {
        return empty;
    }
    let cov = rasterize_outline_subpixel(outline, px_size, 0.0, scratch);
    if cov.width == 0 || cov.height == 0 || !cov.bitmap.iter().any(|&a| a > 0) {
        return empty;
    }
    let pad = (spread_px.ceil() as usize).max(1);
    let (w, h) = (cov.width + 2 * pad, cov.height + 2 * pad);
    if w > 4096 || h > 4096 {
        return empty;
    }

    let total = w * h;
    scratch.sdf_ext.clear();
    scratch.sdf_ext.resize(total, EDT_INF);
    scratch.sdf_int.clear();
    scratch.sdf_int.resize(total, 0.0);
    for y in 0..cov.height {
        let src_row = &cov.bitmap[y * cov.width..(y + 1) * cov.width];
        let dst_off = (y + pad) * w + pad;
        for (x, &a) in src_row.iter().enumerate() {
            let idx = dst_off + x;
            if a == 255 {
                scratch.sdf_ext[idx] = 0.0;
                scratch.sdf_int[idx] = EDT_INF;
            } else if a > 0 {
                let alpha = f32::from(a) / 255.0;
                let de = 0.5 - alpha;
                scratch.sdf_ext[idx] = if de > 0.0 { de * de } else { 0.0 };
                let di = alpha - 0.5;
                scratch.sdf_int[idx] = if di > 0.0 { di * di } else { 0.0 };
            }
        }
    }

    let dim = w.max(h);
    if scratch.sdf_f.len() < 2 * dim {
        scratch.sdf_f.resize(2 * dim, 0.0);
    }
    if scratch.sdf_v.len() < dim {
        scratch.sdf_v.resize(dim, 0);
    }
    if scratch.sdf_z.len() < dim + 1 {
        scratch.sdf_z.resize(dim + 1, 0.0);
    }

    edt_2d(
        &mut scratch.sdf_ext,
        w,
        h,
        &mut scratch.sdf_f,
        &mut scratch.sdf_v,
        &mut scratch.sdf_z,
    );
    edt_2d(
        &mut scratch.sdf_int,
        w,
        h,
        &mut scratch.sdf_f,
        &mut scratch.sdf_v,
        &mut scratch.sdf_z,
    );

    let inv_spread = 1.0 / spread_px;
    let mut bitmap = vec![0u8; total];
    for (dst, (&ext_sq, &int_sq)) in bitmap
        .iter_mut()
        .zip(scratch.sdf_ext.iter().zip(scratch.sdf_int.iter()))
    {
        let signed_dist = int_sq.sqrt() - ext_sq.sqrt();
        *dst = (128.0 + (signed_dist * inv_spread).clamp(-1.0, 1.0) * 127.0).round() as u8;
    }
    RasterizedGlyph {
        width: w,
        height: h,
        bearing_x: cov.bearing_x.saturating_sub(pad as i32),
        bearing_y: cov.bearing_y.saturating_add(pad as i32),
        bitmap,
    }
}
