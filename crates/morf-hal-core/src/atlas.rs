#![forbid(unsafe_code)]
//! Dirty-rect data texture uploads: type-safe descriptors plus adapters for the
//! `morf_gpu::glyph::GlyphCurves` outline rows and `morf_gpu::ColorRampAtlas` rows.
//! Untouched texels are never copied. No texture holds pixels rasterized on the CPU.

use crate::ffi::FfiError;
use morf_gpu::glyph::{GLYPH_CURVE_ROWS, GLYPH_CURVE_WIDTH, GlyphCurves};
use morf_gpu::{ColorRampAtlas, RAMP_WIDTH};

/// Stable handle of one data texture (glyph curves, ramp, image) on every backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AtlasTextureId(pub u16);

impl AtlasTextureId {
    /// Default id of the OKLab colour ramp atlas.
    pub const COLOR_RAMP: Self = Self(0x100);
    /// Default id of the glyph outline curve texture.
    pub const GLYPH_CURVES: Self = Self(0);
    /// Default id of the RGBA8 image texture (`moose_morf::images`).
    pub const IMAGES: Self = Self(0x200);
    /// Default id of the R32F custom shader data texture (`sample_data`).
    pub const SHADER_DATA: Self = Self(0x300);
    /// Default id of a standalone zero-readback GPU compute storage atlas texture.
    pub const COMPUTE_TARGET: Self = Self(0x400);
    /// First atlas id reserved for offscreen `scene3d` render targets (`0x0500..=0xFFFF`).
    pub const SCENE3D_BASE: Self = Self(0x500);

    /// Returns `true` when `self` is one of the core 2D engine atlas slots owned by the UI
    /// renderer (`GLYPH_CURVES`, `COLOR_RAMP`, `IMAGES`, `SHADER_DATA`).
    #[must_use]
    pub const fn is_reserved_core(self) -> bool {
        matches!(
            self,
            Self::GLYPH_CURVES | Self::COLOR_RAMP | Self::IMAGES | Self::SHADER_DATA
        )
    }

    /// Returns `true` when `self` lies in the external `scene3d` output range (`>= 0x0500`),
    /// guaranteed disjoint from core 2D UI atlases and `COMPUTE_TARGET`.
    #[must_use]
    pub const fn is_valid_scene3d_target(self) -> bool {
        self.0 >= Self::SCENE3D_BASE.0
    }
}

/// Texel formats a native atlas texture can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtlasFormat {
    R8Unorm,
    Rgba8Unorm,
    R32Float,
    Rgba16Float,
    Rgba32Float,
}

impl AtlasFormat {
    #[must_use]
    pub const fn bytes_per_texel(self) -> u32 {
        match self {
            Self::R8Unorm => 1,
            Self::Rgba8Unorm | Self::R32Float => 4,
            Self::Rgba16Float => 8,
            Self::Rgba32Float => 16,
        }
    }
    /// Whether this format is a mandatory Vulkan/Metal/D3D12 `STORAGE_IMAGE` / UAV compute write target.
    #[must_use]
    pub const fn supports_storage_image(self) -> bool {
        matches!(
            self,
            Self::Rgba8Unorm | Self::R32Float | Self::Rgba16Float | Self::Rgba32Float
        )
    }
}

/// Size, format, and compute storage designation of a registered atlas texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasTextureDesc {
    pub id: AtlasTextureId,
    pub format: AtlasFormat,
    pub width: u32,
    pub height: u32,
    pub storage: bool,
}

impl AtlasTextureDesc {
    /// RGBA32F glyph outline texture holding a `GlyphCurves`.
    #[must_use]
    pub const fn glyph_curves(id: AtlasTextureId) -> Self {
        Self {
            id,
            format: AtlasFormat::Rgba32Float,
            width: GLYPH_CURVE_WIDTH,
            height: GLYPH_CURVE_ROWS,
            storage: false,
        }
    }
    /// RGBA8 image texture, `side` texels square (set `.with_storage()` only when GPU compute writes into it).
    #[must_use]
    pub const fn images(id: AtlasTextureId, side: u32) -> Self {
        Self {
            id,
            format: AtlasFormat::Rgba8Unorm,
            width: side,
            height: side,
            storage: false,
        }
    }
    /// R32F float data texture (`sample_data`), `side` texels square.
    #[must_use]
    pub const fn shader_data(id: AtlasTextureId, side: u32) -> Self {
        Self {
            id,
            format: AtlasFormat::R32Float,
            width: side,
            height: side,
            storage: false,
        }
    }
    /// RGBA16F ramp texture with `ColorRampAtlas::MAX_ROWS` rows of `RAMP_WIDTH` texels.
    #[must_use]
    pub const fn color_ramp(id: AtlasTextureId) -> Self {
        Self {
            id,
            format: AtlasFormat::Rgba16Float,
            width: RAMP_WIDTH as u32,
            height: ColorRampAtlas::MAX_ROWS,
            storage: false,
        }
    }
    /// RGBA8 storage-capable atlas texture for zero-readback GPU compute writes.
    #[must_use]
    pub const fn storage_rgba8(id: AtlasTextureId, width: u32, height: u32) -> Self {
        Self {
            id,
            format: AtlasFormat::Rgba8Unorm,
            width,
            height,
            storage: true,
        }
    }
    /// RGBA16F storage-capable atlas texture for zero-readback HDR/fractional GPU compute writes.
    #[must_use]
    pub const fn storage_rgba16f(id: AtlasTextureId, width: u32, height: u32) -> Self {
        Self {
            id,
            format: AtlasFormat::Rgba16Float,
            width,
            height,
            storage: true,
        }
    }
    /// Marks this atlas as a GPU compute `STORAGE_IMAGE` write target (disables DCC/AFBC on that atlas only).
    #[must_use]
    pub const fn with_storage(mut self, storage: bool) -> Self {
        self.storage = storage;
        self
    }
}

/// Destination rectangle of an atlas upload, in texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasUploadRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One dirty-rect upload. `bytes` starts at texel `(rect.x, rect.y)` and rows
/// are `bytes_per_row` apart, so a page can be borrowed in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasUploadDesc<'a> {
    pub texture: AtlasTextureId,
    pub format: AtlasFormat,
    pub rect: AtlasUploadRect,
    pub bytes_per_row: u32,
    pub bytes: &'a [u8],
}

impl<'a> AtlasUploadDesc<'a> {
    /// Checks the upload against `tex` and returns the tightly packed row length in bytes.
    /// Rejects zero, out-of-bounds or overflowing rects, short strides and short data. Never panics.
    pub fn validate(&self, tex: &AtlasTextureDesc) -> Result<usize, FfiError> {
        if tex.id != self.texture {
            return Err(FfiError::UnknownAtlas(self.texture));
        }
        if tex.format != self.format {
            return Err(FfiError::AtlasFormatMismatch(self.texture));
        }
        let r = self.rect;
        let oob = FfiError::AtlasRectOutOfBounds {
            rect: r,
            width: tex.width,
            height: tex.height,
        };
        if r.width == 0
            || r.height == 0
            || r.x.checked_add(r.width).is_none_or(|e| e > tex.width)
            || r.y.checked_add(r.height).is_none_or(|e| e > tex.height)
        {
            return Err(oob);
        }
        let row_bytes = (r.width as usize)
            .checked_mul(self.format.bytes_per_texel() as usize)
            .ok_or(oob)?;
        let stride = self.bytes_per_row as usize;
        if stride < row_bytes {
            return Err(FfiError::AtlasStrideTooSmall {
                bytes_per_row: self.bytes_per_row,
                row_bytes,
            });
        }
        let required = (r.height as usize - 1)
            .checked_mul(stride)
            .and_then(|v| v.checked_add(row_bytes))
            .ok_or(oob)?;
        if self.bytes.len() < required {
            return Err(FfiError::AtlasDataTooShort {
                len: self.bytes.len(),
                required,
            });
        }
        Ok(row_bytes)
    }

    /// Validates, then yields each destination row as a tightly packed slice.
    pub fn rows(
        &self,
        tex: &AtlasTextureDesc,
    ) -> Result<impl Iterator<Item = &'a [u8]> + use<'a>, FfiError> {
        let (row_bytes, stride, bytes) =
            (self.validate(tex)?, self.bytes_per_row as usize, self.bytes);
        Ok((0..self.rect.height as usize)
            .map(move |r| bytes.get(r * stride..r * stride + row_bytes).unwrap_or(&[])))
    }

    /// Bytes this upload moves once rows are packed (0 when the rect is degenerate).
    #[must_use]
    pub fn packed_len(&self) -> usize {
        (self.rect.width as usize)
            .saturating_mul(self.rect.height as usize)
            .saturating_mul(self.format.bytes_per_texel() as usize)
    }
}

/// Packs pending dirty glyph outline rows into `scratch` (zero past the last texel) without clearing
/// `curves`' dirty range. Call [`GlyphCurves::clear_dirty`] only after GPU submission succeeds so
/// recoverable submit failures never lose pending curve uploads.
pub fn pending_glyph_curve_uploads<'s>(
    curves: &GlyphCurves,
    texture: AtlasTextureId,
    scratch: &'s mut Vec<u8>,
) -> Option<AtlasUploadDesc<'s>> {
    let (first, end) = curves.dirty_rows()?;
    let w = GLYPH_CURVE_WIDTH as usize;
    let (from, to) = (first as usize * w, end as usize * w);
    scratch.clear();
    for i in from..to {
        scratch.extend(
            curves
                .texels()
                .get(i)
                .copied()
                .unwrap_or([0.0; 4])
                .iter()
                .flat_map(|v| v.to_le_bytes()),
        );
    }
    let scratch: &'s [u8] = scratch;
    Some(AtlasUploadDesc {
        texture,
        format: AtlasFormat::Rgba32Float,
        rect: AtlasUploadRect {
            x: 0,
            y: first,
            width: GLYPH_CURVE_WIDTH,
            height: end - first,
        },
        bytes_per_row: GLYPH_CURVE_WIDTH * 16,
        bytes: scratch,
    })
}

/// Packs the glyph outline rows written since the last call into `scratch` (zero past the last texel) as one
/// upload of whole rows, consuming the dirty range immediately.
pub fn glyph_curve_uploads<'s>(
    curves: &mut GlyphCurves,
    texture: AtlasTextureId,
    scratch: &'s mut Vec<u8>,
) -> Option<AtlasUploadDesc<'s>> {
    let upload = pending_glyph_curve_uploads(curves, texture, scratch)?;
    curves.clear_dirty();
    Some(upload)
}

/// Converts pending dirty ramp rows to RGBA16F in `scratch` and batches runs of consecutive rows
/// without clearing `atlas`' dirty list. Call [`ColorRampAtlas::clear_dirty`] only after GPU submission
/// succeeds so recoverable submit failures never lose pending ramp uploads.
pub fn pending_ramp_atlas_uploads<'s>(
    atlas: &ColorRampAtlas,
    texture: AtlasTextureId,
    scratch: &'s mut Vec<u8>,
) -> Vec<AtlasUploadDesc<'s>> {
    if atlas.dirty_rows().is_empty() {
        return Vec::new();
    }
    let mut rows = atlas.dirty_rows().to_vec();
    rows.sort_unstable();
    rows.dedup();
    scratch.clear();
    let row_bytes = RAMP_WIDTH * 8;
    let mut runs: Vec<(u32, u32, usize)> = Vec::new();
    for row in rows {
        let Some(px) = atlas.row_pixels(row) else {
            continue;
        };
        match runs.last_mut() {
            Some((first, count, _)) if *first + *count == row => *count += 1,
            _ => runs.push((row, 1, scratch.len())),
        }
        scratch.extend(
            px.iter()
                .flatten()
                .flat_map(|&c| f32_to_f16(c).to_le_bytes()),
        );
    }
    let scratch: &'s [u8] = scratch;
    runs.into_iter()
        .filter_map(|(first, count, off)| {
            Some(AtlasUploadDesc {
                texture,
                format: AtlasFormat::Rgba16Float,
                rect: AtlasUploadRect {
                    x: 0,
                    y: first,
                    width: RAMP_WIDTH as u32,
                    height: count,
                },
                bytes_per_row: row_bytes as u32,
                bytes: scratch.get(off..off + count as usize * row_bytes)?,
            })
        })
        .collect()
}

/// Converts only the dirty ramp rows to RGBA16F in `scratch` and batches runs of
/// consecutive rows into one upload each, consuming the dirty list immediately.
pub fn ramp_atlas_uploads<'s>(
    atlas: &mut ColorRampAtlas,
    texture: AtlasTextureId,
    scratch: &'s mut Vec<u8>,
) -> Vec<AtlasUploadDesc<'s>> {
    let uploads = pending_ramp_atlas_uploads(atlas, texture, scratch);
    atlas.clear_dirty();
    uploads
}

/// IEEE 754 binary32 to binary16 with round-to-nearest-even, subnormals, Inf and NaN.
#[must_use]
pub fn f32_to_f16(v: f32) -> u16 {
    let x = v.to_bits();
    let (sign, exp, man) = (
        ((x >> 16) & 0x8000) as u16,
        ((x >> 23) & 0xff) as i32,
        x & 0x007f_ffff,
    );
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x0200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    let round = |half: u32, rem: u32, mid: u32| {
        half + u32::from(rem > mid || (rem == mid && half & 1 == 1))
    };
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let (m, shift) = (man | 0x0080_0000, (14 - e) as u32);
        return sign | round(m >> shift, m & ((1 << shift) - 1), 1 << (shift - 1)) as u16;
    }
    sign | round(((e as u32) << 10) | (man >> 13), man & 0x1fff, 0x1000) as u16
}

/// Publish a zero-initialized texture and return the old handle for backend retirement.
pub fn replace_slot<T>(slots: &mut Vec<T>, new: T, id: impl Fn(&T) -> AtlasTextureId) -> Option<T> {
    let key = id(&new);
    if let Some(slot) = slots.iter_mut().find(|s| id(s) == key) {
        return Some(core::mem::replace(slot, new));
    }
    slots.push(new);
    None
}
