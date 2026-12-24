//! Shared text line placement, baseline snapping, fallback font resolution, and
//! ink-bounds calculation used identically by CPU rendering, GPU encoding, and
//! canvas `Draw::Text`.

use crate::{FontError, FontFace, GlyphOutline, hint_px_from_q6, hint_size_q6};

/// Horizontal alignment mode for placed text lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextAlignMode {
    #[default]
    Start,
    Center,
    End,
}

/// Up to 4 OpenType variation axes packed on the stack with `weight` synthesized as `"wght"`
/// when non-regular (`!= 400`) and not already overridden.
#[derive(Debug, Clone, Copy)]
pub struct PackedAxes<'a> {
    buf: [(&'a str, f32); 4],
    len: usize,
}

impl<'a> PackedAxes<'a> {
    /// Packs raw `([u8; 4], f32)` axes and `weight` into at most 4 UTF-8 axis pairs.
    #[must_use]
    pub fn pack(axes: &'a [([u8; 4], f32)], weight: u16) -> Self {
        let mut buf = [("", 0.0f32); 4];
        let mut len = 0usize;
        for (tag, val) in axes {
            if len < 4
                && let Ok(t) = core::str::from_utf8(tag)
            {
                buf[len] = (t, *val);
                len += 1;
            }
        }
        if weight != 400 && len < 4 && !buf[..len].iter().any(|(t, _)| *t == "wght") {
            buf[len] = ("wght", f32::from(weight));
            len += 1;
        }
        Self { buf, len }
    }

    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[(&'a str, f32)] {
        &self.buf[..self.len]
    }

    /// Stable FNV-1a hash of the packed axes (matches CPU glyph cache and GPU curve keys).
    #[inline]
    #[must_use]
    pub fn hash(&self) -> u64 {
        hash_axes(self.as_slice())
    }
}

/// Stable FNV-1a hash of `(tag, value)` variation axis pairs (canonicalizing `-0.0` to `+0.0`).
#[inline]
#[must_use]
pub fn hash_axes(axes: &[(&str, f32)]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &(tag, val) in axes {
        for &b in tag.as_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        let bits = if val == 0.0 { 0u32 } else { val.to_bits() };
        for b in bits.to_le_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// Precomputed vertical and hinting metrics for one text run at device size `ssz`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineMetrics {
    /// Device-px font size (`>= 1.0`).
    pub ssz: f32,
    /// Linear layout scale `ssz / units_per_em` (or `0.0` when faceless).
    pub scale: f32,
    /// `1/64 px` hinting key (`0` for unhinted outlines).
    pub hint_q6: u16,
    /// Exact device-px size matching the hinted outline's `inv_scale` (so `inv_scale * outline_scale == 1.0`).
    pub outline_px: f32,
    /// Outline raster/shader scale `outline_px / units_per_em` (or `0.0` when faceless).
    pub outline_scale: f32,
    /// Typographic ascent in device px (`>= 0`).
    pub ascent_px: f32,
    /// Ink ascent in device px (`ascent.max(head.y_max)`), covering top-edge overshoot.
    pub ink_ascent_px: f32,
    /// Typographic descent in device px (`<= 0`).
    pub descent_px: f32,
    /// Ink descent in device px (`descent.min(head.y_min)`).
    pub ink_descent_px: f32,
    /// Single-line ink height `(ink_ascent_px - descent_px)` for vertical centering.
    pub glyph_h: f32,
    /// Multi-line step height in device px.
    pub line_h: f32,
}

impl LineMetrics {
    /// Computes unified line metrics for `face` (or the 5x7 fallback when `None`) at device size `ssz`.
    #[must_use]
    pub fn for_face(face: Option<&FontFace>, ssz: f32) -> Self {
        let ssz = if ssz.is_finite() { ssz.max(1.0) } else { 1.0 };
        let hint_q6 = hint_size_q6(ssz);
        let outline_px = if hint_q6 != 0 {
            hint_px_from_q6(hint_q6)
        } else {
            ssz
        };
        if let Some(f) = face
            && f.units_per_em > 0
        {
            let inv_upm = 1.0 / f32::from(f.units_per_em);
            let scale = ssz * inv_upm;
            let outline_scale = outline_px * inv_upm;
            let ascent_px = f32::from(f.ascent.max(0)) * scale;
            let ink_ascent_px = f32::from(f.ink_ascent().max(0)) * scale;
            let descent_px = f32::from(f.descent.min(0)) * scale;
            let ink_descent_px = f32::from(f.ink_descent().min(0)) * scale;
            let glyph_h = (ascent_px - descent_px).max(0.0);
            let line_h = ((f32::from(f.ascent) - f32::from(f.descent)
                + f32::from(f.line_gap.max(0)))
                * scale)
                .max(ssz * 1.15);
            Self {
                ssz,
                scale,
                hint_q6,
                outline_px,
                outline_scale,
                ascent_px,
                ink_ascent_px,
                descent_px,
                ink_descent_px,
                glyph_h,
                line_h,
            }
        } else {
            let line_h = ssz * 1.25;
            let ascent_px = ssz * 0.8;
            let descent_px = -(ssz * 0.2);
            Self {
                ssz,
                scale: 0.0,
                hint_q6,
                outline_px,
                outline_scale: 0.0,
                ascent_px,
                ink_ascent_px: ascent_px,
                descent_px,
                ink_descent_px: descent_px,
                glyph_h: line_h,
                line_h,
            }
        }
    }
}

/// Snaps a device-px baseline deterministically to an integer pixel row.
///
/// The `+1e-3` half-pixel tie-breaker prevents ±1 device-pixel jitter between sibling labels
/// on the same row whose floating-point layout origins differ by `±1e-5` near `x.5`.
#[inline]
#[must_use]
pub fn snap_baseline(y: f32) -> i32 {
    (y + 1e-3).round() as i32
}

/// Computes the vertical origin (`top_y`) of a block of `n_lines` inside `[rect_y, rect_y + rect_h]`.
#[inline]
#[must_use]
pub fn text_block_top_y(rect_y: f32, rect_h: f32, n_lines: usize, m: &LineMetrics) -> f32 {
    if rect_h > 0.0 {
        let block_h = if n_lines <= 1 {
            m.glyph_h
        } else {
            n_lines as f32 * m.line_h
        };
        rect_y + (rect_h - block_h) * 0.5
    } else {
        rect_y
    }
}

/// Computes the snapped integer baseline `by` for line `line_idx` of `n_lines`.
///
/// Uses typographic `ascent_px`/`descent_px` (never `head.yMax` ink union bounds) so sibling font
/// weights and multi-font rows stay aligned. For single-line text (`n_lines <= 1`), computes the
/// baseline directly from the vertical center `rect_y + rect_h * 0.5` so sibling labels with
/// identical row centers never suffer floating-point cancellation splits.
#[inline]
#[must_use]
pub fn line_baseline(
    rect_y: f32,
    rect_h: f32,
    top_y: f32,
    line_idx: usize,
    n_lines: usize,
    m: &LineMetrics,
) -> i32 {
    if n_lines <= 1 && line_idx == 0 {
        let raw = if rect_h > 0.0 {
            (rect_y + rect_h * 0.5) + (m.ascent_px + m.descent_px) * 0.5
        } else {
            rect_y + m.ascent_px
        };
        snap_baseline(raw)
    } else {
        snap_baseline(top_y + line_idx as f32 * m.line_h + m.ascent_px)
    }
}

/// Computes the horizontal start coordinate `lx` of a line of width `line_w`.
///
/// When `point_anchor` is true and `rect_w <= 0.0`, `Center` centers around `rect_x` and `End`
/// right-aligns to `rect_x` (for canvas plot labels anchored to a point). Otherwise behaves as
/// box alignment clamped to `>= rect_x`.
#[inline]
#[must_use]
pub fn align_line_x(
    rect_x: f32,
    rect_w: f32,
    align: TextAlignMode,
    line_w: f32,
    point_anchor: bool,
) -> f32 {
    if point_anchor && rect_w <= 0.0 {
        match align {
            TextAlignMode::Start => rect_x,
            TextAlignMode::Center => rect_x - line_w * 0.5,
            TextAlignMode::End => rect_x - line_w,
        }
    } else {
        rect_x
            + match align {
                TextAlignMode::Start => 0.0,
                TextAlignMode::Center => ((rect_w - line_w) * 0.5).max(0.0),
                TextAlignMode::End => (rect_w - line_w).max(0.0),
            }
    }
}

/// Resolves the fallback face, content hash, and outline scale for shaped glyph `face_idx`.
#[inline]
#[must_use]
pub fn resolve_glyph_face(
    primary: &FontFace,
    primary_hash: u64,
    face_idx: usize,
    outline_px: f32,
) -> (&FontFace, u64, f32) {
    let gface = primary.face_at(face_idx);
    let ghash = if face_idx == 0 {
        primary_hash
    } else {
        gface.content_hash()
    };
    let gsc = if gface.units_per_em > 0 {
        outline_px / f32::from(gface.units_per_em)
    } else {
        0.0
    };
    (gface, ghash, gsc)
}

/// Extracts the render outline (hinted at exact `outline_px` when `hint_q6 != 0`, else unhinted).
pub fn outline_for_render(
    gface: &FontFace,
    glyph_id: u16,
    hint_q6: u16,
    outline_px: f32,
    axes: &[(&str, f32)],
) -> Result<GlyphOutline, FontError> {
    if hint_q6 != 0 {
        gface
            .outline_glyph_hinted(glyph_id, outline_px, axes)
            .or_else(|_| gface.outline_glyph_with_axes(glyph_id, axes))
    } else {
        gface.outline_glyph_with_axes(glyph_id, axes)
    }
}

/// Computes conservative device-px ink bounds `[x, y, w, h]` for a placed text run, accounting for
/// font identity (`head.x_min`/`head.x_max`/`ink_ascent`/`ink_descent`, fallback chain metrics),
/// alignment, baseline snapping, and overshoot padding.
#[must_use]
pub fn text_ink_bounds(
    rect: [f32; 4],
    align: TextAlignMode,
    point_anchor: bool,
    max_line_w: f32,
    n_lines: usize,
    face: Option<&FontFace>,
    ssz: f32,
) -> [f32; 4] {
    let m = LineMetrics::for_face(face, ssz);
    let n_lines = n_lines.max(1);
    let top_y = text_block_top_y(rect[1], rect[3], n_lines, &m);
    let first_by = line_baseline(rect[1], rect[3], top_y, 0, n_lines, &m) as f32;
    let last_by = if n_lines == 1 {
        first_by
    } else {
        line_baseline(rect[1], rect[3], top_y, n_lines - 1, n_lines, &m) as f32
    };

    let (mut max_ink_asc, mut min_ink_desc, mut left_overhang, mut right_overhang) =
        (m.ink_ascent_px, m.ink_descent_px, 0.0f32, 0.0f32);
    if let Some(f) = face {
        for sub in f.faces() {
            if sub.units_per_em == 0 {
                continue;
            }
            let sc = m.ssz / f32::from(sub.units_per_em);
            max_ink_asc = max_ink_asc.max(f32::from(sub.ink_ascent().max(0)) * sc);
            min_ink_desc = min_ink_desc.min(f32::from(sub.ink_descent().min(0)) * sc);
            if sub.is_system() {
                continue;
            }
            left_overhang = left_overhang.max((-f32::from(sub.x_min.min(0))) * sc);
            // Right overhang above 1 em (italics/swashes).
            let excess_r = (f32::from(sub.x_max) - f32::from(sub.units_per_em)).max(0.0) * sc;
            right_overhang = right_overhang.max(excess_r);
        }
    }

    let lx = align_line_x(rect[0], rect[2], align, max_line_w, point_anchor);
    let pad_x = (m.ssz * 0.25).max(3.0);
    let pad_y = 2.0f32;
    let x0 = lx - pad_x.max(left_overhang + 2.0);
    let x1 = (lx + max_line_w).max(rect[0] + rect[2]) + pad_x.max(right_overhang + 2.0);
    let y0 = (first_by - max_ink_asc).min(rect[1]) - pad_y;
    let y1 = (last_by - min_ink_desc).max(rect[1] + rect[3]) + pad_y;
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

/// Shared metrics for the built-in 5x7 faceless fallback bitmap font.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FallbackLineMetrics {
    pub sz: f32,
    pub adv: f32,
    pub dst_y: i32,
    pub gw: u32,
    pub gh: u32,
}

impl FallbackLineMetrics {
    #[inline]
    #[must_use]
    pub fn for_line(line_y: f32, size_px: f32) -> Self {
        let sz = if size_px.is_finite() {
            size_px.max(6.0)
        } else {
            14.0
        };
        let adv = sz * 0.56;
        let dst_y = snap_baseline(line_y + sz * 0.14);
        let gw = (adv * 0.84).round().max(1.0) as u32;
        let gh = (sz * 0.78).round().max(1.0) as u32;
        Self {
            sz,
            adv,
            dst_y,
            gw,
            gh,
        }
    }

    #[inline]
    #[must_use]
    pub fn measure_width(text: &str, size_px: f32) -> f32 {
        let sz = if size_px.is_finite() {
            size_px.max(6.0)
        } else {
            14.0
        };
        text.chars().count() as f32 * sz * 0.56
    }

    /// Device-pixel span `[start, end)` covered by cell `c` of `n` across `len` pixels.
    #[inline]
    #[must_use]
    pub const fn cell_span(c: u32, n: u32, len: u32) -> (u32, u32) {
        ((c * len).div_ceil(n), ((c + 1) * len).div_ceil(n))
    }
}

/// The 5x7 cells of `ch` in the faceless fallback font: bit `(6 - row) * 5 + (4 - col)` is lit.
#[must_use]
pub fn fallback_glyph_bits(ch: char) -> u64 {
    match ch {
        ' '..='~' => FONT_5X7[(ch as usize) - 32],
        '•' => 0x1dff_fdc0,
        '…' => 0x0000_00015,
        _ => FONT_5X7[(b'?' as usize) - 32],
    }
}

const FONT_5X7: [u64; 95] = [
    0x000000000,
    0x108421004,
    0x294000000,
    0x2bea57d40,
    0x11f4717c4,
    0x674444c60,
    0x324a6564e,
    0x108800000,
    0x088842082,
    0x208210888,
    0x009575480,
    0x0084f9080,
    0x000001088,
    0x0000f8000,
    0x000000084,
    0x044444000,
    0x3a75ae62e,
    0x11c42108e,
    0x3a213221f,
    0x3a213062e,
    0x08ca97c42,
    0x7e1e0862e,
    0x3a1e8c62e,
    0x7c2222108,
    0x3a317462e,
    0x3a317844e,
    0x008401080,
    0x008401088,
    0x088882082,
    0x001f07c00,
    0x208208888,
    0x3a2131004,
    0x3a37ade0e,
    0x11518fe31,
    0x7a31f463e,
    0x3a308422e,
    0x7a318c63e,
    0x7e10f421f,
    0x7e10f4210,
    0x3a30bc62f,
    0x4631fc631,
    0x38842108e,
    0x1c4214a4c,
    0x4654c5251,
    0x42108421f,
    0x47758c631,
    0x47359c631,
    0x3a318c62e,
    0x7a31f4210,
    0x3a318d64f,
    0x7a31f5251,
    0x3a307062e,
    0x7c8421084,
    0x46318c62e,
    0x46318c544,
    0x46318d771,
    0x462a22a31,
    0x462a21084,
    0x7c222221f,
    0x39084210e,
    0x410410400,
    0x38421084e,
    0x115100000,
    0x00000001f,
    0x208000000,
    0x000e0be2f,
    0x421e8c63e,
    0x000e8422e,
    0x042f8c62f,
    0x000e8fe0e,
    0x191e42108,
    0x01f18bc2e,
    0x421e8c631,
    0x100e2108e,
    0x080610a4c,
    0x4212a6292,
    0x30842108e,
    0x001aad631,
    0x001e8c631,
    0x000e8c62e,
    0x001e8fa10,
    0x000f8bc21,
    0x0016cc210,
    0x000f8383e,
    0x211e42126,
    0x00118c62f,
    0x00118c544,
    0x00118d6aa,
    0x001151151,
    0x00118bc2e,
    0x001f1111f,
    0x190882106,
    0x108421084,
    0x30420884c,
    0x015400000,
];
