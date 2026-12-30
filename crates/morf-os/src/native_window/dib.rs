//! Pure-Rust, zero-`unsafe` Windows `CF_DIB` / `CF_DIBV5` decoder.
//!
//! Kept cross-platform so Linux unit tests exercise every valid and hostile DIB layout without
//! requiring Windows. Decodes uncompressed 24-bit `BI_RGB`, 32-bit `BI_RGB`, and 32-bit
//! `BI_BITFIELDS` / `BI_ALPHABITFIELDS` images (both bottom-up and top-down) into straight-alpha
//! RGBA8, normalizing legacy unspecified-alpha 32-bit `BI_RGB` all-zero alpha channels to opaque
//! (`255`) while preserving explicit non-zero alpha masks verbatim.

use morf_core::{
    ClipboardImage, ClipboardImageOutcome, MAX_CLIPBOARD_IMAGE_DIMENSION,
    MAX_CLIPBOARD_IMAGE_PIXELS,
};

const BITMAPINFOHEADER_SIZE: usize = 40;
const BITMAPV2INFOHEADER_SIZE: usize = 52;
const BITMAPV3INFOHEADER_SIZE: usize = 56;
const MAX_DIB_HEADER_SIZE: usize = 256;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;

#[inline]
fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

#[inline]
fn read_i32_le(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(i32::from_le_bytes(slice))
}

#[inline]
const fn is_contiguous_mask(mask: u32) -> bool {
    if mask == 0 {
        return true;
    }
    let shifted = mask >> mask.trailing_zeros();
    (shifted & shifted.wrapping_add(1)) == 0
}

#[inline]
fn extract_masked_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let raw = (pixel & mask) >> shift;
    if bits == 8 {
        raw as u8
    } else {
        let max_val = (1u64 << bits) - 1;
        ((u64::from(raw) * 255 + (max_val / 2)) / max_val) as u8
    }
}

/// Decodes a Windows `CF_DIB` or `CF_DIBV5` buffer into [`ClipboardImage::Rgba8`].
///
/// Strictly enforces `max_bytes` before allocation, checks all header offsets, dimensions
/// (`<= MAX_CLIPBOARD_IMAGE_DIMENSION`), total pixels (`<= MAX_CLIPBOARD_IMAGE_PIXELS`),
/// 4-byte-aligned scanline stride, and bitfield masks without panicking or reading out of bounds.
#[must_use]
pub(crate) fn decode_dib_to_rgba8(bytes: &[u8], max_bytes: usize) -> ClipboardImageOutcome {
    if bytes.is_empty() {
        return ClipboardImageOutcome::Empty;
    }
    if bytes.len() > max_bytes {
        return ClipboardImageOutcome::Oversized {
            limit_bytes: max_bytes,
        };
    }
    if bytes.len() < BITMAPINFOHEADER_SIZE {
        return ClipboardImageOutcome::Failed("truncated DIB header".into());
    }

    let Some(header_size_u32) = read_u32_le(bytes, 0) else {
        return ClipboardImageOutcome::Failed("truncated DIB header".into());
    };
    let header_size = header_size_u32 as usize;
    if header_size < BITMAPINFOHEADER_SIZE || header_size > bytes.len() {
        return ClipboardImageOutcome::Failed("invalid DIB header size".into());
    }
    // Reject absurd header sizes that do not correspond to standard BITMAP*HEADER versions
    // (BITMAPINFOHEADER=40, V2=52, V3=56, V4=108, V5=124).
    if header_size > MAX_DIB_HEADER_SIZE {
        return ClipboardImageOutcome::Unsupported;
    }

    let (Some(raw_width), Some(raw_height), Some(planes), Some(bit_count), Some(compression)) = (
        read_i32_le(bytes, 4),
        read_i32_le(bytes, 8),
        read_u16_le(bytes, 12),
        read_u16_le(bytes, 14),
        read_u32_le(bytes, 16),
    ) else {
        return ClipboardImageOutcome::Failed("truncated DIB header fields".into());
    };
    let Some(clr_used) = read_u32_le(bytes, 32) else {
        return ClipboardImageOutcome::Failed("truncated DIB color table count".into());
    };

    if planes != 1 {
        return ClipboardImageOutcome::Failed("unsupported DIB plane count".into());
    }
    if raw_width <= 0 || raw_height == 0 {
        return ClipboardImageOutcome::Failed("invalid DIB dimensions".into());
    }
    let width = raw_width as u32;
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();
    if width > MAX_CLIPBOARD_IMAGE_DIMENSION || height > MAX_CLIPBOARD_IMAGE_DIMENSION {
        return ClipboardImageOutcome::Failed("DIB dimensions exceed maximum limit".into());
    }

    let Some(pixel_count) = (width as usize).checked_mul(height as usize) else {
        return ClipboardImageOutcome::Failed("DIB pixel count overflow".into());
    };
    if pixel_count > MAX_CLIPBOARD_IMAGE_PIXELS {
        return ClipboardImageOutcome::Failed("DIB pixel count exceeds maximum limit".into());
    }
    let Some(rgba_len) = pixel_count.checked_mul(4) else {
        return ClipboardImageOutcome::Failed("DIB output byte size overflow".into());
    };

    if bit_count != 24 && bit_count != 32 {
        return ClipboardImageOutcome::Unsupported;
    }

    // Parse bitfield masks and compute where pixel data begins.
    // For BITMAPINFOHEADER (size == 40) with BI_BITFIELDS / BI_ALPHABITFIELDS, the 3 or 4 DWORD
    // channel masks follow immediately after the 40-byte header.
    // For BITMAPV2+ headers (size >= 52), masks live INSIDE the header at offsets 40..56.
    let (masks, extra_mask_bytes): (Option<[u32; 4]>, usize) = match (compression, bit_count) {
        (BI_RGB, 24 | 32) => (None, 0),
        (BI_BITFIELDS, 32) => {
            let (r, g, b, a, extra) = if header_size == BITMAPINFOHEADER_SIZE {
                let (Some(r), Some(g), Some(b)) = (
                    read_u32_le(bytes, 40),
                    read_u32_le(bytes, 44),
                    read_u32_le(bytes, 48),
                ) else {
                    return ClipboardImageOutcome::Failed("truncated DIB bitfield masks".into());
                };
                (r, g, b, 0u32, 12usize)
            } else if header_size >= BITMAPV2INFOHEADER_SIZE {
                let (Some(r), Some(g), Some(b)) = (
                    read_u32_le(bytes, 40),
                    read_u32_le(bytes, 44),
                    read_u32_le(bytes, 48),
                ) else {
                    return ClipboardImageOutcome::Failed("truncated DIBv2+ bitfield masks".into());
                };
                let a = if header_size >= BITMAPV3INFOHEADER_SIZE {
                    read_u32_le(bytes, 52).unwrap_or(0)
                } else {
                    0
                };
                (r, g, b, a, 0usize)
            } else {
                return ClipboardImageOutcome::Unsupported;
            };
            (Some([r, g, b, a]), extra)
        }
        (BI_ALPHABITFIELDS, 32) => {
            let (r, g, b, a, extra) = if header_size == BITMAPINFOHEADER_SIZE {
                let (Some(r), Some(g), Some(b), Some(a)) = (
                    read_u32_le(bytes, 40),
                    read_u32_le(bytes, 44),
                    read_u32_le(bytes, 48),
                    read_u32_le(bytes, 52),
                ) else {
                    return ClipboardImageOutcome::Failed(
                        "truncated DIB alpha bitfield masks".into(),
                    );
                };
                (r, g, b, a, 16usize)
            } else if header_size >= BITMAPV3INFOHEADER_SIZE {
                let (Some(r), Some(g), Some(b), Some(a)) = (
                    read_u32_le(bytes, 40),
                    read_u32_le(bytes, 44),
                    read_u32_le(bytes, 48),
                    read_u32_le(bytes, 52),
                ) else {
                    return ClipboardImageOutcome::Failed(
                        "truncated DIBv3+ alpha bitfield masks".into(),
                    );
                };
                (r, g, b, a, 0usize)
            } else {
                return ClipboardImageOutcome::Unsupported;
            };
            (Some([r, g, b, a]), extra)
        }
        _ => return ClipboardImageOutcome::Unsupported,
    };

    if let Some([r, g, b, a]) = masks
        && (r == 0
            || g == 0
            || b == 0
            || (r & g) != 0
            || (r & b) != 0
            || (g & b) != 0
            || ((r | g | b) & a) != 0
            || !is_contiguous_mask(r)
            || !is_contiguous_mask(g)
            || !is_contiguous_mask(b)
            || !is_contiguous_mask(a))
    {
        return ClipboardImageOutcome::Unsupported;
    }

    // For 32-bit `BI_RGB` with a V3/V4/V5 header, a non-zero `bV4AlphaMask` at offset 52 marks an
    // explicit alpha channel whose all-zero values must be preserved verbatim rather than rewritten
    // to opaque. Validate it with the same contiguity/non-overlap checks as `BI_BITFIELDS`.
    let rgb32_explicit_alpha_mask =
        if compression == BI_RGB && bit_count == 32 && header_size >= BITMAPV3INFOHEADER_SIZE {
            let a_mask = read_u32_le(bytes, 52).unwrap_or(0);
            if a_mask != 0 && ((a_mask & 0x00FF_FFFF) != 0 || !is_contiguous_mask(a_mask)) {
                return ClipboardImageOutcome::Unsupported;
            }
            a_mask
        } else {
            0
        };

    let Some(color_table_bytes) = (clr_used as usize).checked_mul(4) else {
        return ClipboardImageOutcome::Failed("DIB color table overflow".into());
    };
    let Some(pixel_offset) = header_size
        .checked_add(extra_mask_bytes)
        .and_then(|v| v.checked_add(color_table_bytes))
    else {
        return ClipboardImageOutcome::Failed("DIB pixel offset overflow".into());
    };

    // Standard Win32 DIB scanlines are padded to 4-byte (DWORD) boundaries.
    let Some(row_bits) = (width as usize).checked_mul(bit_count as usize) else {
        return ClipboardImageOutcome::Failed("DIB stride overflow".into());
    };
    let Some(row_stride) = row_bits.checked_add(31).map(|b| (b / 32) * 4) else {
        return ClipboardImageOutcome::Failed("DIB stride overflow".into());
    };
    let Some(src_bytes_needed) = row_stride.checked_mul(height as usize) else {
        return ClipboardImageOutcome::Failed("DIB pixel buffer size overflow".into());
    };
    let Some(src_end) = pixel_offset.checked_add(src_bytes_needed) else {
        return ClipboardImageOutcome::Failed("DIB buffer end overflow".into());
    };
    let Some(src) = bytes.get(pixel_offset..src_end) else {
        return ClipboardImageOutcome::Failed("truncated DIB pixel data".into());
    };

    let mut pixels = vec![0u8; rgba_len];
    let w = width as usize;
    let h = height as usize;

    match (bit_count, masks) {
        (24, None) => {
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let src_row = &src[src_y * row_stride..src_y * row_stride + w * 3];
                let dst_row = &mut pixels[y * w * 4..(y + 1) * w * 4];
                for (src_px, dst_px) in src_row
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    dst_px[0] = src_px[2]; // R
                    dst_px[1] = src_px[1]; // G
                    dst_px[2] = src_px[0]; // B
                    dst_px[3] = 255;
                }
            }
        }
        (32, None) if rgb32_explicit_alpha_mask != 0 => {
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let src_row = &src[src_y * row_stride..src_y * row_stride + w * 4];
                let dst_row = &mut pixels[y * w * 4..(y + 1) * w * 4];
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    let raw = u32::from_le_bytes(*src_px);
                    dst_px[0] = src_px[2]; // R
                    dst_px[1] = src_px[1]; // G
                    dst_px[2] = src_px[0]; // B
                    dst_px[3] = extract_masked_channel(raw, rgb32_explicit_alpha_mask);
                }
            }
        }
        (32, None) => {
            let mut any_nonzero_alpha = false;
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let src_row = &src[src_y * row_stride..src_y * row_stride + w * 4];
                let dst_row = &mut pixels[y * w * 4..(y + 1) * w * 4];
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    let a = src_px[3];
                    any_nonzero_alpha |= a != 0;
                    dst_px[0] = src_px[2]; // R
                    dst_px[1] = src_px[1]; // G
                    dst_px[2] = src_px[0]; // B
                    dst_px[3] = a;
                }
            }
            if !any_nonzero_alpha {
                for px in pixels.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
        }
        (32, Some([r_mask, g_mask, b_mask, a_mask])) => {
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let src_row = &src[src_y * row_stride..src_y * row_stride + w * 4];
                let dst_row = &mut pixels[y * w * 4..(y + 1) * w * 4];
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    let raw = u32::from_le_bytes(*src_px);
                    dst_px[0] = extract_masked_channel(raw, r_mask);
                    dst_px[1] = extract_masked_channel(raw, g_mask);
                    dst_px[2] = extract_masked_channel(raw, b_mask);
                    dst_px[3] = if a_mask == 0 {
                        255
                    } else {
                        // Explicit non-zero alpha mask: preserve decoded alpha verbatim,
                        // including fully transparent (all-zero) images.
                        extract_masked_channel(raw, a_mask)
                    };
                }
            }
        }
        _ => return ClipboardImageOutcome::Unsupported,
    }

    ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
        width,
        height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf_core::DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES;

    fn make_dib_header(
        header_size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        clr_used: u32,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; header_size as usize];
        buf[0..4].copy_from_slice(&header_size.to_le_bytes());
        buf[4..8].copy_from_slice(&width.to_le_bytes());
        buf[8..12].copy_from_slice(&height.to_le_bytes());
        buf[12..14].copy_from_slice(&planes.to_le_bytes());
        buf[14..16].copy_from_slice(&bit_count.to_le_bytes());
        buf[16..20].copy_from_slice(&compression.to_le_bytes());
        buf[32..36].copy_from_slice(&clr_used.to_le_bytes());
        buf
    }

    #[test]
    fn decodes_24bit_bottom_up_with_dword_padding() {
        // 3x2 24-bit image: 3 * 3 = 9 bytes/row -> padded to 12 bytes/row.
        // Bottom-up: row 0 in buffer is visual bottom row (y=1), row 1 is visual top row (y=0).
        let mut dib = make_dib_header(40, 3, 2, 1, 24, BI_RGB, 0);
        // Bottom row (y=1): Blue, Green, Red + 3 padding bytes
        dib.extend_from_slice(&[
            255, 0, 0, // B=255 -> Blue
            0, 255, 0, // G=255 -> Green
            0, 0, 255, // R=255 -> Red
            0xAA, 0xBB, 0xCC, // padding
        ]);
        // Top row (y=0): White, Black, Yellow + 3 padding bytes
        dib.extend_from_slice(&[
            255, 255, 255, // White
            0, 0, 0, // Black
            0, 255, 255, // Yellow (B=0, G=255, R=255)
            0x11, 0x22, 0x33, // padding
        ]);

        let out = decode_dib_to_rgba8(&dib, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES);
        assert_eq!(
            out,
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 3,
                height: 2,
                pixels: vec![
                    // y = 0 (top)
                    255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 0, 255, // y = 1 (bottom)
                    0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255,
                ],
            })
        );
    }

    #[test]
    fn decodes_32bit_top_down_preserving_real_alpha_and_normalizing_all_zero_alpha() {
        // 1. Real non-zero alpha is preserved verbatim.
        let mut dib = make_dib_header(40, 2, -1, 1, 32, BI_RGB, 0);
        dib.extend_from_slice(&[
            10, 20, 30, 128, // BGRA -> RGBA(30, 20, 10, 128)
            40, 50, 60, 0, // BGRA -> RGBA(60, 50, 40, 0)
        ]);
        assert_eq!(
            decode_dib_to_rgba8(&dib, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 2,
                height: 1,
                pixels: vec![30, 20, 10, 128, 60, 50, 40, 0],
            })
        );

        // 2. Legacy 32-bit BI_RGB with all-zero alpha channel normalizes to opaque (255).
        let mut legacy = make_dib_header(40, 2, -1, 1, 32, BI_RGB, 0);
        legacy.extend_from_slice(&[
            10, 20, 30, 0, //
            40, 50, 60, 0, //
        ]);
        assert_eq!(
            decode_dib_to_rgba8(&legacy, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 2,
                height: 1,
                pixels: vec![30, 20, 10, 255, 60, 50, 40, 255],
            })
        );
    }

    #[test]
    fn decodes_dibv5_and_v1_bi_bitfields_masks() {
        // CF_DIBV5 (124-byte header) with BI_BITFIELDS and RGBA channel masks embedded inside header.
        let mut v5 = make_dib_header(124, 1, -1, 1, 32, BI_BITFIELDS, 0);
        v5[40..44].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // R in lowest byte
        v5[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        v5[48..52].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // B
        v5[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A
        v5.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(
            decode_dib_to_rgba8(&v5, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 1,
                height: 1,
                pixels: vec![0x12, 0x34, 0x56, 0x78],
            })
        );

        // Classic 40-byte BITMAPINFOHEADER + 12-byte trailing BI_BITFIELDS masks (no alpha mask -> 255).
        let mut v1 = make_dib_header(40, 1, -1, 1, 32, BI_BITFIELDS, 0);
        v1.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        v1.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        v1.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
        v1.extend_from_slice(&0x00AA_BBCCu32.to_le_bytes());
        assert_eq!(
            decode_dib_to_rgba8(&v1, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 1,
                height: 1,
                pixels: vec![0xAA, 0xBB, 0xCC, 255],
            })
        );
    }

    #[test]
    fn rejects_hostile_and_malformed_dib_inputs_without_panicking() {
        // Empty
        assert_eq!(
            decode_dib_to_rgba8(&[], DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Empty
        );

        // Truncated header
        assert!(matches!(
            decode_dib_to_rgba8(&[40, 0, 0, 0, 1, 2, 3], DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Failed(_)
        ));

        // Zero / negative width, zero height, i32::MIN height (abs overflow guard)
        for (w, h) in [(0, 1), (-4, 4), (4, 0), (1, i32::MIN), (i32::MAX, 1)] {
            let dib = make_dib_header(40, w, h, 1, 32, BI_RGB, 0);
            assert!(
                matches!(
                    decode_dib_to_rgba8(&dib, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
                    ClipboardImageOutcome::Failed(_)
                ),
                "dimensions ({w}, {h}) must fail cleanly"
            );
        }

        // Dimensions exceeding 16384 or pixel cap (16384 x 16384 = 268M pixels > 64M cap)
        let huge = make_dib_header(40, 16_384, 16_384, 1, 32, BI_RGB, 0);
        assert!(matches!(
            decode_dib_to_rgba8(&huge, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Failed(_)
        ));

        // Oversized input buffer rejected BEFORE decoding
        let mut ok_small = make_dib_header(40, 1, -1, 1, 32, BI_RGB, 0);
        ok_small.extend_from_slice(&[1, 2, 3, 255]);
        assert_eq!(
            decode_dib_to_rgba8(&ok_small, 32),
            ClipboardImageOutcome::Oversized { limit_bytes: 32 }
        );

        // Truncated pixel data
        let truncated_px = make_dib_header(40, 4, 4, 1, 32, BI_RGB, 0);
        assert!(matches!(
            decode_dib_to_rgba8(&truncated_px, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Failed(_)
        ));

        // Unsupported compression (BI_RLE8 = 1, BI_JPEG = 4) & unsupported bit depth (8, 16)
        for (bpp, comp) in [
            (8, BI_RGB),
            (16, BI_RGB),
            (32, 1),
            (32, 4),
            (24, BI_BITFIELDS),
        ] {
            let dib = make_dib_header(40, 2, 2, 1, bpp, comp, 0);
            assert_eq!(
                decode_dib_to_rgba8(&dib, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
                ClipboardImageOutcome::Unsupported,
                "bpp={bpp}, comp={comp} must return Unsupported"
            );
        }

        // Overlapping / non-contiguous bitfield masks
        let mut bad_masks = make_dib_header(40, 1, -1, 1, 32, BI_BITFIELDS, 0);
        bad_masks.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        bad_masks.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // overlaps R
        bad_masks.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        bad_masks.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(
            decode_dib_to_rgba8(&bad_masks, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Unsupported
        );

        // Overflowing biClrUsed
        let overflow_clr = make_dib_header(40, 1, -1, 1, 32, BI_RGB, u32::MAX);
        assert!(matches!(
            decode_dib_to_rgba8(&overflow_clr, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Failed(_)
        ));
    }

    #[test]
    fn preserves_explicit_zero_alpha_masks_and_decodes_10bit_masks() {
        // 1. 40-byte header + BI_ALPHABITFIELDS (explicit non-zero alpha mask) with all-zero alpha
        //    must preserve alpha = 0x00 verbatim (never rewritten to opaque 0xFF).
        let mut alpha_bf = make_dib_header(40, 1, -1, 1, 32, BI_ALPHABITFIELDS, 0);
        alpha_bf.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        alpha_bf.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        alpha_bf.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
        alpha_bf.extend_from_slice(&0xFF00_0000u32.to_le_bytes()); // A (explicit)
        alpha_bf.extend_from_slice(&0x0010_2030u32.to_le_bytes());
        assert_eq!(
            decode_dib_to_rgba8(&alpha_bf, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 1,
                height: 1,
                pixels: vec![0x10, 0x20, 0x30, 0x00],
            })
        );

        // 2. BITMAPV5HEADER with BI_BITFIELDS and explicit non-zero alpha mask preserves 0x00 alpha.
        let mut v5_bf_transparent = make_dib_header(124, 2, -1, 1, 32, BI_BITFIELDS, 0);
        v5_bf_transparent[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        v5_bf_transparent[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        v5_bf_transparent[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        v5_bf_transparent[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        v5_bf_transparent.extend_from_slice(&0x0011_2233u32.to_le_bytes());
        v5_bf_transparent.extend_from_slice(&0x0044_5566u32.to_le_bytes());
        assert_eq!(
            decode_dib_to_rgba8(&v5_bf_transparent, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 2,
                height: 1,
                pixels: vec![0x11, 0x22, 0x33, 0x00, 0x44, 0x55, 0x66, 0x00],
            })
        );

        // 3. BITMAPV5HEADER with BI_RGB and explicit bV5AlphaMask != 0 preserves 0x00 alpha,
        //    whereas bV5AlphaMask == 0 still normalizes legacy all-zero alpha to 0xFF.
        let mut v5_rgb_explicit = make_dib_header(124, 1, -1, 1, 32, BI_RGB, 0);
        v5_rgb_explicit[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        v5_rgb_explicit.extend_from_slice(&[0x33, 0x22, 0x11, 0x00]); // BGRA
        assert_eq!(
            decode_dib_to_rgba8(&v5_rgb_explicit, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 1,
                height: 1,
                pixels: vec![0x11, 0x22, 0x33, 0x00],
            })
        );

        let mut v5_rgb_legacy = make_dib_header(124, 1, -1, 1, 32, BI_RGB, 0);
        // bV5AlphaMask left as 0 -> legacy unspecified alpha normalizes to opaque 0xFF.
        v5_rgb_legacy.extend_from_slice(&[0x33, 0x22, 0x11, 0x00]); // BGRA
        assert_eq!(
            decode_dib_to_rgba8(&v5_rgb_legacy, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 1,
                height: 1,
                pixels: vec![0x11, 0x22, 0x33, 0xFF],
            })
        );

        // 4. Non-8-bit contiguous masks (RGB10A2: 10-bit R/G/B + 2-bit A) scale cleanly to 8-bit.
        let mut rgb10a2 = make_dib_header(124, 1, -1, 1, 32, BI_BITFIELDS, 0);
        rgb10a2[40..44].copy_from_slice(&0x0000_03FFu32.to_le_bytes()); // R: 10 bits
        rgb10a2[44..48].copy_from_slice(&0x000F_FC00u32.to_le_bytes()); // G: 10 bits
        rgb10a2[48..52].copy_from_slice(&0x3FF0_0000u32.to_le_bytes()); // B: 10 bits
        rgb10a2[52..56].copy_from_slice(&0xC000_0000u32.to_le_bytes()); // A: 2 bits
        // R=1023 (max -> 255), G=512 (~half -> 128), B=0 (0), A=3 (max -> 255)
        let px: u32 = 1023 | (512 << 10) | (3 << 30);
        rgb10a2.extend_from_slice(&px.to_le_bytes());
        assert_eq!(
            decode_dib_to_rgba8(&rgb10a2, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES),
            ClipboardImageOutcome::Image(ClipboardImage::Rgba8 {
                width: 1,
                height: 1,
                pixels: vec![255, 128, 0, 255],
            })
        );
    }
}
