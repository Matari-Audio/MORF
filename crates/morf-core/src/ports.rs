//! What a frame hands to a GPU backend: which surface, and which pixels changed.

/// Opaque surface identifier (main window, DAW child view, OS popover, or dock tear-off).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SurfaceId(pub u32);

/// Frame damage summary handed to the GPU backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "tiles stay inline so per-frame damage never allocates"
)]
pub enum FrameDamage {
    /// Zero pixels changed; submit nothing to the GPU.
    None,
    /// Up to 16 disjoint dirty rectangles in physical device pixels.
    Tiles { rects: [[u32; 4]; 16], len: usize },
    /// Full redraw (resize, theme switch, or >50% damaged area).
    Full,
}

impl FrameDamage {
    pub const MAX_TILES: usize = 16;

    pub fn from_tiles(tiles: &[[u32; 4]]) -> Result<Self, &'static str> {
        if tiles.is_empty() {
            return Ok(Self::None);
        }
        if tiles.len() > Self::MAX_TILES {
            return Err("exceeded maximum of 16 dirty tiles");
        }
        let mut rects = [[0u32; 4]; Self::MAX_TILES];
        for (dst, &rect) in rects.iter_mut().zip(tiles.iter()) {
            if rect[2] == 0 || rect[3] == 0 {
                return Err("dirty tile width and height must be non-zero");
            }
            *dst = rect;
        }
        Ok(Self::Tiles {
            rects,
            len: tiles.len(),
        })
    }

    /// Bounding box `[x0, y0, x1 - x0, y1 - y0]` covering all tiles when `len > 1`, else `None`.
    #[must_use]
    pub fn merged_bbox(&self) -> Option<[u32; 4]> {
        let Self::Tiles { rects, len } = self else {
            return None;
        };
        if *len <= 1 {
            return None;
        }
        let b = rects[..*len]
            .iter()
            .fold([u32::MAX, u32::MAX, 0, 0], |b, &[x, y, w, h]| {
                [
                    b[0].min(x),
                    b[1].min(y),
                    b[2].max(x.saturating_add(w)),
                    b[3].max(y.saturating_add(h)),
                ]
            });
        Some([b[0], b[1], b[2] - b[0], b[3] - b[1]])
    }
}
