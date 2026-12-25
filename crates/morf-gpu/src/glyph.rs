#![forbid(unsafe_code)]
//! Glyph outlines for `PrimitiveKind::Glyph`: each glyph's quadratic curves, in font units, stored once in an
//! RGBA32F data texture ([`GLYPH_CURVE_WIDTH`] texels a row). The GPU draws a glyph at any size and position from
//! them; no bitmap is made on the CPU.
//!
//! Layout from a glyph's base texel `g` (all values are floats; offsets are texels from `g`):
//! - `g`: font-unit bounds `[x_min, y_min, x_max, y_max]` of every curve point (control points included).
//! - `g + 1`: `[bands, y_min, band height, margin]`. Band `b` lists the curves that overlap
//!   `y_min + b * height - margin ..= y_min + (b + 1) * height + margin`; band `bands` lists every curve.
//! - `g + 2 ..`: the band table, two `(offset, count)` pairs a texel, for bands `0 ..= bands`.
//! - Then each band's curves, two texels each: `[p0.x, p0.y, p1.x, p1.y]`, `[p2.x, p2.y, line, 0]`
//!   (`line = 1`: a straight edge `p0 -> p2`).
//!
//! The shader picks the band of a pixel's centre, which holds every curve of the pixel's row while half a pixel
//! is no more than `margin` font units (text from [`MIN_BANDED_PX`] px up); smaller text reads the all band.

use std::collections::HashMap;

/// Texels per row of the glyph curve texture (the shader's `GLYPH_CURVE_WIDTH`).
pub const GLYPH_CURVE_WIDTH: u32 = 1024;
/// Rows of the glyph curve texture (8 MiB of RGBA32F).
pub const GLYPH_CURVE_ROWS: u32 = 512;
/// Smallest text size (px per em) that reads a band rather than every curve.
pub const MIN_BANDED_PX: f32 = 8.0;
/// Most bands one glyph is split into.
const MAX_BANDS: usize = 16;

/// One outline curve in font units (y up): a quadratic `p0 -> p1 -> p2`, or the straight edge `p0 -> p2`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Curve {
    pub p0: [f32; 2],
    pub p1: [f32; 2],
    pub p2: [f32; 2],
    pub line: bool,
}

impl Curve {
    fn y_range(&self) -> (f32, f32) {
        let ys = [self.p0[1], self.p1[1], self.p2[1]];
        (
            ys.iter().copied().fold(f32::INFINITY, f32::min),
            ys.iter().copied().fold(f32::NEG_INFINITY, f32::max),
        )
    }
}

/// Key of one glyph outline: font content hash, variation-axes hash, glyph id, and quantized hinting ppem (`0` = unhinted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphCurveKey {
    pub font_hash: u64,
    pub axes_hash: u64,
    pub glyph_id: u16,
    pub hint_ppem: u16,
}

impl From<(u64, u64, u16)> for GlyphCurveKey {
    #[inline]
    fn from((font_hash, axes_hash, glyph_id): (u64, u64, u16)) -> Self {
        Self {
            font_hash,
            axes_hash,
            glyph_id,
            hint_ppem: 0,
        }
    }
}

impl From<(u64, u64, u16, u16)> for GlyphCurveKey {
    #[inline]
    fn from((font_hash, axes_hash, glyph_id, hint_ppem): (u64, u64, u16, u16)) -> Self {
        Self {
            font_hash,
            axes_hash,
            glyph_id,
            hint_ppem,
        }
    }
}

/// Where a glyph's outline lives in the texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphSlot {
    /// Base texel of the glyph's records.
    At(u32),
    /// The glyph has no outline (a space): nothing to draw.
    Blank,
}

/// The texture does not have room for a glyph; [`GlyphCurves::reset`] it and encode the frame again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurvesFull;

/// The glyph outline texture's contents, appended to as new glyphs are drawn.
#[derive(Debug, Default)]
pub struct GlyphCurves {
    texels: Vec<[f32; 4]>,
    slots: HashMap<GlyphCurveKey, GlyphSlot>,
    /// First texel written since the last upload.
    dirty_from: Option<usize>,
    /// Times the texture filled and was cleared.
    pub resets: u64,
    /// Monotonic curve-texture generation ID (starts at 1, increments on every [`Self::reset`]).
    generation: u64,
    bands: Vec<Vec<u32>>,
}

impl GlyphCurves {
    /// Texels the texture holds.
    pub const CAPACITY: usize = (GLYPH_CURVE_WIDTH * GLYPH_CURVE_ROWS) as usize;

    /// Monotonic generation ID incremented whenever [`Self::reset`] clears the curve texture.
    #[inline]
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation.wrapping_add(1)
    }

    #[must_use]
    pub fn get(&self, key: impl Into<GlyphCurveKey>) -> Option<GlyphSlot> {
        self.slots.get(&key.into()).copied()
    }
    #[must_use]
    pub fn texels(&self) -> &[[f32; 4]] {
        &self.texels
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.texels.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.texels.is_empty()
    }

    /// Remembers that `key` has no outline.
    pub fn insert_blank(&mut self, key: impl Into<GlyphCurveKey>) {
        self.slots.insert(key.into(), GlyphSlot::Blank);
    }

    /// Stores `curves` (font units, `units_per_em` to the em) as `key`'s outline and returns its slot.
    /// An outline with no curves is [`GlyphSlot::Blank`].
    pub fn insert(
        &mut self,
        key: impl Into<GlyphCurveKey>,
        curves: &[Curve],
        units_per_em: u16,
    ) -> Result<GlyphSlot, CurvesFull> {
        let key = key.into();
        let finite = |c: &Curve| {
            [c.p0, c.p1, c.p2]
                .iter()
                .all(|p| p[0].is_finite() && p[1].is_finite())
        };
        if curves.is_empty() || !curves.iter().all(finite) {
            self.insert_blank(key);
            return Ok(GlyphSlot::Blank);
        }
        let mut b = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for p in curves.iter().flat_map(|c| [c.p0, c.p1, c.p2]) {
            b = [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[0]),
                b[3].max(p[1]),
            ];
        }
        let n_bands = curves.len().div_ceil(8).clamp(1, MAX_BANDS);
        let height = ((b[3] - b[1]) / n_bands as f32).max(1.0);
        // Half a pixel at MIN_BANDED_PX, in font units.
        let margin = f32::from(units_per_em.max(1)) * 0.5 / MIN_BANDED_PX;
        if self.bands.len() < n_bands {
            self.bands.resize_with(n_bands, Vec::new);
        }
        for band in &mut self.bands[..n_bands] {
            band.clear();
        }
        for (i, c) in curves.iter().enumerate() {
            let (lo, hi) = c.y_range();
            let first =
                (((lo - margin - b[1]) / height).floor().max(0.0) as usize).min(n_bands - 1);
            let last = (((hi + margin - b[1]) / height).floor().max(0.0) as usize).min(n_bands - 1);
            for band in &mut self.bands[first..=last] {
                band.push(i as u32);
            }
        }
        let table = (n_bands + 1).div_ceil(2);
        let banded: usize = self.bands[..n_bands].iter().map(Vec::len).sum();
        let need = 2 + table + 2 * (banded + curves.len());
        if self.texels.len() + need > Self::CAPACITY {
            return Err(CurvesFull);
        }

        let g = self.texels.len();
        self.dirty_from = Some(self.dirty_from.map_or(g, |d| d.min(g)));
        self.texels.push(b);
        self.texels.push([n_bands as f32, b[1], height, margin]);
        let mut entries = Vec::with_capacity(n_bands + 1);
        let mut offset = 2 + table;
        for band in &self.bands[..n_bands] {
            entries.push((offset, band.len()));
            offset += 2 * band.len();
        }
        entries.push((offset, curves.len()));
        for pair in entries.chunks(2) {
            let (o1, c1) = pair.get(1).copied().unwrap_or((0, 0));
            self.texels
                .push([pair[0].0 as f32, pair[0].1 as f32, o1 as f32, c1 as f32]);
        }
        let record = |c: &Curve| {
            [
                [c.p0[0], c.p0[1], c.p1[0], c.p1[1]],
                [c.p2[0], c.p2[1], f32::from(u8::from(c.line)), 0.0],
            ]
        };
        for band in &self.bands[..n_bands] {
            for &i in band {
                self.texels.extend(record(&curves[i as usize]));
            }
        }
        for c in curves {
            self.texels.extend(record(c));
        }
        debug_assert_eq!(self.texels.len(), g + need);
        let slot = GlyphSlot::At(g as u32);
        self.slots.insert(key, slot);
        Ok(slot)
    }

    /// Forgets every glyph; the next upload sends the texture from its first row.
    pub fn reset(&mut self) {
        self.texels.clear();
        self.slots.clear();
        self.dirty_from = Some(0);
        self.resets += 1;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Pending dirty rows `first..end` written since the last [`Self::clear_dirty`] (non-consuming).
    #[must_use]
    pub fn dirty_rows(&self) -> Option<(u32, u32)> {
        let from = self.dirty_from?;
        let w = GLYPH_CURVE_WIDTH as usize;
        Some((
            (from / w) as u32,
            self.texels.len().div_ceil(w).max(from / w + 1) as u32,
        ))
    }

    /// Marks all currently pending dirty rows as committed/uploaded to the GPU.
    #[inline]
    pub fn clear_dirty(&mut self) {
        self.dirty_from = None;
    }

    /// Rows `first..end` written since the last call (texels past [`Self::len`] in them are zero).
    pub fn take_dirty_rows(&mut self) -> Option<(u32, u32)> {
        let rows = self.dirty_rows()?;
        self.clear_dirty();
        Some(rows)
    }
}

/// Side length (texels) of the GPU-baked `R16_SFLOAT` glyph coverage atlas (2 MiB VRAM).
pub const GLYPH_ATLAS_SIDE: u32 = 1024;
/// Empty gutter (texels) separating adjacent tiles in the GPU glyph atlas (prevents neighbor bleed).
pub const GLYPH_ATLAS_GUTTER: u32 = 1;
/// Flag bit in `GpuPrimitive::kind_flags_radius` (`flags & 1`): glyph reads the GPU-baked atlas.
pub const GLYPH_FLAG_ATLAS: u32 = 1 << 8;
/// Largest cached glyph cell side (px); bigger glyphs stay on inline curve evaluation.
const MAX_CACHED_GLYPH_PX: u32 = 128;

type GlyphAtlasKey = (u32, u32, u16, u16);

fn alloc_shelf_cursor(cursor: &mut (u32, u32, u32), w: u32, h: u32) -> Option<[u16; 2]> {
    let (mut x, mut y, mut sh) = *cursor;
    if x + w > GLYPH_ATLAS_SIDE {
        (x, y, sh) = (
            0,
            y.saturating_add(sh).saturating_add(GLYPH_ATLAS_GUTTER),
            0,
        );
    }
    if y + h > GLYPH_ATLAS_SIDE {
        return None;
    }
    *cursor = (
        x.saturating_add(w).saturating_add(GLYPH_ATLAS_GUTTER),
        y,
        sh.max(h),
    );
    Some([x as u16, y as u16])
}

/// Shelf-packed cache mapping `(glyph_base, scale_bits, qfx, qfy)` to texels baked on the GPU
/// from [`GlyphCurves`]. Zero CPU rasterization; steady frames allocate nothing.
///
/// Uses a two-phase staged model ([`Self::prepare_staged`] + [`Self::commit_staged`] / [`Self::discard_staged`])
/// so failed uploads, ring allocations, or GPU submits never commit unbaked glyph mappings.
#[derive(Debug, Default)]
pub struct GlyphAtlasCache {
    slots: HashMap<GlyphAtlasKey, [u16; 2]>,
    cursor: (u32, u32, u32),
    curve_generation: u64,
    curve_rows: HashMap<u32, Vec<u8>>,
    full: bool,
    need_clear: bool,
    bake_prims: Vec<crate::GpuPrimitive>,
    bake_styles: Vec<crate::GpuStyle>,
    staged_slots: Vec<(GlyphAtlasKey, [u16; 2])>,
    staged_cursor: (u32, u32, u32),
    staged_reset: bool,
    staged_prepared: bool,
    staged_full: bool,
    staged_clear_consumed: bool,
    staged_bakes: u64,
    staged_hits: u64,
    staged_clears: u64,
    staged_curve_generation: Option<u64>,
    staged_curve_rows: Vec<(u32, Vec<u8>)>,
    has_staged: bool,
    bakes: u64,
    hits: u64,
    clears: u64,
}

impl GlyphAtlasCache {
    /// Cumulative `(gpu_bakes, atlas_hits, atlas_clears)` counters for tests and diagnostics.
    #[must_use]
    pub const fn stats(&self) -> (u64, u64, u64) {
        (self.bakes, self.hits, self.clears)
    }

    /// Current committed monotonic curve-texture generation ID.
    #[must_use]
    pub const fn curve_generation(&self) -> u64 {
        self.curve_generation
    }

    /// Drops every cached slot immediately so subsequent frames re-bake from the current curve texture.
    fn reset_slots(&mut self) {
        self.slots.clear();
        self.cursor = (0, 0, 0);
        self.full = false;
        self.need_clear = true;
        self.clears += 1;
    }

    pub fn invalidate(&mut self) {
        self.discard_staged();
        self.curve_rows.clear();
        self.curve_generation = self.curve_generation.wrapping_add(1);
        self.reset_slots();
    }

    /// Synchronizes the cache against an explicit monotonic curve-texture generation ID
    /// (from [`GlyphCurves::generation`]). Advancing the generation stages a full atlas reset
    /// that is committed only when [`Self::commit_staged`] succeeds.
    pub fn note_curve_generation(&mut self, generation: u64) {
        if generation != self.curve_generation {
            self.staged_reset = true;
            self.staged_curve_generation = Some(generation);
            self.has_staged = true;
        }
    }

    /// Inspects a raw `GLYPH_CURVES` upload covering rows `y .. y + height` across ALL bytes of
    /// every uploaded row (not only the first 64 bytes of row 0). Append-only curve uploads only
    /// turn zero bytes non-zero; overwriting any previously non-zero byte at any offset advances
    /// the staged curve generation and invalidates cached atlas tiles.
    ///
    /// Changes are staged and only committed on [`Self::commit_staged`] so a failed GPU upload
    /// cannot corrupt curve-tracking state.
    pub fn stage_curve_upload(&mut self, y: u32, height: u32, bytes_per_row: u32, bytes: &[u8]) {
        let stride = bytes_per_row as usize;
        if height == 0 || stride == 0 {
            return;
        }
        let mut overwritten = false;
        for row_off in 0..height {
            let start = (row_off as usize).saturating_mul(stride);
            let end = start.saturating_add(stride).min(bytes.len());
            if start >= end {
                break;
            }
            let row_idx = y.saturating_add(row_off);
            let slice = &bytes[start..end];
            if !self.staged_reset {
                let prev = self
                    .staged_curve_rows
                    .iter()
                    .rev()
                    .find(|(r, _)| *r == row_idx)
                    .map(|(_, b)| b.as_slice())
                    .or_else(|| self.curve_rows.get(&row_idx).map(Vec::as_slice));
                if let Some(prev) = prev
                    && prev.iter().zip(slice).any(|(&a, &b)| a != 0 && a != b)
                {
                    overwritten = true;
                }
            }
            if let Some((_, dst)) = self
                .staged_curve_rows
                .iter_mut()
                .find(|(r, _)| *r == row_idx)
            {
                dst.clear();
                dst.extend_from_slice(slice);
            } else {
                self.staged_curve_rows.push((row_idx, slice.to_vec()));
            }
        }
        if overwritten {
            self.staged_reset = true;
            let next_gen = self
                .staged_curve_generation
                .unwrap_or(self.curve_generation)
                .wrapping_add(1);
            self.staged_curve_generation = Some(next_gen);
        }
        self.has_staged = true;
    }

    /// Rewrites cacheable `PrimitiveKind::Glyph` entries in `prims` to read the GPU-baked atlas
    /// (`GLYPH_FLAG_ATLAS`), staging any new tile allocations without committing them yet.
    /// Call [`Self::commit_staged`] once the GPU frame/upload succeeds, or [`Self::discard_staged`]
    /// (or [`Self::invalidate`]) if submission fails.
    pub fn prepare_staged(
        &mut self,
        prims: &mut [crate::GpuPrimitive],
        styles: &[crate::GpuStyle],
    ) -> (&[crate::GpuPrimitive], &[crate::GpuStyle], bool) {
        self.bake_prims.clear();
        self.bake_styles.clear();
        self.staged_slots.clear();
        let reset = self.staged_reset || self.full;
        self.staged_reset = reset;
        self.staged_cursor = if reset { (0, 0, 0) } else { self.cursor };
        self.staged_full = false;
        self.staged_bakes = 0;
        self.staged_hits = 0;
        self.staged_clears = u64::from(reset);
        let clear = self.need_clear || reset;
        self.staged_clear_consumed = clear;
        self.staged_prepared = true;
        self.has_staged = true;

        for p in prims.iter_mut() {
            if p.kind() != Some(crate::PrimitiveKind::Glyph)
                || (p.kind_flags_radius & GLYPH_FLAG_ATLAS) != 0
            {
                continue;
            }
            let sc = styles
                .get(p.style_id as usize)
                .map_or(0.0, |s| s.border_linear[0]);
            // `rect_px` carries a 0.5 px pad around the ink bbox [x0, x1] x [y0, y1] for uncached pixel-centre
            // rasterization; strip it so cached atlas tiles and quads cover only [floor(x0), ceil(x1)).
            let [rx, ry, rw, rh] = p.rect_px;
            let (x0, y0, x1, y1) = (rx + 0.5, ry + 0.5, rx + rw - 0.5, ry + rh - 0.5);
            let (ix, iy) = (x0.floor(), y0.floor());
            let (iw, ih) = ((x1.ceil() - ix) as i32, (y1.ceil() - iy) as i32);
            if iw <= 0
                || ih <= 0
                || iw as u32 > MAX_CACHED_GLYPH_PX
                || ih as u32 > MAX_CACHED_GLYPH_PX
                || !sc.is_finite()
                || sc <= 0.0
            {
                continue;
            }
            let (fx, fy) = (x0 - ix, y0 - iy);
            // Quantize the cache key to 1/1024 px (subpixel_x is 1/4-px quantized, so each glyph still
            // maps to <= 4 keys while float32 pen-position drift stays < 0.0005 px), and bake exact fx/fy.
            let (qfx, qfy) = (
                (fx * 1024.0).round().clamp(0.0, 1024.0) as u16,
                (fy * 1024.0).round().clamp(0.0, 1024.0) as u16,
            );
            let g = p.payload.to_bits();
            let key = (g, sc.to_bits(), qfx, qfy);
            let existing = self
                .staged_slots
                .iter()
                .find(|(k, _)| *k == key)
                .map(|&(_, pos)| pos)
                .or_else(|| (!reset).then(|| self.slots.get(&key).copied()).flatten());
            let pos = if let Some(pos) = existing {
                self.staged_hits += 1;
                pos
            } else if let Some(pos) =
                alloc_shelf_cursor(&mut self.staged_cursor, iw as u32, ih as u32)
            {
                let bsid = self.bake_styles.len() as u32;
                self.bake_styles.push(crate::GpuStyle {
                    fill_linear: [fx, fy, sc, 0.0],
                    border_linear: [0.0; 4],
                    specular_linear: [0.0; 4],
                });
                self.bake_prims.push(crate::GpuPrimitive::glyph(
                    [f32::from(pos[0]), f32::from(pos[1]), iw as f32, ih as f32],
                    g,
                    bsid,
                    0,
                ));
                self.staged_slots.push((key, pos));
                self.staged_bakes += 1;
                pos
            } else {
                self.staged_full = true;
                continue;
            };
            p.rect_px = [ix, iy, iw as f32, ih as f32];
            p.kind_flags_radius |= GLYPH_FLAG_ATLAS;
            p.payload = f32::from_bits(u32::from(pos[0]) | (u32::from(pos[1]) << 16));
        }
        (&self.bake_prims, &self.bake_styles, clear)
    }

    /// Commits staged glyph-atlas mappings, curve generation, and uploaded curve rows after a
    /// successful GPU submission.
    pub fn commit_staged(&mut self) {
        if !self.has_staged {
            return;
        }
        if self.staged_reset {
            self.slots.clear();
            self.curve_rows.clear();
        }
        if let Some(gen_id) = self.staged_curve_generation.take() {
            self.curve_generation = gen_id;
        }
        for (row_idx, bytes) in self.staged_curve_rows.drain(..) {
            self.curve_rows.insert(row_idx, bytes);
        }
        for (key, pos) in self.staged_slots.drain(..) {
            self.slots.insert(key, pos);
        }
        if self.staged_clear_consumed {
            self.need_clear = false;
        }
        if self.staged_prepared {
            if self.staged_reset || self.staged_bakes > 0 || self.staged_full {
                self.cursor = self.staged_cursor;
                self.full = self.staged_full;
            }
        } else if self.staged_reset {
            self.need_clear = true;
            self.cursor = (0, 0, 0);
            self.full = false;
            self.clears += 1;
        }
        self.bakes += self.staged_bakes;
        self.hits += self.staged_hits;
        self.clears += self.staged_clears;
        self.staged_reset = false;
        self.staged_prepared = false;
        self.staged_full = false;
        self.staged_clear_consumed = false;
        self.staged_bakes = 0;
        self.staged_hits = 0;
        self.staged_clears = 0;
        self.has_staged = false;
    }

    /// Discards uncommitted staged mappings and curve-upload state after a pre-submit failure,
    /// preserving all previously committed atlas tiles intact.
    pub fn discard_staged(&mut self) {
        self.staged_slots.clear();
        self.staged_curve_rows.clear();
        self.staged_curve_generation = None;
        self.staged_reset = false;
        self.staged_prepared = false;
        self.staged_full = false;
        self.staged_clear_consumed = false;
        self.staged_bakes = 0;
        self.staged_hits = 0;
        self.staged_clears = 0;
        self.has_staged = false;
    }

    /// Convenience one-step prepare + commit for callers that do not stage submissions separately.
    pub fn prepare(
        &mut self,
        prims: &mut [crate::GpuPrimitive],
        styles: &[crate::GpuStyle],
    ) -> (&[crate::GpuPrimitive], &[crate::GpuStyle], bool) {
        let (_, _, clear) = self.prepare_staged(prims, styles);
        self.commit_staged();
        (&self.bake_prims, &self.bake_styles, clear)
    }
}

/// Serializes 32-byte `GpuPrimitive`s into a mapped SSBO slice, adding `style_bias` to each `style_id`.
pub fn write_prims(prims: &[crate::GpuPrimitive], style_bias: u32, dst: &mut [u8]) {
    for (p, out) in prims.iter().zip(dst.as_chunks_mut::<32>().0) {
        let words = [
            p.rect_px[0].to_bits(),
            p.rect_px[1].to_bits(),
            p.rect_px[2].to_bits(),
            p.rect_px[3].to_bits(),
            p.kind_flags_radius,
            p.style_id + style_bias,
            p.clip_id,
            p.payload.to_bits(),
        ];
        for (w, o) in words.iter().zip(out.as_chunks_mut::<4>().0) {
            *o = w.to_le_bytes();
        }
    }
}

/// Serializes 48-byte `GpuStyle`s into a mapped SSBO slice.
pub fn write_styles(styles: &[crate::GpuStyle], dst: &mut [u8]) {
    for (s, out) in styles.iter().zip(dst.as_chunks_mut::<48>().0) {
        for (v, o) in s
            .fill_linear
            .iter()
            .chain(&s.border_linear)
            .chain(&s.specular_linear)
            .zip(out.as_chunks_mut::<4>().0)
        {
            *o = v.to_le_bytes();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri(y: f32) -> [Curve; 3] {
        let l = |a: [f32; 2], b: [f32; 2]| Curve {
            p0: a,
            p1: [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5],
            p2: b,
            line: true,
        };
        [
            l([0.0, y], [100.0, y]),
            l([100.0, y], [50.0, y + 80.0]),
            l([50.0, y + 80.0], [0.0, y]),
        ]
    }

    /// Every band lists each curve that reaches within `margin` of it, and the all band lists every curve once.
    #[test]
    fn bands_hold_every_curve_near_them() {
        let mut g = GlyphCurves::default();
        let curves: Vec<Curve> = (0..12).flat_map(|k| tri(k as f32 * 60.0)).collect();
        let GlyphSlot::At(base) = g.insert((1, 2, 3), &curves, 1000).expect("room") else {
            panic!("blank")
        };
        let t = g.texels();
        let (bb, hd) = (t[base as usize], t[base as usize + 1]);
        let (n, y0, h, m) = (hd[0] as usize, hd[1], hd[2], hd[3]);
        assert!(n > 1 && n <= MAX_BANDS);
        let entry = |b: usize| {
            let e = t[base as usize + 2 + b / 2];
            if b % 2 == 0 {
                (e[0], e[1])
            } else {
                (e[2], e[3])
            }
        };
        let read = |b: usize| {
            let (o, c) = entry(b);
            (0..c as usize)
                .map(|i| {
                    let k = base as usize + o as usize + 2 * i;
                    (t[k], t[k + 1])
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(read(n).len(), curves.len());
        for (b, band) in (0..n).map(|b| (b, read(b))) {
            let (lo, hi) = (y0 + b as f32 * h - m, y0 + (b as f32 + 1.0) * h + m);
            for c in &curves {
                let (clo, chi) = c.y_range();
                let listed = band.iter().any(|(a, z)| {
                    [a[0], a[1], a[2], a[3], z[0], z[1]]
                        == [c.p0[0], c.p0[1], c.p1[0], c.p1[1], c.p2[0], c.p2[1]]
                });
                if chi >= lo && clo <= hi {
                    assert!(listed, "band {b} misses a curve over {clo}..{chi}");
                }
            }
        }
        assert!(bb[1] <= 0.0 && bb[3] >= 11.0 * 60.0 + 80.0);
    }

    #[test]
    fn full_texture_refuses_then_reset_restarts_at_row_zero() {
        let mut g = GlyphCurves::default();
        let big: Vec<Curve> = (0..GlyphCurves::CAPACITY / 4)
            .flat_map(|k| tri(k as f32))
            .collect();
        assert_eq!(g.insert((0, 0, 0), &big, 1000), Err(CurvesFull));
        assert_eq!(
            g.insert((0, 0, 1), &tri(0.0), 1000)
                .map(|s| matches!(s, GlyphSlot::At(0))),
            Ok(true)
        );
        assert_eq!(g.take_dirty_rows(), Some((0, 1)));
        assert_eq!(g.take_dirty_rows(), None);
        g.reset();
        assert!(g.is_empty() && g.get((0, 0, 1)).is_none());
        assert_eq!(g.take_dirty_rows(), Some((0, 1)));
        assert_eq!(g.insert((0, 0, 2), &[], 1000), Ok(GlyphSlot::Blank));
    }

    #[test]
    fn hint_ppem_separates_curve_slots_for_same_glyph() {
        let mut g = GlyphCurves::default();
        let unhinted = g
            .insert(
                GlyphCurveKey {
                    font_hash: 1,
                    axes_hash: 0,
                    glyph_id: 7,
                    hint_ppem: 0,
                },
                &tri(0.0),
                1000,
            )
            .expect("unhinted");
        let hinted_12 = g
            .insert(
                GlyphCurveKey {
                    font_hash: 1,
                    axes_hash: 0,
                    glyph_id: 7,
                    hint_ppem: 24,
                },
                &tri(10.0),
                1000,
            )
            .expect("12px");
        let hinted_14 = g.insert((1, 0, 7, 28), &tri(20.0), 1000).expect("14px");
        assert_ne!(unhinted, hinted_12);
        assert_ne!(hinted_12, hinted_14);
        assert_eq!(g.get((1, 0, 7)), Some(unhinted));
        assert_eq!(g.get((1, 0, 7, 24)), Some(hinted_12));
        assert_eq!(g.get((1, 0, 7, 28)), Some(hinted_14));
    }

    #[test]
    fn glyph_atlas_cache_enforces_gutter_generation_full_row_and_staged_rollback() {
        let style = crate::GpuStyle {
            fill_linear: [1.0; 4],
            border_linear: [0.012, 0.0, 0.0, 0.0],
            specular_linear: [0.0; 4],
        };
        let styles = [style];
        let mk = |g: u32, w: f32, h: f32| {
            crate::GpuPrimitive::glyph([9.5, 9.5, w + 1.0, h + 1.0], g, 0, 0)
        };

        // 1. 1 px gutter between horizontal neighbors AND between shelf rows.
        let mut cache = GlyphAtlasCache::default();
        let mut prims: Vec<_> = (0..12u32)
            .map(|i| mk(i, 100.0, if i == 3 { 30.0 } else { 20.0 }))
            .collect();
        let (bakes, _, _) = cache.prepare(&mut prims, &styles);
        assert_eq!(bakes.len(), 12);
        // Tile 0 at x=0, tile 1 at x = 100 + GLYPH_ATLAS_GUTTER = 101.
        assert_eq!(bakes[0].rect_px[0], 0.0);
        assert_eq!(bakes[1].rect_px[0], 100.0 + GLYPH_ATLAS_GUTTER as f32);
        // 10 tiles fit on row 0: 10 * 100 + 9 * 1 = 1009 <= 1024; tile 10 wraps to row 1 at y = 30 + GLYPH_ATLAS_GUTTER = 31.
        assert_eq!(bakes[10].rect_px[0], 0.0);
        assert_eq!(bakes[10].rect_px[1], 30.0 + GLYPH_ATLAS_GUTTER as f32);

        // 2. Explicit monotonic generation ID invalidates cached slots.
        let (_, _, c0) = cache.stats();
        cache.note_curve_generation(2);
        let mut p1 = [mk(0, 100.0, 20.0)];
        let (b1, _, clear1) = cache.prepare(&mut p1, &styles);
        assert!(
            clear1 && b1.len() == 1,
            "bumping curve generation must clear and re-bake"
        );
        assert_eq!(cache.stats().2, c0 + 1);
        assert_eq!(cache.curve_generation(), 2);

        // 3. Curve overwrite PAST byte 64 (byte 512 of row 0) invalidates cached slots.
        let mut row0 = vec![0u8; 1024];
        row0[0] = 1;
        row0[512] = 7;
        cache.stage_curve_upload(0, 1, 1024, &row0);
        let mut p2 = [mk(0, 100.0, 20.0)];
        let _ = cache.prepare(&mut p2, &styles);
        let (_, _, c1) = cache.stats();

        // Keep bytes 0..64 IDENTICAL, mutate byte 512 (old 64-byte fingerprint missed this!).
        row0[512] = 9;
        cache.stage_curve_upload(0, 1, 1024, &row0);
        let mut p3 = [mk(0, 100.0, 20.0)];
        let (b3, _, clear3) = cache.prepare(&mut p3, &styles);
        assert!(
            clear3 && b3.len() == 1,
            "curve overwrite past byte 64 must invalidate atlas"
        );
        assert_eq!(cache.stats().2, c1 + 1);

        // 4. Staged rollback (upload/submit failure) NEVER commits unbaked mappings.
        let stats_before = cache.stats();
        let mut failed_frame = [mk(99, 40.0, 20.0)];
        let (b_fail, _, _) = cache.prepare_staged(&mut failed_frame, &styles);
        assert_eq!(b_fail.len(), 1);
        cache.discard_staged();
        assert_eq!(
            cache.stats(),
            stats_before,
            "discarded frame must not mutate committed stats"
        );

        // Next frame must STILL bake glyph 99 (it was never falsely committed).
        let mut retry_frame = [mk(99, 40.0, 20.0)];
        let (b_retry, _, _) = cache.prepare_staged(&mut retry_frame, &styles);
        assert_eq!(
            b_retry.len(),
            1,
            "uncommitted glyph must re-bake after failed upload"
        );
        cache.commit_staged();
        assert_eq!(cache.stats().0, stats_before.0 + 1);
    }

    #[test]
    fn glyph_atlas_cache_preserves_clear_and_cursor_when_reset_committed_without_prepare() {
        let style = crate::GpuStyle {
            fill_linear: [1.0; 4],
            border_linear: [0.012, 0.0, 0.0, 0.0],
            specular_linear: [0.0; 4],
        };
        let styles = [style];
        let mk = |g: u32, w: f32, h: f32| {
            crate::GpuPrimitive::glyph([9.5, 9.5, w + 1.0, h + 1.0], g, 0, 0)
        };

        // Frame 1: populate glyphs so the shelf cursor advances past (0, 0).
        let mut cache = GlyphAtlasCache::default();
        let mut f1 = [mk(1, 80.0, 24.0), mk(2, 80.0, 24.0)];
        let (b1, _, _) = cache.prepare_staged(&mut f1, &styles);
        assert_eq!(b1.len(), 2);
        cache.commit_staged();
        let (_, _, clears_after_f1) = cache.stats();

        // Frame 2: curve generation bumps on a frame WITHOUT glyphs (prepare_staged is skipped), then commits.
        cache.note_curve_generation(2);
        cache.commit_staged();
        assert_eq!(cache.curve_generation(), 2);
        assert_eq!(
            cache.stats().2,
            clears_after_f1 + 1,
            "committing a reset without prepare must record the clear"
        );

        // Frame 3: next frame with glyphs MUST request GPU atlas clear AND pack starting at (0, 0) (no leaked cursor).
        let mut f3 = [mk(1, 80.0, 24.0)];
        let (b3, _, clear3) = cache.prepare_staged(&mut f3, &styles);
        assert!(
            clear3,
            "Frame 3 must clear the GPU glyph atlas after a glyph-less reset frame"
        );
        assert_eq!(b3.len(), 1);
        assert_eq!(b3[0].rect_px[0], 0.0, "shelf cursor must reset to x=0");
        assert_eq!(b3[0].rect_px[1], 0.0, "shelf cursor must reset to y=0");
        cache.commit_staged();
    }

    #[test]
    fn glyph_curves_dirty_rows_survives_peek_until_clear_dirty() {
        let mut g = GlyphCurves::default();
        assert_eq!(g.dirty_rows(), None);
        g.insert((1, 0, 1), &tri(0.0), 1000).expect("insert 1");
        assert_eq!(g.dirty_rows(), Some((0, 1)));
        // Peeking again without clear_dirty (simulating failed submit) MUST preserve the dirty range.
        assert_eq!(g.dirty_rows(), Some((0, 1)));
        // Adding another glyph widens or preserves the dirty range without dropping row 0.
        g.insert((1, 0, 2), &tri(10.0), 1000).expect("insert 2");
        assert_eq!(g.dirty_rows(), Some((0, 1)));
        g.clear_dirty();
        assert_eq!(g.dirty_rows(), None);
    }
}
