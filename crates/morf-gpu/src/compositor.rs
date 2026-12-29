#![forbid(unsafe_code)]
//! Unified linear-light `RgbaF32` compositor for MORF Next.
//!
//! Unites SDF rounded quads, antialiased glyph bitmaps, filled and stroked
//! analytical vector `Draw` paths, linear-light gradients, clip-rect culling,
//! and IEC 61966-2-1 linear-to-sRGB conversion with optional IGN dithering.

use morf_geometry::image::{ImageFilter, ImageStyle, fit_rect, resolve_nine_slice, slice_axis};
use morf_geometry::vector::{Border, BorderAlign, Draw, Paint};
use morf_geometry::{Point, Rect};
use morf_theme::LinearRgba;

#[cfg(not(target_arch = "wasm32"))]
const PARALLEL_PIXEL_THRESHOLD: usize = 16_384;

/// Hardware-native + Visage blend modes (`SrcOver`..`MaskMult`) plus CPU-only `Overlay`.
/// `Overlay` has no fixed-function Vulkan blend equation and falls back to the CPU compositor.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendMode {
    #[default]
    SrcOver = 0,
    Opaque = 1,
    Add = 2,
    Sub = 3,
    Multiply = 4,
    Screen = 5,
    MaskAdd = 6,
    MaskRemove = 7,
    MaskMult = 8,
    Overlay = 9,
}

impl BlendMode {
    /// Every blend mode executed directly by the GPU fixed-function blend unit.
    pub const ALL_GPU: [Self; 9] = [
        Self::SrcOver,
        Self::Opaque,
        Self::Add,
        Self::Sub,
        Self::Multiply,
        Self::Screen,
        Self::MaskAdd,
        Self::MaskRemove,
        Self::MaskMult,
    ];
    #[inline]
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::SrcOver),
            1 => Some(Self::Opaque),
            2 => Some(Self::Add),
            3 => Some(Self::Sub),
            4 => Some(Self::Multiply),
            5 => Some(Self::Screen),
            6 => Some(Self::MaskAdd),
            7 => Some(Self::MaskRemove),
            8 => Some(Self::MaskMult),
            9 => Some(Self::Overlay),
            _ => None,
        }
    }
    #[inline]
    #[must_use]
    pub const fn gpu_supported(self) -> bool {
        !matches!(self, Self::Overlay)
    }
    /// Whether blending a transparent zero source `[0, 0, 0, 0]` leaves the destination unchanged.
    #[inline]
    #[must_use]
    pub const fn zero_is_noop(self) -> bool {
        !matches!(self, Self::Opaque | Self::MaskMult)
    }
}

const fn linear_to_srgb_lut_entry(i: usize) -> f32 {
    let c = (i as f64) / 4096.0;
    let srgb = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        let (mut lo, mut hi, mut iter) = (0.0f64, 1.0f64, 0);
        while iter < 40 {
            let mid = 0.5 * (lo + hi);
            let m2 = mid * mid;
            let m4 = m2 * m2;
            if m4 * m4 * m4 <= c {
                lo = mid;
            } else {
                hi = mid;
            }
            iter += 1;
        }
        let x5 = lo * lo * lo * lo * lo;
        1.055 * x5 - 0.055
    };
    let scaled = srgb * 255.0;
    if scaled <= 0.0 {
        0.0
    } else if scaled >= 255.0 {
        255.0
    } else {
        scaled as f32
    }
}

const fn build_linear_to_srgb_lut() -> [f32; 4097] {
    let mut lut = [0.0f32; 4097];
    let mut i = 0;
    while i < 4097 {
        lut[i] = linear_to_srgb_lut_entry(i);
        i += 1;
    }
    lut
}

/// 4096-entry compile-time IEC 61966-2-1 linear `[0.0..=1.0]` -> continuous sRGB `[0.0..=255.0]` LUT.
pub static LINEAR_TO_SRGB_LUT: [f32; 4097] = build_linear_to_srgb_lut();

const fn const_fract_pos(v: f64) -> f64 {
    v - (v as u64 as f64)
}

const fn build_ign_64x64() -> [f32; 4096] {
    let mut lut = [0.0f32; 4096];
    let mut y = 0usize;
    while y < 64 {
        let mut x = 0usize;
        while x < 64 {
            let inner = const_fract_pos(0.067_110_56 * (x as f64) + 0.005_837_15 * (y as f64));
            lut[(y << 6) | x] = const_fract_pos(52.982_918 * inner) as f32;
            x += 1;
        }
        y += 1;
    }
    lut
}

/// 64x64 precomputed Interleaved Gradient Noise (Jimenez 2014) lookup table.
const IGN_64X64: [f32; 4096] = build_ign_64x64();

#[inline]
fn all_finite(vals: &[f32]) -> bool {
    vals.iter().all(|v| v.is_finite())
}

#[inline]
pub(crate) fn sample_paint(paint: &Paint, x: f32, y: f32) -> [f32; 4] {
    match paint {
        Paint::Solid(c) => *c,
        Paint::Gradient(g) => g.sample(Point { x, y }),
    }
}

#[inline]
fn sdf_border_blend(
    sd: f32,
    fill_pm: [f32; 4],
    border_pm: [f32; 4],
    inset: f32,
    outset: f32,
) -> [f32; 4] {
    let (a_in, a_mid, a_out) = (
        aa_coverage(sd + inset),
        aa_coverage(sd),
        aa_coverage(sd - outset),
    );
    let (fw, bw) = (a_mid - (a_mid - a_in) * border_pm[3], a_out - a_in);
    [
        fill_pm[0] * fw + border_pm[0] * bw,
        fill_pm[1] * fw + border_pm[1] * bw,
        fill_pm[2] * fw + border_pm[2] * bw,
        fill_pm[3] * fw + border_pm[3] * bw,
    ]
}

#[inline]
/// Whole pixels `[x0, y0, x1)` x `[y0, y1)` of `size` that `[min_x, min_y, max_x, max_y]` touches inside `clip`.
fn clipped_pixel_bounds(
    size: [u32; 2],
    clip: Option<Rect>,
    [min_x, min_y, max_x, max_y]: [f32; 4],
) -> Option<(u32, u32, u32, u32)> {
    if !all_finite(&[min_x, min_y, max_x, max_y]) {
        return None;
    }
    let (mut x0, mut y0) = (min_x.max(0.0), min_y.max(0.0));
    let (mut x1, mut y1) = (max_x.min(size[0] as f32), max_y.min(size[1] as f32));
    if let Some(c) = clip {
        if !all_finite(&[c.x, c.y, c.w, c.h]) || c.w <= 0.0 || c.h <= 0.0 {
            return None;
        }
        x0 = x0.max(c.x);
        y0 = y0.max(c.y);
        x1 = x1.min(c.x + c.w);
        y1 = y1.min(c.y + c.h);
    }
    let (ix0, iy0) = (
        (x0.floor().max(0.0) as u32).min(size[0]),
        (y0.floor().max(0.0) as u32).min(size[1]),
    );
    let (ix1, iy1) = (
        (x1.ceil().max(0.0) as u32).min(size[0]),
        (y1.ceil().max(0.0) as u32).min(size[1]),
    );
    (ix0 < ix1 && iy0 < iy1).then_some((ix0, iy0, ix1, iy1))
}

/// The pixels a backdrop blur touches. Both renderers take it from [`backdrop_blur_region`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlurRegion {
    /// Pixels `[x0, y0, x1, y1)` the blur is drawn into (the rect plus 1 px of edge ramp, inside the clip).
    pub pixels: [u32; 4],
    /// Pixels `[sx0, sy0, sx1, sy1)` the box blur reads: `pixels` grown by `radius`, inside the target.
    pub window: [u32; 4],
    /// Box half-width in whole pixels (`0..=32`): a pixel averages the window pixels within `radius` of it.
    pub radius: u32,
}

/// Where a backdrop blur of device-px `rect` with `blur_radius` lands in a `size` target under `clip`;
/// The pixels a backdrop effect touches and the window of the target its effect chain reads.
/// `None` when it touches no pixel.
#[must_use]
pub fn backdrop_effect_region(
    rect: [f32; 4],
    reach_px: f32,
    size: [u32; 2],
    clip: Option<Rect>,
) -> Option<BlurRegion> {
    let [rx, ry, rw, rh] = rect;
    if !all_finite(&[rx, ry, rw, rh, reach_px]) || rw <= 0.0 || rh <= 0.0 {
        return None;
    }
    let (x0, y0, x1, y1) = clipped_pixel_bounds(
        size,
        clip,
        [rx - 1.0, ry - 1.0, rx + rw + 1.0, ry + rh + 1.0],
    )?;
    let r = reach_px.clamp(0.0, crate::effects::MAX_EFFECT_REACH).ceil() as u32;
    let window = [
        x0.saturating_sub(r),
        y0.saturating_sub(r),
        x1.saturating_add(r).min(size[0]),
        y1.saturating_add(r).min(size[1]),
    ];
    Some(BlurRegion {
        pixels: [x0, y0, x1, y1],
        window,
        radius: r,
    })
}

/// `None` when it touches no pixel.
#[must_use]
pub fn backdrop_blur_region(
    rect: [f32; 4],
    blur_radius: f32,
    size: [u32; 2],
    clip: Option<Rect>,
) -> Option<BlurRegion> {
    backdrop_effect_region(rect, crate::effects::blur_reach_px(blur_radius), size, clip)
}

fn clamp_radii(radii: [f32; 4], max_r: f32) -> [f32; 4] {
    radii.map(|v| {
        if v.is_finite() {
            v.clamp(0.0, max_r)
        } else {
            0.0
        }
    })
}

/// A non-rectangular device-pixel clip mask evaluated identically on CPU and GPU.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipMask {
    /// Rounded or squircle box `[rx, ry, rw, rh]` with clamped per-corner `radii` and superellipse `squircle_n`.
    Rounded {
        rect: [f32; 4],
        radii: [f32; 4],
        squircle_n: f32,
    },
    /// Exact-area coverage of a closed path; see [`ClipMask::path`].
    Path(crate::fill::PathMask),
}

impl ClipMask {
    /// Draws the mask of a flattened path (`[ax, ay, bx, by]` edges, see [`crate::fill::path_edges`]) for a
    /// framebuffer of `size` pixels. It holds only what lies in `clip`, so nothing outside `clip` may use it.
    #[must_use]
    pub fn path(
        edges: &[[f32; 4]],
        rule: morf_geometry::vector::FillRule,
        size: [u32; 2],
        clip: Option<Rect>,
    ) -> Self {
        Self::Path(crate::fill::PathMask::new(edges, rule, size, clip))
    }

    /// Creates a rounded/squircle clip mask with clamped corner radii and exponent matching `quad.frag`.
    #[must_use]
    pub fn rounded(rect: [f32; 4], radii: [f32; 4], squircle_n: f32) -> Self {
        let max_r = rect[2].max(0.0).min(rect[3].max(0.0)) * 0.5;
        let rads = clamp_radii(radii, max_r);
        let n = if squircle_n.is_finite() {
            squircle_n.clamp(2.0, 8.0)
        } else {
            2.0
        };
        Self::Rounded {
            rect,
            radii: rads,
            squircle_n: n,
        }
    }
}

/// Snaps a device-pixel mask bounds `[rx, ry, rw, rh]` outward to whole pixels so fractional AA fringes
/// are never dropped by the hard pixel-center bounding-rect pre-test (identical on CPU and GPU).
#[inline]
#[must_use]
pub fn mask_clip_rect([x, y, w, h]: [f32; 4]) -> Rect {
    if !all_finite(&[x, y, w, h]) || w <= 0.0 || h <= 0.0 {
        return Rect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        };
    }
    let (x0, y0) = (x.floor(), y.floor());
    let (x1, y1) = ((x + w).ceil(), (y + h).ceil());
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0.0),
        h: (y1 - y0).max(0.0),
    }
}

/// Evaluates the product of every active non-rectangular [`ClipMask`] at pixel `(px, py)` (centre `(px + 0.5, py + 0.5)`).
#[inline]
#[must_use]
pub fn eval_clip_masks(masks: &[ClipMask], px: usize, py: usize) -> f32 {
    if masks.is_empty() {
        return 1.0;
    }
    let (lx, ly) = (px as f32, py as f32);
    let (px_c, py_c) = (lx + 0.5, ly + 0.5);
    let mut cov = 1.0f32;
    for m in masks {
        let c = match m {
            ClipMask::Rounded {
                rect: [rx, ry, rw, rh],
                radii,
                squircle_n,
            } => {
                if *rw <= 0.0 || *rh <= 0.0 {
                    return 0.0;
                }
                let (hx, hy) = (*rw * 0.5, *rh * 0.5);
                aa_coverage(sd_rounded_box_ex(
                    px_c - (*rx + hx),
                    py_c - (*ry + hy),
                    hx,
                    hy,
                    *radii,
                    *squircle_n,
                ))
            }
            ClipMask::Path(mask) => mask.at(px, py),
        };
        cov *= c;
        if cov <= 0.0 {
            return 0.0;
        }
    }
    cov
}

#[derive(Debug, Clone, PartialEq)]
struct LayerFrame {
    origin: [u32; 2],
    extent: [u32; 2],
    bounds: [f32; 4],
    opacity: f32,
    blend: BlendMode,
    mask: Option<Paint>,
    saved_patch: Vec<[f32; 4]>,
    saved_clip: Option<Rect>,
    saved_masks: Vec<ClipMask>,
}

/// Premultiplied linear-light `RgbaF32` framebuffer matching the `Rgba16Float` GPU pipeline.
#[derive(Debug, Clone)]
pub struct LinearFramebuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 4]>,
    pub clip_rect: Option<Rect>,
    clip_masks: Vec<ClipMask>,
    layers: Vec<LayerFrame>,
    pub blend_mode: BlendMode,
    stroke_cov: Vec<f32>,
    stroke_pieces: Vec<crate::path::StrokePiece>,
    polyline_pts: Vec<(Point, f32)>,
    effect_scratch: Vec<[f32; 4]>,
    patch_pool: Vec<Vec<[f32; 4]>>,
    fill_scratch: crate::fill::PathFillScratch,
}

impl PartialEq for LinearFramebuffer {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.pixels == other.pixels
            && self.clip_rect == other.clip_rect
            && self.clip_masks == other.clip_masks
            && self.layers == other.layers
            && self.blend_mode == other.blend_mode
    }
}

fn parallel_rows<F>(
    pixels: &mut [[f32; 4]],
    w: usize,
    h: usize,
    y0: usize,
    y1: usize,
    span_w: usize,
    f: F,
) where
    F: Fn(usize, &mut [[f32; 4]]) + Sync,
{
    let (y0, y1) = (y0.min(h), y1.min(h));
    if w == 0 || span_w == 0 || y0 >= y1 {
        return;
    }
    let (_rows, slice) = (y1 - y0, &mut pixels[y0 * w..y1 * w]);
    #[cfg(not(target_arch = "wasm32"))]
    if _rows.saturating_mul(span_w.min(w)) >= PARALLEL_PIXEL_THRESHOLD {
        let threads = crate::pool::thread_count().min(_rows);
        if threads > 1 {
            let band_rows = _rows.div_ceil(threads);
            crate::pool::parallel_chunks_mut(slice, band_rows * w, |band_idx, band| {
                let start_y = y0 + band_idx * band_rows;
                for (dy, row) in band.chunks_exact_mut(w).enumerate() {
                    f(start_y + dy, row);
                }
            });
            return;
        }
    }
    for (dy, row) in slice.chunks_exact_mut(w).enumerate() {
        f(y0 + dy, row);
    }
}

impl LinearFramebuffer {
    /// Upper byte cap above which oversized framebuffer capacity is trimmed when shrinking to less
    /// than half the allocated buffer, avoiding both per-drag reallocation and unbounded retention.
    pub const MAX_RETAINED_BYTES: usize = 32 * 1024 * 1024;

    /// Allocates a transparent black premultiplied linear-light framebuffer.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![[0.0; 4]; (width as usize).saturating_mul(height as usize)],
            clip_rect: None,
            clip_masks: Vec::new(),
            layers: Vec::new(),
            blend_mode: BlendMode::SrcOver,
            stroke_cov: Vec::new(),
            stroke_pieces: Vec::new(),
            polyline_pts: Vec::new(),
            effect_scratch: Vec::new(),
            patch_pool: Vec::new(),
            fill_scratch: crate::fill::PathFillScratch::default(),
        }
    }

    /// Heap capacity currently allocated for the linear pixel buffer in bytes.
    #[inline]
    #[must_use]
    pub fn capacity_bytes(&self) -> usize {
        self.pixels
            .capacity()
            .saturating_mul(std::mem::size_of::<[f32; 4]>())
    }

    /// Total heap capacity currently held by layer patch pool and effect scratch buffers in bytes.
    #[inline]
    #[must_use]
    pub fn scratch_capacity_bytes(&self) -> usize {
        let elem_bytes = std::mem::size_of::<[f32; 4]>();
        let pool_elems: usize = self.patch_pool.iter().map(Vec::capacity).sum();
        self.effect_scratch
            .capacity()
            .saturating_add(pool_elems)
            .saturating_mul(elem_bytes)
    }

    #[inline]
    fn trim_retained_vec(buf: &mut Vec<[f32; 4]>, needed_len: usize) {
        let elem_bytes = std::mem::size_of::<[f32; 4]>();
        let needed_bytes = needed_len.saturating_mul(elem_bytes);
        let cap_bytes = buf.capacity().saturating_mul(elem_bytes);
        if cap_bytes > needed_bytes.saturating_mul(2) && cap_bytes > Self::MAX_RETAINED_BYTES {
            buf.shrink_to(needed_len);
        }
    }

    fn trim_patch_pool(&mut self, needed_len: usize) {
        let elem_bytes = std::mem::size_of::<[f32; 4]>();
        let needed_bytes = needed_len.saturating_mul(elem_bytes);
        for patch in &mut self.patch_pool {
            Self::trim_retained_vec(patch, needed_len);
        }
        let mut total_bytes: usize = self
            .patch_pool
            .iter()
            .map(|p| p.capacity().saturating_mul(elem_bytes))
            .sum();
        while self.patch_pool.len() > 1
            && total_bytes > needed_bytes.saturating_mul(2)
            && total_bytes > Self::MAX_RETAINED_BYTES
        {
            if let Some(dropped) = self.patch_pool.pop() {
                total_bytes =
                    total_bytes.saturating_sub(dropped.capacity().saturating_mul(elem_bytes));
            }
        }
    }

    /// Releases the backing linear pixel buffer and temporary layer/scratch allocations.
    pub fn release(&mut self) {
        self.width = 0;
        self.height = 0;
        self.pixels = Vec::new();
        self.clip_rect = None;
        self.clip_masks.clear();
        self.clip_masks.shrink_to_fit();
        self.layers.clear();
        self.layers.shrink_to_fit();
        self.blend_mode = BlendMode::SrcOver;
        self.effect_scratch = Vec::new();
        self.patch_pool = Vec::new();
    }

    /// Resizes the framebuffer in place, clearing pixels to transparent black while reusing
    /// existing capacity and scratch buffers (shrinking only when capacity exceeds both `2×`
    /// needed bytes and [`Self::MAX_RETAINED_BYTES`]).
    pub fn resize(&mut self, width: u32, height: u32) {
        let len = (width as usize).saturating_mul(height as usize);
        self.pixels.clear();
        self.pixels.resize(len, [0.0; 4]);
        Self::trim_retained_vec(&mut self.pixels, len);
        self.effect_scratch.clear();
        Self::trim_retained_vec(&mut self.effect_scratch, len);
        for patch in &mut self.patch_pool {
            patch.clear();
        }
        self.trim_patch_pool(len);
        (self.width, self.height) = (width, height);
        self.clip_rect = None;
        self.clip_masks.clear();
        self.layers.clear();
        self.blend_mode = BlendMode::SrcOver;
    }

    fn copy_patch_into(&self, x0: usize, y0: usize, w: usize, h: usize, out: &mut Vec<[f32; 4]>) {
        let fb_w = self.width as usize;
        out.clear();
        out.reserve(w * h);
        for dy in 0..h {
            let row = (y0 + dy) * fb_w + x0;
            out.extend_from_slice(&self.pixels[row..row + w]);
        }
    }

    pub fn push_layer(
        &mut self,
        rect: [u32; 4],
        bounds: [f32; 4],
        opacity: f32,
        blend: BlendMode,
        mask: Option<Paint>,
    ) {
        let (lx, ly) = (rect[0].min(self.width), rect[1].min(self.height));
        let (lw, lh) = (rect[2].min(self.width - lx), rect[3].min(self.height - ly));
        let mut saved_patch = self.patch_pool.pop().unwrap_or_default();
        self.copy_patch_into(
            lx as usize,
            ly as usize,
            lw as usize,
            lh as usize,
            &mut saved_patch,
        );
        Self::trim_retained_vec(&mut saved_patch, (lw as usize).saturating_mul(lh as usize));
        let fb_w = self.width as usize;
        for dy in 0..lh as usize {
            let row = (ly as usize + dy) * fb_w + lx as usize;
            self.pixels[row..row + lw as usize].fill([0.0; 4]);
        }
        let (saved_clip, saved_masks) = (self.clip_rect, std::mem::take(&mut self.clip_masks));
        self.clip_rect = Some(Rect {
            x: lx as f32,
            y: ly as f32,
            w: lw as f32,
            h: lh as f32,
        });
        self.layers.push(LayerFrame {
            origin: [lx, ly],
            extent: [lw, lh],
            bounds,
            opacity: opacity.clamp(0.0, 1.0),
            blend,
            mask,
            saved_patch,
            saved_clip,
            saved_masks,
        });
    }

    pub fn pop_layer(&mut self, ops: &[crate::effects::EffectOp]) {
        let Some(frame) = self.layers.pop() else {
            return;
        };
        let ([lx, ly], [lw, lh]) = (frame.origin, frame.extent);
        (self.clip_rect, self.clip_masks) = (frame.saved_clip, frame.saved_masks);
        if lw == 0 || lh == 0 {
            let mut saved_patch = frame.saved_patch;
            saved_patch.clear();
            Self::trim_retained_vec(&mut saved_patch, 0);
            self.patch_pool.push(saved_patch);
            self.trim_patch_pool((self.width as usize).saturating_mul(self.height as usize));
            return;
        }
        let patch_len = (lw as usize).saturating_mul(lh as usize);
        let mut layer_buf = std::mem::take(&mut self.effect_scratch);
        self.copy_patch_into(
            lx as usize,
            ly as usize,
            lw as usize,
            lh as usize,
            &mut layer_buf,
        );
        Self::trim_retained_vec(&mut layer_buf, patch_len);
        let fb_w = self.width as usize;
        for dy in 0..lh as usize {
            let (row, src_row) = ((ly as usize + dy) * fb_w + lx as usize, dy * lw as usize);
            self.pixels[row..row + lw as usize]
                .copy_from_slice(&frame.saved_patch[src_row..src_row + lw as usize]);
        }
        let mut saved_patch = frame.saved_patch;
        saved_patch.clear();
        Self::trim_retained_vec(&mut saved_patch, patch_len);
        self.patch_pool.push(saved_patch);
        self.trim_patch_pool((self.width as usize).saturating_mul(self.height as usize));
        let (steps, tail) = crate::effects::fold_effects(ops);
        crate::effects::run_effect_chain(&mut layer_buf, lw, lh, &steps, false);
        let (has_tail, [bx, by, bw, bh]) = (!tail.is_identity(), frame.bounds);
        for dy in 0..lh as usize {
            let (py, py_c) = (ly as usize + dy, (ly as usize + dy) as f32 + 0.5);
            if self
                .clip_rect
                .is_some_and(|c| py_c < c.y || py_c >= c.y + c.h)
            {
                continue;
            }
            for dx in 0..lw as usize {
                let (px, px_c) = (lx as usize + dx, (lx as usize + dx) as f32 + 0.5);
                if self
                    .clip_rect
                    .is_some_and(|c| px_c < c.x || px_c >= c.x + c.w)
                {
                    continue;
                }
                let cm = eval_clip_masks(&self.clip_masks, px, py);
                if cm <= 0.0 {
                    continue;
                }
                let mut src = layer_buf[dy * lw as usize + dx];
                if has_tail {
                    src = tail.apply_premul(src);
                }
                let mut gain = frame.opacity * cm;
                if let Some(mask) = &frame.mask {
                    gain *= if px_c >= bx && px_c < bx + bw && py_c >= by && py_c < by + bh {
                        sample_paint(mask, px_c, py_c)[3].clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                }
                if gain < 1.0 {
                    src = scale_rgba(src, gain);
                }
                let dst = &mut self.pixels[py * fb_w + px];
                *dst = blend_premul(src, *dst, frame.blend);
            }
        }
        layer_buf.clear();
        Self::trim_retained_vec(
            &mut layer_buf,
            (self.width as usize).saturating_mul(self.height as usize),
        );
        self.effect_scratch = layer_buf;
    }

    /// Sets or clears the active scissor/clip rectangle for SDF, shadow, and weld passes.
    #[inline]
    pub fn set_clip_rect(&mut self, clip: Option<Rect>) {
        self.clip_rect = clip;
    }
    /// Sets the active blend mode for subsequent quad, shader, and image composites.
    #[inline]
    pub fn set_blend_mode(&mut self, mode: BlendMode) {
        self.blend_mode = mode;
    }

    /// Pushes a non-rectangular clip mask onto the active clip chain.
    #[inline]
    pub fn push_clip_mask(&mut self, mask: ClipMask) {
        self.clip_masks.push(mask);
    }

    /// Pops the most recently pushed non-rectangular clip mask.
    #[inline]
    pub fn pop_clip_mask(&mut self) {
        self.clip_masks.pop();
    }

    /// Clears all active non-rectangular clip masks.
    #[inline]
    pub fn clear_clip_masks(&mut self) {
        self.clip_masks.clear();
    }

    /// Active non-rectangular clip masks in nesting order.
    #[inline]
    #[must_use]
    pub fn clip_masks(&self) -> &[ClipMask] {
        &self.clip_masks
    }

    #[inline]
    fn clipped_pixel_bounds(
        &self,
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
    ) -> Option<(u32, u32, u32, u32)> {
        clipped_pixel_bounds(
            [self.width, self.height],
            self.clip_rect,
            [min_x, min_y, max_x, max_y],
        )
    }

    #[inline]
    fn clipped_center_bounds(
        &self,
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
    ) -> Option<(usize, usize, usize, usize)> {
        let (x0, y0, x1, y1) = self.clipped_pixel_bounds(min_x, min_y, max_x, max_y)?;
        let (mut ux0, mut uy0, mut ux1, mut uy1) =
            (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
        if let Some(c) = self.clip_rect {
            ux0 = ux0.max((c.x - 0.5).ceil().clamp(0.0, self.width as f32) as usize);
            ux1 = ux1.min((c.x + c.w - 0.5).ceil().clamp(0.0, self.width as f32) as usize);
            uy0 = uy0.max((c.y - 0.5).ceil().clamp(0.0, self.height as f32) as usize);
            uy1 = uy1.min((c.y + c.h - 0.5).ceil().clamp(0.0, self.height as f32) as usize);
        }
        (ux0 < ux1 && uy0 < uy1).then_some((ux0, uy0, ux1, uy1))
    }

    /// Fills the entire framebuffer in parallel with a straight linear-light `LinearRgba` color.
    pub fn clear_parallel(&mut self, color: LinearRgba) {
        self.clear(color.to_array());
    }

    /// Fills a pixel rectangle `rect = [x, y, w, h]` in parallel with a straight linear-light `LinearRgba` color.
    pub fn clear_rect_parallel(&mut self, rect: [u32; 4], color: LinearRgba) {
        let (x0, y0) = (
            rect[0].min(self.width) as usize,
            rect[1].min(self.height) as usize,
        );
        let (x1, y1) = (
            rect[0].saturating_add(rect[2]).min(self.width) as usize,
            rect[1].saturating_add(rect[3]).min(self.height) as usize,
        );
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let pm = premultiply(color.to_array());
        parallel_rows(
            &mut self.pixels,
            self.width as usize,
            self.height as usize,
            y0,
            y1,
            x1 - x0,
            |_y, row| row[x0..x1].fill(pm),
        );
    }

    /// Copies pixel rectangle `rect = [x, y, w, h]` from `src` into `self` using row-slice `copy_from_slice`.
    pub fn blit_rect_from(&mut self, src: &Self, rect: [u32; 4]) {
        let (max_w, max_h) = (self.width.min(src.width), self.height.min(src.height));
        let (x0, y0) = (rect[0].min(max_w) as usize, rect[1].min(max_h) as usize);
        let (x1, y1) = (
            rect[0].saturating_add(rect[2]).min(max_w) as usize,
            rect[1].saturating_add(rect[3]).min(max_h) as usize,
        );
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let (dst_stride, src_stride, len) = (self.width as usize, src.width as usize, x1 - x0);
        for y in y0..y1 {
            let (d0, s0) = (y * dst_stride + x0, y * src_stride + x0);
            self.pixels[d0..d0 + len].copy_from_slice(&src.pixels[s0..s0 + len]);
        }
    }

    /// Fills the entire framebuffer with a straight linear-light RGBA color.
    pub fn clear(&mut self, rgba: [f32; 4]) {
        let pm = premultiply(rgba);
        parallel_rows(
            &mut self.pixels,
            self.width as usize,
            self.height as usize,
            0,
            self.height as usize,
            self.width as usize,
            |_y, row| row.fill(pm),
        );
    }

    /// Reads the premultiplied linear-light pixel at `(x, y)`, or transparent black if out of bounds.
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> [f32; 4] {
        if x >= self.width || y >= self.height {
            [0.0; 4]
        } else {
            self.pixels[(y as usize) * (self.width as usize) + (x as usize)]
        }
    }

    /// Blends a premultiplied linear-light pixel using Porter-Duff `SrcOver`:
    /// `out = src + dst * (1.0 - src.a)`.
    #[inline]
    pub fn blend_pixel(&mut self, x: u32, y: u32, src_premul: [f32; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        self.pixels[idx] = src_over(src_premul, self.pixels[idx]);
    }

    /// Composites a uniform-radius rounded SDF quad (`rect = [x, y, w, h]`) with smooth 1px
    /// anti-aliasing and an optional inset border in linear light.
    pub fn composite_sdf_quad(
        &mut self,
        rect: [f32; 4],
        radius: f32,
        fill_linear: [f32; 4],
        border_linear: [f32; 4],
        border_w: f32,
    ) {
        let fill = LinearRgba::new(
            fill_linear[0],
            fill_linear[1],
            fill_linear[2],
            fill_linear[3],
        );
        let border = (border_w > 0.0 && border_linear[3] > 0.0).then_some((
            LinearRgba::new(
                border_linear[0],
                border_linear[1],
                border_linear[2],
                border_linear[3],
            ),
            border_w,
        ));
        self.composite_sdf_quad_ex(rect, [radius; 4], 2.0, fill, border);
    }

    /// Composites a per-corner rounded or superellipse/squircle (`squircle_n >= 2.0`) SDF quad
    /// with crisp 1px analytical anti-aliasing and an optional inset border in linear light.
    pub fn composite_sdf_quad_ex(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        squircle_n: f32,
        fill: LinearRgba,
        border: Option<(LinearRgba, f32)>,
    ) {
        self.composite_sdf_quad_blend(rect, radii, squircle_n, fill, border, self.blend_mode);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn composite_sdf_quad_blend(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        squircle_n: f32,
        fill: LinearRgba,
        border: Option<(LinearRgba, f32)>,
        blend: BlendMode,
    ) {
        if !fill.a.is_finite() {
            return;
        }
        let b = border.and_then(|(c, w)| {
            (w.is_finite() && w > 0.0 && c.a.is_finite() && c.a > 0.0).then(|| Border {
                paint: Paint::Solid(c.to_array()),
                width: w,
                align: BorderAlign::Inside,
            })
        });
        self.composite_sdf_quad_paint_blend(
            rect,
            radii,
            squircle_n,
            &Paint::Solid(fill.to_array()),
            b.as_ref(),
            blend,
        );
    }

    /// Composites a custom fill: `cpu(input, params)` at every pixel centre of `rect` (plus the 1 px AA margin),
    /// times the analytic coverage, using [`Self::blend_mode`]. Extended shaders use per-corner `radii` and
    /// `pointer`/`hovered`; compact shaders quantize uniform `radii[0]` via [`crate::shader_radius`].
    #[allow(clippy::too_many_arguments)]
    pub fn composite_shader(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        extended: bool,
        cpu: crate::ShaderFn,
        params: &[f32],
        time: f32,
        scale: f32,
        pointer: [f32; 2],
        hovered: f32,
        res: crate::ShaderResources<'_>,
    ) {
        let [rx, ry, rw, rh] = rect;
        if !all_finite(&[rx, ry, rw, rh]) || rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let ((hx, hy), (cx, cy)) = ((rw * 0.5, rh * 0.5), (rx + rw * 0.5, ry + rh * 0.5));
        let hmin = hx.min(hy);
        let rads = if extended {
            radii.map(|v| {
                if v.is_finite() {
                    v.clamp(0.0, hmin)
                } else {
                    0.0
                }
            })
        } else {
            [crate::shader_radius(radii[0]).min(hmin); 4]
        };
        let (ptr, hov) = if extended {
            (pointer, hovered)
        } else {
            ([0.0, 0.0], 0.0)
        };
        let blend = self.blend_mode;
        let Some((x0, y0, x1, y1)) =
            self.clipped_center_bounds(rx - 1.0, ry - 1.0, rx + rw + 1.0, ry + rh + 1.0)
        else {
            return;
        };
        let masks = self.clip_masks.as_slice();
        parallel_rows(
            &mut self.pixels,
            self.width as usize,
            self.height as usize,
            y0,
            y1,
            x1 - x0,
            |py, row| {
                let ly = py as f32 + 0.5 - cy;
                for (px, dst) in (x0..x1).zip(&mut row[x0..x1]) {
                    let cm = eval_clip_masks(masks, px, py);
                    if cm <= 0.0 {
                        continue;
                    }
                    let lx = px as f32 + 0.5 - cx;
                    let r = if ly >= 0.0 {
                        if lx >= 0.0 { rads[2] } else { rads[3] }
                    } else if lx >= 0.0 {
                        rads[1]
                    } else {
                        rads[0]
                    };
                    let (sdf, local) = (sd_rounded_box(lx, ly, hx, hy, r), [lx + hx, ly + hy]);
                    let coverage = aa_coverage(sdf);
                    let input = crate::ShaderInput {
                        local,
                        size: [rw, rh],
                        uv: [local[0] / rw, local[1] / rh],
                        sdf,
                        coverage,
                        time,
                        scale,
                        pointer: ptr,
                        hovered: hov,
                        radii: rads,
                        data: res.data,
                        data_size: res.data_size,
                        image: res.image,
                        image_size: res.image_size,
                        ramp: res.ramp,
                    };
                    *dst =
                        blend_premul(scale_rgba(cpu(&input, params), coverage * cm), *dst, blend);
                }
            },
        );
    }

    /// Parallel SDF quad compositor supporting `Paint::Gradient` and `Paint::Solid`.
    pub fn composite_sdf_quad_paint(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        squircle_n: f32,
        paint: &Paint,
        border: Option<&Border>,
    ) {
        self.composite_sdf_quad_paint_blend(
            rect,
            radii,
            squircle_n,
            paint,
            border,
            self.blend_mode,
        );
    }

    fn composite_sdf_quad_paint_blend(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        squircle_n: f32,
        paint: &Paint,
        border: Option<&Border>,
        blend: BlendMode,
    ) {
        let [rx, ry, rw, rh] = rect;
        if !all_finite(&[rx, ry, rw, rh]) || rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let ((hx, hy), (cx, cy)) = ((rw * 0.5, rh * 0.5), (rx + rw * 0.5, ry + rh * 0.5));
        let (rads, n) = (
            clamp_radii(radii, hx.min(hy)),
            if squircle_n.is_finite() {
                squircle_n.clamp(2.0, 8.0)
            } else {
                2.0
            },
        );
        let active_border = border.filter(|b| b.width.is_finite() && b.width > 0.0);
        let (inset, outset) = active_border.map_or((0.0, 0.0), |b| b.align.extents(b.width));
        let Some((ux0, uy0, ux1, uy1)) = self.clipped_center_bounds(
            rx - outset - 1.0,
            ry - outset - 1.0,
            rx + rw + outset + 1.0,
            ry + rh + outset + 1.0,
        ) else {
            return;
        };
        let margin = rads.into_iter().fold(0.0f32, f32::max) + inset + 1.0;
        let (in_x0, in_y0) = (
            ((rx + margin).ceil().max(0.0) as usize).clamp(ux0, ux1),
            ((ry + margin).ceil().max(0.0) as usize).clamp(uy0, uy1),
        );
        let (in_x1, in_y1) = (
            ((rx + rw - margin).floor().max(0.0) as usize).clamp(in_x0, ux1),
            ((ry + rh - margin).floor().max(0.0) as usize).clamp(in_y0, uy1),
        );
        let lin_lut =
            if let Paint::Gradient(morf_geometry::vector::Gradient::Linear { start, end, stops }) =
                paint
            {
                let (dx, dy) = (end.x - start.x, end.y - start.y);
                let len_sq = dx * dx + dy * dy;
                let inv = if len_sq <= 1e-12 { 0.0 } else { 1.0 / len_sq };
                let lut = core::array::from_fn::<_, 256, _>(|i| {
                    premultiply(morf_geometry::vector::Gradient::sample_stops(
                        stops,
                        i as f32 / 255.0,
                    ))
                });
                Some((start.x, start.y, dx * inv, dy * inv, len_sq > 1e-12, lut))
            } else {
                None
            };
        let solid_pm = match paint {
            Paint::Solid(c) => Some(premultiply(*c)),
            Paint::Gradient(_) => None,
        };
        let masks = self.clip_masks.as_slice();
        let eval_fill = |px_c: f32, py_c: f32| {
            if let Some(sp) = solid_pm {
                sp
            } else if let Some((sx, sy, ix, iy, active, ref lut)) = lin_lut {
                let t = if active {
                    ((px_c - sx) * ix + (py_c - sy) * iy).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                lut[(t * 255.0 + 0.5) as usize]
            } else {
                premultiply(sample_paint(paint, px_c, py_c))
            }
        };
        let paint_edge =
            |x_start: usize, x_end: usize, row: &mut [[f32; 4]], py: usize, py_c: f32| {
                for (px, dst) in (x_start..x_end).zip(&mut row[x_start..x_end]) {
                    let cm = eval_clip_masks(masks, px, py);
                    if cm <= 0.0 {
                        continue;
                    }
                    let px_c = px as f32 + 0.5;
                    let sd = sd_rounded_box_ex(px_c - cx, py_c - cy, hx, hy, rads, n);
                    let outer_cov = aa_coverage(sd - outset);
                    if outer_cov <= 0.0 && blend.zero_is_noop() {
                        continue;
                    }
                    let fill_pm = eval_fill(px_c, py_c);
                    let src = if let Some(b) = active_border {
                        sdf_border_blend(
                            sd,
                            fill_pm,
                            premultiply(sample_paint(&b.paint, px_c, py_c)),
                            inset,
                            outset,
                        )
                    } else {
                        scale_rgba(fill_pm, outer_cov)
                    };
                    *dst = blend_premul(
                        if cm < 1.0 { scale_rgba(src, cm) } else { src },
                        *dst,
                        blend,
                    );
                }
            };
        parallel_rows(
            &mut self.pixels,
            self.width as usize,
            self.height as usize,
            uy0,
            uy1,
            ux1 - ux0,
            |py, row| {
                let py_c = py as f32 + 0.5;
                if masks.is_empty() && py >= in_y0 && py < in_y1 && in_x0 < in_x1 {
                    paint_edge(ux0, in_x0, row, py, py_c);
                    if let Some(sp) = solid_pm {
                        if blend == BlendMode::Opaque
                            || (blend == BlendMode::SrcOver && sp[3] >= 0.999_99)
                        {
                            row[in_x0..in_x1].fill(sp);
                        } else if sp[3] > 0.0 || !blend.zero_is_noop() {
                            for dst in &mut row[in_x0..in_x1] {
                                *dst = blend_premul(sp, *dst, blend);
                            }
                        }
                    } else {
                        for (px, dst) in (in_x0..in_x1).zip(&mut row[in_x0..in_x1]) {
                            let src = eval_fill(px as f32 + 0.5, py_c);
                            *dst = if blend == BlendMode::SrcOver && src[3] >= 0.999_99 {
                                src
                            } else {
                                blend_premul(src, *dst, blend)
                            };
                        }
                    }
                    paint_edge(in_x1, ux1, row, py, py_c);
                } else {
                    paint_edge(ux0, ux1, row, py, py_c);
                }
            },
        );
    }

    /// Computes a fast separable 2-pass box blur over the clipped `rect` region (radius clamped
    /// to `<= 32 px`) and composites `tint` over the blurred backdrop inside the rounded-rect SDF.
    /// Captures the underlying framebuffer window, executes an [`crate::effects::EffectOp`] chain with mirror
    /// edge clamping (Visage Gaussian pyramid, colour matrix, custom backdrop shaders), and composites it over
    /// `rect` with rounded-rect coverage and `tint`.
    pub fn composite_backdrop_effect(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        ops: &[crate::effects::EffectOp],
        reach_px: f32,
        tint: LinearRgba,
    ) {
        let [rx, ry, rw, rh] = rect;
        if !all_finite(&[tint.r, tint.g, tint.b, tint.a]) {
            return;
        }
        let Some(BlurRegion {
            pixels: [x0, y0, x1, y1],
            window: [sx0, sy0, sx1, sy1],
            ..
        }) = backdrop_effect_region(rect, reach_px, [self.width, self.height], self.clip_rect)
        else {
            return;
        };
        let (fb_w, bw, bh) = (
            self.width as usize,
            (sx1 - sx0) as usize,
            (sy1 - sy0) as usize,
        );
        let mut buf = std::mem::take(&mut self.effect_scratch);
        self.copy_patch_into(sx0 as usize, sy0 as usize, bw, bh, &mut buf);
        let (steps, tail) = crate::effects::fold_effects(ops);
        crate::effects::run_effect_chain(&mut buf, bw as u32, bh as u32, &steps, true);
        let (has_tail, (hx, hy), (cx, cy)) = (
            !tail.is_identity(),
            (rw * 0.5, rh * 0.5),
            (rx + rw * 0.5, ry + rh * 0.5),
        );
        let (rads, tint_pm) = (clamp_radii(radii, hx.min(hy)), premultiply(tint.to_array()));
        for py in y0 as usize..y1 as usize {
            let py_c = py as f32 + 0.5;
            if self
                .clip_rect
                .is_some_and(|c| py_c < c.y || py_c >= c.y + c.h)
            {
                continue;
            }
            let dy = py - sy0 as usize;
            for px in x0 as usize..x1 as usize {
                let px_c = px as f32 + 0.5;
                if self
                    .clip_rect
                    .is_some_and(|c| px_c < c.x || px_c >= c.x + c.w)
                {
                    continue;
                }
                let cov = aa_coverage(sd_rounded_box_ex(px_c - cx, py_c - cy, hx, hy, rads, 2.0))
                    * eval_clip_masks(&self.clip_masks, px, py);
                if cov <= 0.0 {
                    continue;
                }
                let mut sample = buf[dy * bw + (px - sx0 as usize)];
                if has_tail {
                    sample = tail.apply_premul(sample);
                }
                let dst = &mut self.pixels[py * fb_w + px];
                *dst = lerp_rgba(*dst, src_over(tint_pm, sample), cov);
            }
        }
        self.effect_scratch = buf;
    }

    pub fn composite_backdrop_blur(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        blur_radius: f32,
        tint: LinearRgba,
    ) {
        let op = [crate::effects::EffectOp::Blur {
            radius: blur_radius,
        }];
        let ops = if blur_radius > 0.0 { &op[..] } else { &[] };
        self.composite_backdrop_effect(
            rect,
            radii,
            ops,
            crate::effects::blur_reach_px(blur_radius),
            tint,
        );
    }

    /// Composites an image over `rect` with [`ImageStyle`] (nearest/bilinear filtering, linear-RGBA tint,
    /// `Fit`, per-corner rounded crop, and optional 9-slice). Matches `quad.frag` kind 9.
    pub fn composite_image_ex(
        &mut self,
        [rx, ry, rw, rh]: [f32; 4],
        [cols, rows]: [u32; 2],
        style: &ImageStyle,
        mut texel: impl FnMut(u32, u32) -> [f32; 4],
    ) {
        if cols == 0 || rows == 0 || !all_finite(&[rx, ry, rw, rh]) || !(rw > 0.0 && rh > 0.0) {
            return;
        }
        let [dx, dy, dw, dh] =
            fit_rect([rx, ry, rw, rh], [cols, rows], style.fit, style.texel_scale);
        let (vx0, vy0, vx1, vy1) = (
            rx.max(dx),
            ry.max(dy),
            (rx + rw).min(dx + dw),
            (ry + rh).min(dy + dh),
        );
        if !(dw > 0.0 && dh > 0.0 && vx1 > vx0 && vy1 > vy0) {
            return;
        }
        let has_radii = style.radii.iter().any(|&r| r.is_finite() && r > 0.0);
        let rads = if has_radii {
            clamp_radii(style.radii, rw.min(rh) * 0.5)
        } else {
            [0.0; 4]
        };
        let ((hx, hy), (rcx, rcy), pad) = (
            (rw * 0.5, rh * 0.5),
            (rx + rw * 0.5, ry + rh * 0.5),
            if has_radii { 1.0 } else { 0.0 },
        );
        let Some((x0, y0, x1, y1)) =
            self.clipped_pixel_bounds(vx0 - pad, vy0 - pad, vx1 + pad, vy1 + pad)
        else {
            return;
        };
        let (slice, tint_pm) = (
            style
                .nine_slice
                .map(|ins| resolve_nine_slice(ins, [cols, rows], [dw, dh], style.texel_scale)),
            premultiply(style.tint),
        );
        if tint_pm[3] <= 0.0 {
            return;
        }
        let (clip, w, fw, fh, linear) = (
            self.clip_rect,
            self.width as usize,
            cols as f32,
            rows as f32,
            style.filter == ImageFilter::Linear,
        );
        let box_cov = |p: f32, o0: f32, o1: f32| ((p + 1.0).min(o1) - p.max(o0)).clamp(0.0, 1.0);
        for y in y0..y1 {
            let cy = y as f32 + 0.5;
            if clip.is_some_and(|c| cy < c.y || cy >= c.y + c.h) {
                continue;
            }
            let v = match slice {
                Some(([_, _, st, sb], [_, _, dt, db])) => {
                    slice_axis(cy - dy, dh, fh, st, sb, dt, db)
                }
                None => (cy - dy) * fh / dh,
            };
            let ay = if has_radii {
                box_cov(y as f32, dy, dy + dh)
            } else {
                box_cov(y as f32, vy0, vy1)
            };
            for x in x0..x1 {
                let cx = x as f32 + 0.5;
                if clip.is_some_and(|c| cx < c.x || cx >= c.x + c.w) {
                    continue;
                }
                let cov = ay
                    * if has_radii {
                        box_cov(x as f32, dx, dx + dw)
                            * aa_coverage(sd_rounded_box_ex(cx - rcx, cy - rcy, hx, hy, rads, 2.0))
                    } else {
                        box_cov(x as f32, vx0, vx1)
                    };
                if cov <= 0.0 && self.blend_mode.zero_is_noop() {
                    continue;
                }
                let u = match slice {
                    Some(([sl, sr, _, _], [dl, dr, _, _])) => {
                        slice_axis(cx - dx, dw, fw, sl, sr, dl, dr)
                    }
                    None => (cx - dx) * fw / dw,
                };
                let pm = if !linear {
                    premultiply(texel(
                        (u.floor().max(0.0) as u32).min(cols - 1),
                        (v.floor().max(0.0) as u32).min(rows - 1),
                    ))
                } else {
                    let (fx, fy) = (
                        (u - 0.5).clamp(0.0, (cols - 1) as f32),
                        (v - 0.5).clamp(0.0, (rows - 1) as f32),
                    );
                    let ((i0, j0), (tx, ty)) = (
                        (fx.floor() as u32, fy.floor() as u32),
                        (fx - fx.floor(), fy - fy.floor()),
                    );
                    let (i1, j1) = ((i0 + 1).min(cols - 1), (j0 + 1).min(rows - 1));
                    lerp_rgba(
                        lerp_rgba(premultiply(texel(i0, j0)), premultiply(texel(i1, j0)), tx),
                        lerp_rgba(premultiply(texel(i0, j1)), premultiply(texel(i1, j1)), tx),
                        ty,
                    )
                };
                let cov = cov * eval_clip_masks(&self.clip_masks, x as usize, y as usize);
                if cov <= 0.0 {
                    continue;
                }
                let src = core::array::from_fn(|k| pm[k] * tint_pm[k] * cov);
                let dst = &mut self.pixels[y as usize * w + x as usize];
                *dst = blend_premul(src, *dst, self.blend_mode);
            }
        }
    }

    fn composite_clipped_over(
        &mut self,
        [min_x, min_y, max_x, max_y]: [f32; 4],
        mut f: impl FnMut(usize, usize, f32, f32) -> Option<[f32; 4]>,
    ) {
        let Some((x0, y0, x1, y1)) = self.clipped_pixel_bounds(min_x, min_y, max_x, max_y) else {
            return;
        };
        let (clip, w) = (self.clip_rect, self.width as usize);
        for py in y0 as usize..y1 as usize {
            let py_c = py as f32 + 0.5;
            if clip.is_some_and(|c| py_c < c.y || py_c >= c.y + c.h) {
                continue;
            }
            for px in x0 as usize..x1 as usize {
                let px_c = px as f32 + 0.5;
                if clip.is_some_and(|c| px_c < c.x || px_c >= c.x + c.w) {
                    continue;
                }
                let Some(src) = f(px, py, px_c, py_c) else {
                    continue;
                };
                let cm = eval_clip_masks(&self.clip_masks, px, py);
                if cm > 0.0 {
                    let dst = &mut self.pixels[py * w + px];
                    *dst = src_over(if cm < 1.0 { scale_rgba(src, cm) } else { src }, *dst);
                }
            }
        }
    }

    pub fn composite_top_specular(&mut self, rect: [f32; 4], radii: [f32; 4], color: LinearRgba) {
        let [rx, ry, rw, rh] = rect;
        if !all_finite(&[rx, ry, rw, rh, color.a]) || rw <= 0.0 || rh <= 0.0 || color.a <= 0.0 {
            return;
        }
        let ((hx, hy), (cx, cy)) = ((rw * 0.5, rh * 0.5), (rx + rw * 0.5, ry + rh * 0.5));
        let (rads, color_pm) = (
            clamp_radii(radii, hx.min(hy)),
            premultiply(color.to_array()),
        );
        self.composite_clipped_over(
            [rx - 1.0, ry - 1.0, rx + rw + 1.0, cy],
            |_, _, px_c, py_c| {
                if py_c >= cy {
                    return None;
                }
                let sd = sd_rounded_box_ex(px_c - cx, py_c - cy, hx, hy, rads, 2.0);
                let rim = aa_coverage(sd) * (1.0 - aa_coverage(sd + 1.5));
                if rim <= 0.0 {
                    return None;
                }
                let top_limit = (if px_c < cx { rads[0] } else { rads[1] }).max(1.5);
                let t = (((py_c - ry).max(0.0) - 1.5) / (top_limit - 1.5).max(1.0)).clamp(0.0, 1.0);
                let cov = rim * (1.0 - t * t * (3.0 - 2.0 * t));
                (cov > 0.0).then(|| scale_rgba(color_pm, cov))
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn composite_shadow(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        offset: [f32; 2],
        blur_px: f32,
        spread_px: f32,
        color: LinearRgba,
        inset: bool,
    ) {
        if !color.a.is_finite() || color.a <= 0.0 {
            return;
        }
        let Some(g) = crate::ShadowGeom::new(rect, radii, offset, blur_px, spread_px, inset) else {
            return;
        };
        let (color_pm, [bx0, by0, bw, bh], [bcx, bcy, bhx, bhy]) =
            (premultiply(color.to_array()), g.bounds, g.box_ch);
        let (ehx, ehy, ecx, ecy) = (
            rect[2] * 0.5,
            rect[3] * 0.5,
            rect[0] + rect[2] * 0.5,
            rect[1] + rect[3] * 0.5,
        );
        self.composite_clipped_over(
            [bx0 - 1.0, by0 - 1.0, bx0 + bw + 1.0, by0 + bh + 1.0],
            |_, _, px_c, py_c| {
                let cov = if inset {
                    let outer = aa_coverage(sd_rounded_box_ex(
                        px_c - ecx,
                        py_c - ecy,
                        ehx,
                        ehy,
                        g.elem_radii,
                        2.0,
                    ));
                    if outer <= 0.0 {
                        return None;
                    }
                    outer
                        * (1.0
                            - shadow_erf_box(
                                px_c - bcx,
                                py_c - bcy,
                                bhx,
                                bhy,
                                g.box_radii,
                                g.sigma,
                            ))
                } else {
                    shadow_erf_box(px_c - bcx, py_c - bcy, bhx, bhy, g.box_radii, g.sigma)
                };
                (cov > 0.0).then(|| scale_rgba(color_pm, cov))
            },
        );
    }

    pub fn composite_weld_plates(
        &mut self,
        plates: &[([f32; 4], f32)],
        k: f32,
        fill: LinearRgba,
        border: Option<&Border>,
    ) {
        if plates.is_empty() || !k.is_finite() || !fill.a.is_finite() {
            return;
        }
        let mut geom = Vec::with_capacity(plates.len());
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for &([rx, ry, rw, rh], radius) in plates {
            if !all_finite(&[rx, ry, rw, rh, radius]) || rw <= 0.0 || rh <= 0.0 {
                continue;
            }
            let (hx, hy) = (rw * 0.5, rh * 0.5);
            geom.push((rx + hx, ry + hy, hx, hy, radius.clamp(0.0, hx.min(hy))));
            min_x = min_x.min(rx);
            min_y = min_y.min(ry);
            max_x = max_x.max(rx + rw);
            max_y = max_y.max(ry + rh);
        }
        if geom.is_empty() {
            return;
        }
        let (k, fill_pm) = (k.max(0.0), premultiply(fill.to_array()));
        let active_border = border.filter(|b| b.width.is_finite() && b.width > 0.0);
        let (inset, outset) = active_border.map_or((0.0, 0.0), |b| b.align.extents(b.width));
        let expand = k + outset + 2.0;
        self.composite_clipped_over(
            [
                min_x - expand,
                min_y - expand,
                max_x + expand,
                max_y + expand,
            ],
            |_, _, px_c, py_c| {
                let (cx0, cy0, hx0, hy0, r0) = geom[0];
                let mut d = sd_rounded_box(px_c - cx0, py_c - cy0, hx0, hy0, r0);
                for &(cx, cy, hx, hy, r) in &geom[1..] {
                    d = smin_poly(d, sd_rounded_box(px_c - cx, py_c - cy, hx, hy, r), k);
                }
                let outer_cov = aa_coverage(d - outset);
                if outer_cov <= 0.0 {
                    return None;
                }
                Some(if let Some(b) = active_border {
                    sdf_border_blend(
                        d,
                        fill_pm,
                        premultiply(sample_paint(&b.paint, px_c, py_c)),
                        inset,
                        outset,
                    )
                } else {
                    scale_rgba(fill_pm, outer_cov)
                })
            },
        );
    }

    /// Composites an 8-bit antialiased glyph coverage mask directly into linear light.
    pub fn composite_glyph_bitmap(
        &mut self,
        x: i32,
        y: i32,
        gw: usize,
        gh: usize,
        coverage: &[u8],
        ink_linear: [f32; 4],
    ) {
        if let (Ok(w), Ok(h)) = (u32::try_from(gw), u32::try_from(gh)) {
            self.composite_glyph_bitmap_clipped(x, y, w, h, coverage, ink_linear, None);
        }
    }

    /// Composites an 8-bit antialiased glyph coverage mask into linear light while respecting
    /// an optional `clip` rectangle.
    #[allow(clippy::too_many_arguments)]
    pub fn composite_glyph_bitmap_clipped(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        width: u32,
        height: u32,
        coverage: &[u8],
        color_linear: [f32; 4],
        clip: Option<Rect>,
    ) {
        let (gw, gh) = (width as usize, height as usize);
        if gw == 0 || gh == 0 || color_linear[3] <= 0.0 || coverage.len() < gw.saturating_mul(gh) {
            return;
        }
        let b = [
            dst_x as f32,
            dst_y as f32,
            (dst_x.saturating_add(width as i32)) as f32,
            (dst_y.saturating_add(height as i32)) as f32,
        ];
        let Some([x0, y0, x1, y1]) = crate::fill::clipped_span(b, self.width, self.height, clip)
        else {
            return;
        };
        let (ink_pm, fb_stride) = (premultiply(color_linear), self.width as usize);
        for dy in y0..y1 {
            let (cov_row, fb_row) = ((dy as i32 - dst_y) as usize * gw, dy * fb_stride);
            for dx in x0..x1 {
                let alpha = coverage[cov_row + (dx as i32 - dst_x) as usize];
                if alpha == 0 {
                    continue;
                }
                let cm = eval_clip_masks(&self.clip_masks, dx, dy);
                if cm <= 0.0 {
                    continue;
                }
                let idx = fb_row + dx;
                self.pixels[idx] = src_over(
                    scale_rgba(ink_pm, f32::from(alpha) * (1.0 / 255.0) * cm),
                    self.pixels[idx],
                );
            }
        }
    }

    /// Composites a shaped run of `(dst_x, dst_y, width, height, coverage)` glyph bitmaps
    /// in linear light with shared color and optional clip rectangle.
    pub fn composite_glyph_run(
        &mut self,
        glyphs: &[(i32, i32, u32, u32, &[u8])],
        color_linear: [f32; 4],
        clip: Option<Rect>,
    ) {
        if color_linear[3] <= 0.0 {
            return;
        }
        for &(dx, dy, w, h, cov) in glyphs {
            self.composite_glyph_bitmap_clipped(dx, dy, w, h, cov, color_linear, clip);
        }
    }

    /// Composites an exact-area `Path` fill (`NonZero` or `EvenOdd`), matching `quad.frag` kind 7.
    pub fn composite_path_fill(
        &mut self,
        path: &morf_geometry::vector::Path,
        paint: &Paint,
        rule: morf_geometry::vector::FillRule,
        clip: Option<Rect>,
    ) {
        let mut scratch = std::mem::take(&mut self.fill_scratch);
        crate::fill::composite_path_fill_with_scratch(
            &mut self.pixels,
            self.width,
            self.height,
            path,
            paint,
            rule,
            clip,
            &self.clip_masks,
            &mut scratch,
        );
        self.fill_scratch = scratch;
    }

    /// Composites one stroke run (one subpath/dash) by max-coverage union across `pieces` (matches GPU).
    pub fn composite_pieces(
        &mut self,
        pieces: &[crate::path::StrokePiece],
        paint: &Paint,
        clip: Option<Rect>,
    ) {
        let Some(bounds) = pieces
            .iter()
            .map(crate::path::StrokePiece::bounds)
            .reduce(|a, b| {
                [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ]
            })
        else {
            return;
        };
        let Some([x0, y0, x1, y1]) =
            crate::fill::clipped_span(bounds, self.width, self.height, clip)
        else {
            return;
        };
        let (w, h) = (x1 - x0, y1 - y0);
        let mut cov = std::mem::take(&mut self.stroke_cov);
        cov.clear();
        cov.resize(w * h, 0.0);
        for p in pieces {
            let Some([px0, py0, px1, py1]) =
                crate::fill::clipped_span(p.bounds(), self.width, self.height, clip)
            else {
                continue;
            };
            for y in py0.max(y0)..py1.min(y1) {
                let row = &mut cov[(y - y0) * w..];
                for x in px0.max(x0)..px1.min(x1) {
                    let c = &mut row[x - x0];
                    *c = c.max(p.coverage([x as f32 + 0.5, y as f32 + 0.5]));
                }
            }
        }
        let solid = match paint {
            Paint::Solid(c) => Some(premultiply(*c)),
            Paint::Gradient(_) => None,
        };
        let fb_w = self.width as usize;
        for dy in 0..h {
            let y = y0 + dy;
            let cov_row = &cov[dy * w..(dy + 1) * w];
            let fb_row = &mut self.pixels[y * fb_w..y * fb_w + fb_w];
            for (dx, &c) in cov_row.iter().enumerate() {
                if c <= 0.0 {
                    continue;
                }
                let x = x0 + dx;
                let c = c * eval_clip_masks(&self.clip_masks, x, y);
                if c <= 0.0 {
                    continue;
                }
                let pm = solid.unwrap_or_else(|| {
                    premultiply(sample_paint(paint, x as f32 + 0.5, y as f32 + 0.5))
                });
                fb_row[x] = src_over(scale_rgba(pm, c), fb_row[x]);
            }
        }
        self.stroke_cov = cov;
    }

    /// Composites min/max column spans (`Draw::Columns`) with exact vertical pixel coverage.
    pub fn composite_columns(
        &mut self,
        rect: Rect,
        spans: &[[f32; 4]],
        peak: [f32; 4],
        rms: [f32; 4],
        clip: Option<Rect>,
    ) {
        if spans.is_empty() || rect.w <= 0.0 {
            return;
        }
        let Some((xs, ys)) =
            crate::fill::clipped_centre_ranges(rect, self.width, self.height, clip)
        else {
            return;
        };
        let (pk, rm, n) = (premultiply(peak), premultiply(rms), spans.len());
        for x in xs {
            let [lo, hi, rlo, rhi] = spans[(((x as f32 + 0.5 - rect.x) * n as f32 / rect.w)
                .floor()
                .max(0.0) as usize)
                .min(n - 1)];
            for y in ys.clone() {
                let (t, b) = (y as f32, y as f32 + 1.0);
                let (cp, cr) = (
                    (hi.min(b) - lo.max(t)).clamp(0.0, 1.0),
                    (rhi.min(b) - rlo.max(t)).clamp(0.0, 1.0),
                );
                if cp <= 0.0 && cr <= 0.0 {
                    continue;
                }
                let cm = eval_clip_masks(&self.clip_masks, x, y);
                if cm <= 0.0 {
                    continue;
                }
                let px = &mut self.pixels[y * self.width as usize + x];
                *px = src_over(
                    scale_rgba(src_over(scale_rgba(rm, cr), scale_rgba(pk, cp)), cm),
                    *px,
                );
            }
        }
    }

    /// Executes a vector display list (`Fill`, `Stroke`, `Clip`, ignoring `Hit`).
    pub fn composite_draw_list(&mut self, ops: &[Draw], clip: Option<Rect>) {
        let sub_clip = |r: Rect| {
            clip.map_or_else(
                || (r.w > 0.0 && r.h > 0.0).then_some(r),
                |cur| intersect_rects(cur, r),
            )
        };
        for op in ops {
            match op {
                Draw::Fill { path, paint, rule } => {
                    self.composite_path_fill(path, paint, *rule, clip)
                }
                Draw::Stroke { path, paint, style } => {
                    if style.dash.is_empty()
                        && style.cap != morf_geometry::vector::Cap::Square
                        && let Some((cx, cy, r, start, sweep)) =
                            morf_geometry::vector::detect_circular_arc(path)
                    {
                        crate::fill::composite_arc_into_masked(
                            &mut self.pixels,
                            self.width,
                            self.height,
                            Point { x: cx, y: cy },
                            r,
                            start,
                            sweep,
                            style.width,
                            style.cap == morf_geometry::vector::Cap::Round,
                            paint,
                            clip,
                            &self.clip_masks,
                        );
                    } else {
                        let mut pieces = std::mem::take(&mut self.stroke_pieces);
                        crate::path::stroke_groups(path, style, &mut pieces, |p| {
                            self.composite_pieces(p, paint, clip)
                        });
                        self.stroke_pieces = pieces;
                    }
                }
                Draw::Clip {
                    rect,
                    ops: children,
                } => {
                    if let Some(c) = sub_clip(*rect) {
                        self.composite_draw_list(children, Some(c));
                    }
                }
                Draw::ClipRounded {
                    rect,
                    radii,
                    squircle_n,
                    ops: children,
                } => {
                    if let Some(c) = sub_clip(mask_clip_rect([rect.x, rect.y, rect.w, rect.h])) {
                        self.push_clip_mask(ClipMask::rounded(
                            [rect.x, rect.y, rect.w, rect.h],
                            *radii,
                            *squircle_n,
                        ));
                        self.composite_draw_list(children, Some(c));
                        self.pop_clip_mask();
                    }
                }
                Draw::ClipPath {
                    path,
                    rule,
                    ops: children,
                } => {
                    let edges = crate::fill::path_edges(path);
                    if let Some(eb) = crate::fill::edges_bounds(&edges)
                        && let Some(c) = sub_clip(mask_clip_rect(eb))
                    {
                        self.push_clip_mask(ClipMask::path(
                            &edges,
                            *rule,
                            [self.width, self.height],
                            Some(c),
                        ));
                        self.composite_draw_list(children, Some(c));
                        self.pop_clip_mask();
                    }
                }
                Draw::Hit { .. } => {}
                Draw::Text(_) => {
                    // Shaped `Draw::Text` is lowered through `SoftwareRenderer` (CPU glyph cache)
                    // and `GpuSceneEncoder` (GPU curve/atlas cache) so `morf-gpu` stays decoupled
                    // from `morf-font`.
                }
                Draw::Polyline { points, paint, cap } => {
                    let mut pts = std::mem::take(&mut self.polyline_pts);
                    pts.clear();
                    pts.reserve(points.len());
                    for &(p, w) in points {
                        if p.x.is_finite() && p.y.is_finite() && pts.last().is_none_or(|l| l.0 != p)
                        {
                            pts.push((p, w.max(0.0)));
                        }
                    }
                    crate::fill::decimate_polyline_columns(&mut pts);
                    let mut pieces = std::mem::take(&mut self.stroke_pieces);
                    pieces.clear();
                    crate::path::polyline_pieces(&pts, *cap, &mut pieces);
                    self.composite_pieces(&pieces, paint, clip);
                    self.stroke_pieces = pieces;
                    self.polyline_pts = pts;
                }
                Draw::Columns {
                    rect,
                    spans,
                    peak,
                    rms,
                } => self.composite_columns(*rect, spans, *peak, *rms, clip),
                Draw::Wedge {
                    center,
                    radius,
                    start_angle,
                    sweep,
                    paint,
                } => crate::fill::composite_wedge_into_masked(
                    &mut self.pixels,
                    self.width,
                    self.height,
                    *center,
                    *radius,
                    *start_angle,
                    *sweep,
                    paint,
                    clip,
                    &self.clip_masks,
                ),
                Draw::GraphFill {
                    rect,
                    values,
                    baseline,
                    fill_pos,
                    fill_neg,
                } => crate::fill::composite_graph_fill_into_masked(
                    &mut self.pixels,
                    self.width,
                    self.height,
                    *rect,
                    values,
                    *baseline,
                    *fill_pos,
                    *fill_neg,
                    clip,
                    &self.clip_masks,
                ),
                Draw::Image { rect, image, style } => {
                    let prev_clip = self.clip_rect;
                    self.clip_rect = match (prev_clip, clip) {
                        (Some(a), Some(b)) => intersect_rects(a, b),
                        (a, b) => a.or(b),
                    };
                    let (t, ramp) = (image.texels(), image.ramp());
                    let ([w, h], [ox, oy]) = (t.size(), t.origin());
                    self.composite_image_ex(
                        [rect.x, rect.y, rect.w, rect.h],
                        [w, h],
                        style,
                        |i, j| t.linear_mapped((i + ox) % w, (j + oy) % h, ramp, style.tone_map),
                    );
                    self.clip_rect = prev_clip;
                }
            }
        }
    }

    /// Writes the premultiplied linear-light framebuffer as straight sRGB RGBA8 into `out`
    /// with zero heap allocation using [`LINEAR_TO_SRGB_LUT`], optional IGN dithering, and
    /// persistent multi-core worker pool row banding for framebuffers `>= PARALLEL_PIXEL_THRESHOLD`.
    pub fn write_srgb_rgba8(&self, dither: bool, out: &mut [u8]) {
        let (pixel_count, w) = (self.pixels.len().min(out.len() / 4), self.width as usize);
        if pixel_count == 0 || w == 0 {
            return;
        }
        let (full_rows, rem) = (pixel_count / w, pixel_count % w);
        if full_rows > 0 {
            self.write_srgb_rgba8_rect([0, 0, self.width, full_rows as u32], dither, out);
        }
        if rem > 0 {
            let off = full_rows * w;
            convert_srgb_row(
                &self.pixels[off..pixel_count],
                &mut out[off * 4..pixel_count * 4],
                0,
                full_rows,
                dither,
            );
        }
    }

    /// Writes a pixel rectangle `rect = [x, y, w, h]` of the premultiplied linear-light framebuffer
    /// as straight sRGB RGBA8 into `out` (matching `write_srgb_rgba8` pixel-for-pixel inside `rect`).
    pub fn write_srgb_rgba8_rect(&self, rect: [u32; 4], dither: bool, out: &mut [u8]) {
        let (fb_w, fb_h) = (self.width as usize, self.height as usize);
        let max_rows = (out.len() / 4).checked_div(fb_w).unwrap_or(0);
        let (x0, y0) = (
            rect[0].min(self.width) as usize,
            rect[1].min(self.height) as usize,
        );
        let (x1, y1) = (
            rect[0].saturating_add(rect[2]).min(self.width) as usize,
            rect[1]
                .saturating_add(rect[3])
                .min(self.height)
                .min(max_rows as u32) as usize,
        );
        if x0 >= x1 || y0 >= y1 || y1 > fb_h {
            return;
        }

        let (px_rows, out_rows) = (
            &self.pixels[y0 * fb_w..y1 * fb_w],
            &mut out[y0 * fb_w * 4..y1 * fb_w * 4],
        );
        let rect_pixels = (y1 - y0).saturating_mul(x1 - x0);
        #[cfg(not(target_arch = "wasm32"))]
        if rect_pixels >= PARALLEL_PIXEL_THRESHOLD {
            let rows = y1 - y0;
            let threads = crate::pool::thread_count().min(rows);
            if threads > 1 {
                let band_rows = rows.div_ceil(threads);
                crate::pool::parallel_zip_chunks(
                    px_rows,
                    band_rows * fb_w,
                    out_rows,
                    band_rows * fb_w * 4,
                    |band_idx, px_band, out_band| {
                        let start_y = y0 + band_idx * band_rows;
                        for (dy, (pr, or)) in px_band
                            .chunks_exact(fb_w)
                            .zip(out_band.chunks_exact_mut(fb_w * 4))
                            .enumerate()
                        {
                            convert_srgb_row(
                                &pr[x0..x1],
                                &mut or[x0 * 4..x1 * 4],
                                x0,
                                start_y + dy,
                                dither,
                            );
                        }
                    },
                );
                return;
            }
        }
        let _ = rect_pixels;
        for (dy, (pr, or)) in px_rows
            .chunks_exact(fb_w)
            .zip(out_rows.chunks_exact_mut(fb_w * 4))
            .enumerate()
        {
            convert_srgb_row(&pr[x0..x1], &mut or[x0 * 4..x1 * 4], x0, y0 + dy, dither);
        }
    }

    /// Converts the premultiplied linear-light framebuffer to straight sRGB RGBA8
    /// using the IEC 61966-2-1 OETF and optional Interleaved Gradient Noise (IGN) dithering
    /// matching `present.wgsl`.
    pub fn to_srgb_rgba8(&self, dither: bool) -> Vec<u8> {
        let mut out = vec![0u8; self.pixels.len() * 4];
        self.write_srgb_rgba8(dither, &mut out);
        out
    }

    /// Maximum straight linear RGB channel value across the framebuffer (`> 1.0` indicates HDR content).
    #[must_use]
    pub fn hdr_peak(&self) -> f32 {
        let mut peak = 0.0f32;
        for &[r, g, b, a] in &self.pixels {
            let ac = if a.is_finite() {
                a.clamp(0.0, 1.0)
            } else {
                0.0
            };
            if ac <= 1e-6 {
                continue;
            }
            let inv = 1.0 / ac;
            for c in [r, g, b] {
                if c.is_finite() {
                    peak = peak.max(c * inv);
                }
            }
        }
        peak
    }

    /// Presents the premultiplied linear-light framebuffer to straight sRGB RGBA8 through the exact
    /// HDR post chain matching `post.frag` / `vulkan.rs::record_post`:
    /// optional 3-level Dual-Kawase bloom (`bloom_intensity > 0` and `hdr_peak > bloom_threshold`),
    /// exposure scaling, C1 soft highlight roll-off above `0.95`, sRGB OETF, and IGN dither.
    pub fn write_hdr_srgb_rgba8(&self, cfg: HdrPresentConfig, out: &mut [u8]) {
        let (w, h) = (self.width as usize, self.height as usize);
        let n = (w * h).min(self.pixels.len()).min(out.len() / 4);
        if n == 0 || w == 0 || h == 0 {
            return;
        }
        let exposure = if cfg.exposure.is_finite() {
            cfg.exposure.max(0.0)
        } else {
            1.0
        };
        let intensity = if cfg.bloom_intensity.is_finite() {
            cfg.bloom_intensity.max(0.0)
        } else {
            0.0
        };
        let threshold = if cfg.bloom_threshold.is_finite() {
            cfg.bloom_threshold.max(0.0)
        } else {
            1.0
        };
        let bloom_buf = (intensity > 0.0 && self.hdr_peak() > threshold)
            .then(|| kawase_bloom(&self.pixels[..w * h], w, h, threshold));
        let (inv_w, inv_h) = (1.0 / w as f32, 1.0 / h as f32);
        let (out_px, _) = out[..n * 4].as_chunks_mut::<4>();
        for (idx, (&raw, dst)) in self.pixels[..n].iter().zip(out_px.iter_mut()).enumerate() {
            let (x, y) = (idx % w, idx / w);
            let alpha = if raw[3].is_finite() {
                raw[3].clamp(0.0, 1.0)
            } else {
                0.0
            };
            let inv_a = if alpha > 1e-6 { 1.0 / alpha } else { 0.0 };
            let straight = [
                raw[0].max(0.0) * inv_a,
                raw[1].max(0.0) * inv_a,
                raw[2].max(0.0) * inv_a,
            ];
            let glow = bloom_buf.as_ref().map_or([0.0; 3], |(buf, bw, bh)| {
                sample_rgb_bilinear(
                    buf,
                    *bw,
                    *bh,
                    (x as f32 + 0.5) * inv_w,
                    (y as f32 + 0.5) * inv_h,
                )
                .map(|v| v.max(0.0) * intensity)
            });
            let dither = if cfg.dither {
                ((52.982_918 * (x as f32 * 0.067_110_56 + y as f32 * 0.005_837_15).fract()).fract()
                    - 0.5)
                    / 255.0
            } else {
                0.0
            };
            let encode = |v: f32| {
                let hdr = if v.is_finite() { v.max(0.0) } else { 0.0 };
                let c = if hdr > 0.95 {
                    let o = hdr - 0.95;
                    (0.95 + 0.05 * (o / (0.05 + o))).clamp(0.0, 1.0)
                } else {
                    hdr.clamp(0.0, 1.0)
                };
                (((linear_to_srgb(c) + dither).clamp(0.0, 1.0)) * 255.0 + 0.5).min(255.0) as u8
            };
            let out_a = alpha.max(glow[0].max(glow[1]).max(glow[2]).clamp(0.0, 1.0));
            *dst = [
                encode(straight[0] * exposure + glow[0]),
                encode(straight[1] * exposure + glow[1]),
                encode(straight[2] * exposure + glow[2]),
                (out_a * 255.0 + 0.5).min(255.0) as u8,
            ];
        }
    }

    /// Convenience wrapper around [`Self::write_hdr_srgb_rgba8`] allocating a fresh RGBA8 buffer.
    #[must_use]
    pub fn to_hdr_srgb_rgba8(&self, cfg: HdrPresentConfig) -> Vec<u8> {
        let mut out = vec![0u8; self.pixels.len() * 4];
        self.write_hdr_srgb_rgba8(cfg, &mut out);
        out
    }
}

/// HDR present and Dual-Kawase bloom settings matching `morf_hal_native::PresentConfig` / `post.frag`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrPresentConfig {
    pub bloom_intensity: f32,
    pub bloom_threshold: f32,
    pub exposure: f32,
    pub dither: bool,
}

impl Default for HdrPresentConfig {
    fn default() -> Self {
        Self {
            bloom_intensity: 0.0,
            bloom_threshold: 1.0,
            exposure: 1.0,
            dither: true,
        }
    }
}

#[inline]
fn sample_rgb_bilinear(src: &[[f32; 3]], w: usize, h: usize, u: f32, v: f32) -> [f32; 3] {
    let (fx, fy) = (
        (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32),
        (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32),
    );
    let ((x0, y0), (tx, ty)) = (
        (fx.floor() as usize, fy.floor() as usize),
        (fx - fx.floor(), fy - fy.floor()),
    );
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (c00, c10, c01, c11) = (
        src[y0 * w + x0],
        src[y0 * w + x1],
        src[y1 * w + x0],
        src[y1 * w + x1],
    );
    core::array::from_fn(|k| {
        let (t, b) = (
            c00[k] + (c10[k] - c00[k]) * tx,
            c01[k] + (c11[k] - c01[k]) * tx,
        );
        t + (b - t) * ty
    })
}

fn kawase_bloom(
    pixels: &[[f32; 4]],
    w: usize,
    h: usize,
    threshold: f32,
) -> (Vec<[f32; 3]>, usize, usize) {
    let src0: Vec<[f32; 3]> = pixels.iter().map(|p| [p[0], p[1], p[2]]).collect();
    let dims = |level: usize| ((w >> (level + 1)).max(1), (h >> (level + 1)).max(1));
    let downsample = |src: &[[f32; 3]],
                      sw: usize,
                      sh: usize,
                      dw: usize,
                      dh: usize,
                      thresh: Option<f32>|
     -> Vec<[f32; 3]> {
        let (tx, ty) = (1.0 / dw as f32, 1.0 / dh as f32);
        let (hx, hy) = (0.5 * tx, 0.5 * ty);
        const TAPS: [([f32; 2], f32); 5] = [
            ([0.0, 0.0], 4.0),
            ([-1.0, -1.0], 1.0),
            ([1.0, 1.0], 1.0),
            ([1.0, -1.0], 1.0),
            ([-1.0, 1.0], 1.0),
        ];
        let mut out = vec![[0.0f32; 3]; dw * dh];
        for y in 0..dh {
            let v = (y as f32 + 0.5) * ty;
            for x in 0..dw {
                let u = (x as f32 + 0.5) * tx;
                let mut s = [0.0f32; 3];
                for ([ox, oy], wt) in TAPS {
                    let t = sample_rgb_bilinear(src, sw, sh, u + ox * hx, v + oy * hy);
                    for k in 0..3 {
                        s[k] += t[k] * wt * 0.125;
                    }
                }
                if let Some(th) = thresh {
                    let m = s[0].max(s[1]).max(s[2]);
                    let k = ((m - th) / m.max(1e-4)).clamp(0.0, 1.0);
                    s = [s[0] * k, s[1] * k, s[2] * k];
                }
                out[y * dw + x] = s;
            }
        }
        out
    };
    let upsample_add =
        |src: &[[f32; 3]], sw: usize, sh: usize, dst: &mut [[f32; 3]], dw: usize, dh: usize| {
            let (hx, hy) = (1.0 / dw as f32, 1.0 / dh as f32);
            const TAPS: [([f32; 2], f32); 8] = [
                ([2.0, 0.0], 1.0),
                ([-2.0, 0.0], 1.0),
                ([0.0, 2.0], 1.0),
                ([0.0, -2.0], 1.0),
                ([1.0, 1.0], 2.0),
                ([-1.0, -1.0], 2.0),
                ([1.0, -1.0], 2.0),
                ([-1.0, 1.0], 2.0),
            ];
            for y in 0..dh {
                let v = (y as f32 + 0.5) * hy;
                for x in 0..dw {
                    let u = (x as f32 + 0.5) * hx;
                    let slot = &mut dst[y * dw + x];
                    for ([ox, oy], wt) in TAPS {
                        let t = sample_rgb_bilinear(src, sw, sh, u + ox * hx, v + oy * hy);
                        for k in 0..3 {
                            slot[k] += t[k] * (wt / 12.0);
                        }
                    }
                }
            }
        };
    let ((w0, h0), (w1, h1), (w2, h2)) = (dims(0), dims(1), dims(2));
    let mut b0 = downsample(&src0, w, h, w0, h0, Some(threshold));
    let mut b1 = downsample(&b0, w0, h0, w1, h1, None);
    let b2 = downsample(&b1, w1, h1, w2, h2, None);
    upsample_add(&b2, w2, h2, &mut b1, w1, h1);
    upsample_add(&b1, w1, h1, &mut b0, w0, h0);
    (b0, w0, h0)
}

/// IEC 61966-2-1 linear-to-sRGB OETF transfer function.
#[inline]
pub fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
pub(crate) fn premultiply(rgba: [f32; 4]) -> [f32; 4] {
    if !all_finite(&rgba) {
        return [0.0; 4];
    }
    let a = rgba[3].clamp(0.0, 1.0);
    [rgba[0] * a, rgba[1] * a, rgba[2] * a, a]
}

#[inline]
fn linear_to_srgb_f255_lut(c: f32) -> f32 {
    if c.is_nan() || c <= 0.0 {
        0.0
    } else if c >= 1.0 {
        255.0
    } else {
        LINEAR_TO_SRGB_LUT[((c * 4096.0 + 0.5) as usize).min(4096)]
    }
}

#[inline(always)]
fn linear_to_srgb_px(r: f32, g: f32, b: f32, a: f32) -> (f32, f32, f32, u8) {
    let ac = if a.is_finite() {
        a.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let inv = if ac >= 0.999_99 {
        1.0
    } else if ac > 1e-6 {
        1.0 / ac
    } else {
        0.0
    };
    (
        linear_to_srgb_f255_lut(r * inv),
        linear_to_srgb_f255_lut(g * inv),
        linear_to_srgb_f255_lut(b * inv),
        (ac * 255.0 + 0.5).min(255.0) as u8,
    )
}

#[inline(always)]
fn px_bits(p: [f32; 4]) -> [u32; 4] {
    [
        p[0].to_bits(),
        p[1].to_bits(),
        p[2].to_bits(),
        p[3].to_bits(),
    ]
}

#[inline]
fn convert_srgb_row(pixels: &[[f32; 4]], out: &mut [u8], x0: usize, y: usize, dither: bool) {
    if pixels.is_empty() {
        return;
    }
    let (out_px, _) = out.as_chunks_mut::<4>();
    let ign_row = &IGN_64X64[((y & 63) << 6)..((y & 63) << 6) + 64];
    let (mut prev_b, mut x_mask) = ([!pixels[0][0].to_bits(), 0, 0, 0], x0 & 63);
    let (mut sr, mut sg, mut sb, mut sa, mut mr, mut mg, mut mb, mut prev_q) = (
        0.0f32, 0.0f32, 0.0f32, 0u8, 0.0f32, 0.0f32, 0.0f32, [0u8; 4],
    );
    for (&px, dst) in pixels.iter().zip(out_px.iter_mut()) {
        let b = px_bits(px);
        if b != prev_b {
            prev_b = b;
            (sr, sg, sb, sa) = linear_to_srgb_px(px[0], px[1], px[2], px[3]);
            if dither {
                (mr, mg, mb) = (
                    if sr > 0.0 && sr < 255.0 { 1.0 } else { 0.0 },
                    if sg > 0.0 && sg < 255.0 { 1.0 } else { 0.0 },
                    if sb > 0.0 && sb < 255.0 { 1.0 } else { 0.0 },
                );
            } else {
                prev_q = [(sr + 0.5) as u8, (sg + 0.5) as u8, (sb + 0.5) as u8, sa];
            }
        }
        if dither {
            let ign = ign_row[x_mask];
            x_mask = (x_mask + 1) & 63;
            *dst = [
                (sr + ign * mr) as u8,
                (sg + ign * mg) as u8,
                (sb + ign * mb) as u8,
                sa,
            ];
        } else {
            *dst = prev_q;
        }
    }
}

#[inline]
pub(crate) fn src_over(src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    let inv_a = (1.0 - src[3]).clamp(0.0, 1.0);
    [
        src[0] + dst[0] * inv_a,
        src[1] + dst[1] * inv_a,
        src[2] + dst[2] * inv_a,
        src[3] + dst[3] * inv_a,
    ]
}

/// Premultiplied linear-light blend matching the GPU fixed-function blend states for every [`BlendMode`].
#[inline]
#[must_use]
pub fn blend_premul(src: [f32; 4], dst: [f32; 4], mode: BlendMode) -> [f32; 4] {
    match mode {
        BlendMode::SrcOver => src_over(src, dst),
        BlendMode::Opaque => src,
        BlendMode::Add => core::array::from_fn(|i| src[i] + dst[i]),
        BlendMode::Sub => [dst[0] - src[0], dst[1] - src[1], dst[2] - src[2], dst[3]],
        BlendMode::Multiply => {
            let (isa, ida) = (1.0 - src[3], 1.0 - dst[3]);
            [
                src[0] * dst[0] + dst[0] * isa + src[0] * ida,
                src[1] * dst[1] + dst[1] * isa + src[1] * ida,
                src[2] * dst[2] + dst[2] * isa + src[2] * ida,
                src[3] * ida + dst[3],
            ]
        }
        BlendMode::Screen => [
            src[0] + dst[0] * (1.0 - src[0]),
            src[1] + dst[1] * (1.0 - src[1]),
            src[2] + dst[2] * (1.0 - src[2]),
            src[3] + dst[3] * (1.0 - src[3]),
        ],
        BlendMode::MaskAdd => [dst[0], dst[1], dst[2], src[3] + dst[3] * (1.0 - src[3])],
        BlendMode::MaskRemove => [dst[0], dst[1], dst[2], dst[3] - src[3]],
        BlendMode::MaskMult => scale_rgba(dst, src[3]),
        BlendMode::Overlay => {
            let (sa, da) = (src[3].clamp(0.0, 1.0), dst[3].clamp(0.0, 1.0));
            let ((isa, ida), (inv_s, inv_d)) = (
                (1.0 - sa, 1.0 - da),
                (
                    if sa > 1e-6 { 1.0 / sa } else { 0.0 },
                    if da > 1e-6 { 1.0 / da } else { 0.0 },
                ),
            );
            let mut out = [0.0f32; 4];
            for i in 0..3 {
                let (cs, cd) = (
                    (src[i] * inv_s).clamp(0.0, 1.0),
                    (dst[i] * inv_d).clamp(0.0, 1.0),
                );
                let b = if cd <= 0.5 {
                    2.0 * cd * cs
                } else {
                    1.0 - 2.0 * (1.0 - cd) * (1.0 - cs)
                };
                out[i] = ida * src[i] + isa * dst[i] + sa * da * b;
            }
            out[3] = sa + dst[3] * isa;
            out
        }
    }
}

#[inline]
fn scale_rgba(c: [f32; 4], s: f32) -> [f32; 4] {
    [c[0] * s, c[1] * s, c[2] * s, c[3] * s]
}

#[inline]
fn lerp_rgba(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let (qx, qy) = (px.abs() - (hx - r), py.abs() - (hy - r));
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn sd_rounded_box_ex(px: f32, py: f32, hx: f32, hy: f32, radii: [f32; 4], squircle_n: f32) -> f32 {
    let r = match (px >= 0.0, py >= 0.0) {
        (false, false) => radii[0],
        (true, false) => radii[1],
        (true, true) => radii[2],
        (false, true) => radii[3],
    };
    let (qx, qy) = (px.abs() - (hx - r), py.abs() - (hy - r));
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    if (squircle_n - 2.0).abs() <= 1e-4 {
        return (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r;
    }
    let lp = (ox.powf(squircle_n) + oy.powf(squircle_n)).powf(1.0 / squircle_n);
    if lp <= 1e-6 {
        qx.max(qy).min(0.0) - r
    } else {
        (lp - r)
            / (ox / lp)
                .powf(squircle_n - 1.0)
                .hypot((oy / lp).powf(squircle_n - 1.0))
                .max(1e-4)
    }
}

/// Polynomial smooth-minimum (quadratic smin) matching `morf_math.h::smin_poly`.
#[inline]
fn smin_poly(a: f32, b: f32, k: f32) -> f32 {
    if k <= 1e-4 {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k * 0.25
}

/// Abramowitz & Stegun 7.1.27 error function approximation, matching `quad.frag::erf_approx`.
#[inline]
fn erf_approx(x: f32) -> f32 {
    let s = if x == 0.0 { 0.0 } else { x.signum() };
    let a = x.abs();
    let t = 1.0 + (0.278_393 + (0.230_389 + (0.000_972 + 0.078_108 * a) * a) * a) * a;
    let t2 = t * t;
    s - s / (t2 * t2)
}

/// 2D Gaussian-convolved rounded box coverage with per-corner radii `[tl, tr, br, bl]`:
/// exact `erf` along x, 4-node Gauss-Legendre along y, matching `quad.frag::shadow_erf_box`.
#[inline]
fn shadow_erf_box(px: f32, py: f32, hx: f32, hy: f32, radii: [f32; 4], sigma: f32) -> f32 {
    if hx <= 0.0 || hy <= 0.0 {
        return 0.0;
    }
    if sigma <= 1e-4 {
        return aa_coverage(sd_rounded_box_ex(px, py, hx, hy, radii, 2.0));
    }
    let (lo, hi) = ((-hy).max(py - 3.0 * sigma), hy.min(py + 3.0 * sigma));
    if hi <= lo {
        return 0.0;
    }
    let inv_sigma = 1.0 / sigma;
    let inv_s = core::f32::consts::FRAC_1_SQRT_2 * inv_sigma;
    // When the +/-3*sigma y-window never enters any corner arc, the 2D Gaussian convolution is exact separable erf(x)*erf(y).
    if lo >= -(hy - radii[0].max(radii[1])) && hi <= hy - radii[3].max(radii[2]) {
        let ex = 0.5 * (erf_approx((px + hx) * inv_s) - erf_approx((px - hx) * inv_s));
        let ey = 0.5 * (erf_approx((py + hy) * inv_s) - erf_approx((py - hy) * inv_s));
        return (ex * ey).clamp(0.0, 1.0);
    }
    const NODES: [f32; 4] = [-0.861_136_3, -0.339_981_04, 0.339_981_04, 0.861_136_3];
    const WEIGHTS: [f32; 4] = [0.347_854_85, 0.652_145_15, 0.652_145_15, 0.347_854_85];
    let (mid, span) = (0.5 * (lo + hi), 0.5 * (hi - lo));
    let mut acc = 0.0f32;
    for i in 0..4 {
        let y = mid + span * NODES[i];
        let (rl, rr) = if y < 0.0 {
            (radii[0], radii[1])
        } else {
            (radii[3], radii[2])
        };
        let (dyl, dyr) = (y.abs() - (hy - rl), y.abs() - (hy - rr));
        let hxl = (hx
            - if dyl > 0.0 {
                rl - (rl * rl - dyl * dyl).max(0.0).sqrt()
            } else {
                0.0
            })
        .max(0.0);
        let hxr = (hx
            - if dyr > 0.0 {
                rr - (rr * rr - dyr * dyr).max(0.0).sqrt()
            } else {
                0.0
            })
        .max(0.0);
        let ex = erf_approx((px + hxl) * inv_s) - erf_approx((px - hxr) * inv_s);
        let u = (y - py) * inv_sigma;
        acc += WEIGHTS[i] * ex * (-0.5 * u * u).exp();
    }
    (acc * (0.199_471_14 * inv_sigma * span)).clamp(0.0, 1.0)
}

/// Smooth 1px anti-aliased coverage ramp centered on the `sd == 0` edge.
#[inline]
fn aa_coverage(sd: f32) -> f32 {
    if !sd.is_finite() {
        return 0.0;
    }
    let t = (0.5 - sd).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn intersect_rects(a: Rect, b: Rect) -> Option<Rect> {
    let (x0, y0, x1, y1) = (
        a.x.max(b.x),
        a.y.max(b.y),
        (a.x + a.w).min(b.x + b.w),
        (a.y + a.h).min(b.y + b.h),
    );
    (x1 > x0 && y1 > y0).then_some(Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

/// Bitmask dirty-tile tracker with per-tile tight bounds for bounded partial recomposition and presentation.
#[derive(Debug, Clone)]
pub struct TileGrid {
    width: u32,
    height: u32,
    cols: u32,
    rows: u32,
    row_words: usize,
    bits: Vec<u64>,
    /// Per-tile local tight dirty bbox `[lx0, ly0, lx1, ly1]` (in `[0..=TILE_SIZE]`) when `cols * rows <= MAX_TIGHT_TILES`.
    tight: Vec<[u8; 4]>,
    tight_valid: bool,
    dilate_scratch: Vec<u64>,
}

impl PartialEq for TileGrid {
    fn eq(&self, other: &Self) -> bool {
        if (
            self.width,
            self.height,
            self.cols,
            self.rows,
            self.row_words,
            &self.bits,
        ) != (
            other.width,
            other.height,
            other.cols,
            other.rows,
            other.row_words,
            &other.bits,
        ) {
            return false;
        }
        if self.tight.len() != other.tight.len() {
            return false;
        }
        if self.tight_valid || other.tight_valid {
            let (cols, ts) = (self.cols as usize, Self::TILE_SIZE);
            for ty in 0..self.rows as usize {
                let row = &self.bits[ty * self.row_words..(ty + 1) * self.row_words];
                let th = self
                    .height
                    .saturating_sub((ty as u32).saturating_mul(ts))
                    .min(ts) as u8;
                for (wi, &(mut w)) in row.iter().enumerate() {
                    while w != 0 {
                        let tx = (wi << 6) + w.trailing_zeros() as usize;
                        let tw = self
                            .width
                            .saturating_sub((tx as u32).saturating_mul(ts))
                            .min(ts) as u8;
                        let a = if self.tight_valid {
                            self.tight[ty * cols + tx]
                        } else {
                            [0, 0, tw, th]
                        };
                        let b = if other.tight_valid {
                            other.tight[ty * cols + tx]
                        } else {
                            [0, 0, tw, th]
                        };
                        if a != b {
                            return false;
                        }
                        w &= w - 1;
                    }
                }
            }
        }
        true
    }
}
impl Eq for TileGrid {}

impl TileGrid {
    pub const TILE_SIZE: u32 = 64;
    const MAX_TIGHT_TILES: usize = 65_536;

    pub fn new(width: u32, height: u32) -> Self {
        let mut g = Self {
            width: 0,
            height: 0,
            cols: 0,
            rows: 0,
            row_words: 0,
            bits: Vec::new(),
            tight: Vec::new(),
            tight_valid: false,
            dilate_scratch: Vec::new(),
        };
        g.resize(width, height);
        g
    }

    #[inline]
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if self.width == width && self.height == height {
            self.clear();
            return;
        }
        let (cols, rows) = (
            width.div_ceil(Self::TILE_SIZE),
            height.div_ceil(Self::TILE_SIZE),
        );
        let row_words = (cols as usize).div_ceil(64);
        (
            self.width,
            self.height,
            self.cols,
            self.rows,
            self.row_words,
        ) = (width, height, cols, rows, row_words);
        self.bits.clear();
        self.bits
            .resize((rows as usize).saturating_mul(row_words), 0);
        let total = (cols as usize).saturating_mul(rows as usize);
        if total <= Self::MAX_TIGHT_TILES {
            self.tight.resize(total, [0; 4]);
            self.tight_valid = total > 0;
        } else {
            self.tight.clear();
            self.tight_valid = false;
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.bits.fill(0);
        self.tight_valid = !self.tight.is_empty();
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&w| w == 0)
    }
    #[inline]
    pub const fn cols(&self) -> u32 {
        self.cols
    }
    #[inline]
    pub const fn rows(&self) -> u32 {
        self.rows
    }
    #[inline]
    pub fn dirty_tile_count(&self) -> u32 {
        self.bits.iter().map(|w| w.count_ones()).sum()
    }

    pub fn dirty_ratio(&self) -> f32 {
        let total = (self.cols as usize).saturating_mul(self.rows as usize);
        if total == 0 {
            0.0
        } else {
            self.dirty_tile_count() as f32 / total as f32
        }
    }

    #[inline]
    fn tile_bounds(&self, rect: [u32; 4]) -> Option<(usize, usize, usize, usize)> {
        let (x0, y0) = (rect[0].min(self.width), rect[1].min(self.height));
        let (x1, y1) = (
            rect[0].saturating_add(rect[2]).min(self.width),
            rect[1].saturating_add(rect[3]).min(self.height),
        );
        (x0 < x1 && y0 < y1).then(|| {
            (
                (x0 / Self::TILE_SIZE) as usize,
                ((x1 - 1) / Self::TILE_SIZE) as usize,
                (y0 / Self::TILE_SIZE) as usize,
                ((y1 - 1) / Self::TILE_SIZE) as usize,
            )
        })
    }

    #[inline]
    fn span_masks(tx0: usize, tx1: usize) -> (usize, usize, u64, u64) {
        (
            tx0 >> 6,
            tx1 >> 6,
            u64::MAX << (tx0 & 63),
            u64::MAX >> (63 - (tx1 & 63)),
        )
    }

    #[inline]
    fn set_tile_span(row: &mut [u64], tx0: usize, tx1: usize) {
        let (w0, w1, lo, hi) = Self::span_masks(tx0, tx1);
        if row.len() == 1 || w0 == w1 {
            row[w0] |= lo & hi;
        } else {
            row[w0] |= lo;
            row[w0 + 1..w1].fill(u64::MAX);
            row[w1] |= hi;
        }
    }

    pub fn mark_rect(&mut self, rect: [u32; 4]) {
        let Some((tx0, tx1, ty0, ty1)) = self.tile_bounds(rect) else {
            return;
        };
        if self.tight_valid {
            let (x0, y0) = (rect[0].min(self.width), rect[1].min(self.height));
            let (x1, y1) = (
                rect[0].saturating_add(rect[2]).min(self.width),
                rect[1].saturating_add(rect[3]).min(self.height),
            );
            let (cols, ts) = (self.cols as usize, Self::TILE_SIZE);
            for ty in ty0..(ty1 + 1) {
                let tile_y0 = (ty as u32) * ts;
                let ly0 = y0.saturating_sub(tile_y0) as u8;
                let ly1 = (y1.min(tile_y0.saturating_add(ts)) - tile_y0) as u8;
                let row_bits = &self.bits[ty * self.row_words..(ty + 1) * self.row_words];
                let tight_row = &mut self.tight[ty * cols..(ty + 1) * cols];
                for tx in tx0..(tx1 + 1) {
                    let tile_x0 = (tx as u32) * ts;
                    let lx0 = x0.saturating_sub(tile_x0) as u8;
                    let lx1 = (x1.min(tile_x0.saturating_add(ts)) - tile_x0) as u8;
                    if (row_bits[tx >> 6] & (1u64 << (tx & 63))) != 0 {
                        let t = &mut tight_row[tx];
                        *t = [t[0].min(lx0), t[1].min(ly0), t[2].max(lx1), t[3].max(ly1)];
                    } else {
                        tight_row[tx] = [lx0, ly0, lx1, ly1];
                    }
                }
            }
        }
        for ty in ty0..(ty1 + 1) {
            Self::set_tile_span(
                &mut self.bits[ty * self.row_words..(ty + 1) * self.row_words],
                tx0,
                tx1,
            );
        }
    }

    /// Inflates a `[x, y, w, h]` pixel rect by `pad` px on all four sides, clamped to `[0..max_w, 0..max_h]`.
    #[inline]
    pub fn inflate_rect(rect: [u32; 4], pad: u32, max_w: u32, max_h: u32) -> [u32; 4] {
        if rect[2] == 0 || rect[3] == 0 || max_w == 0 || max_h == 0 {
            return [0; 4];
        }
        let (x0, y0) = (rect[0].min(max_w), rect[1].min(max_h));
        let (x1, y1) = (
            rect[0].saturating_add(rect[2]).min(max_w),
            rect[1].saturating_add(rect[3]).min(max_h),
        );
        if x1 <= x0 || y1 <= y0 {
            return [0; 4];
        }
        let (ix0, iy0) = (x0.saturating_sub(pad), y0.saturating_sub(pad));
        let (ix1, iy1) = (
            x1.saturating_add(pad).min(max_w),
            y1.saturating_add(pad).min(max_h),
        );
        [ix0, iy0, ix1.saturating_sub(ix0), iy1.saturating_sub(iy0)]
    }

    pub fn dilate_for_blur(&mut self, blur_px: u32) {
        if blur_px == 0 || self.is_empty() || self.cols == 0 || self.rows == 0 {
            return;
        }
        let (pad, cols, rows, rw) = (
            blur_px.div_ceil(Self::TILE_SIZE) as usize,
            self.cols as usize,
            self.rows as usize,
            self.row_words,
        );
        if self.dilate_scratch.len() != self.bits.len() {
            self.dilate_scratch.resize(self.bits.len(), 0);
        } else {
            self.dilate_scratch.fill(0);
        }
        if rw == 1 {
            let row_mask = if cols >= 64 {
                u64::MAX
            } else {
                (1u64 << cols) - 1
            };
            for ty in 0..rows {
                let w = self.bits[ty] & row_mask;
                if w == 0 {
                    continue;
                }
                if pad >= cols.saturating_sub(1) {
                    self.dilate_scratch[ty] = row_mask;
                } else {
                    // Exact branchless horizontal bitmask smearing by `pad` tiles in <= 6 steps.
                    let (mut acc, mut rem, mut step) = (w, pad, 1usize);
                    while rem > 0 {
                        let s = step.min(rem);
                        acc |= (acc << s) | (acc >> s);
                        rem -= s;
                        step <<= 1;
                    }
                    self.dilate_scratch[ty] = acc & row_mask;
                }
            }
            if rows == 1 {
                self.bits[0] = self.dilate_scratch[0];
            } else {
                self.bits.fill(0);
                for ty in 0..rows {
                    let (sy0, sy1) = (ty.saturating_sub(pad), ty.saturating_add(pad).min(rows - 1));
                    let mut acc = 0u64;
                    for &w in &self.dilate_scratch[sy0..=sy1] {
                        acc |= w;
                    }
                    self.bits[ty] = acc;
                }
            }
        } else {
            for ty in 0..rows {
                let (src_row, dst_row) = (
                    &self.bits[ty * rw..(ty + 1) * rw],
                    &mut self.dilate_scratch[ty * rw..(ty + 1) * rw],
                );
                for (wi, &(mut w)) in src_row.iter().enumerate() {
                    while w != 0 {
                        let tx = (wi << 6) + w.trailing_zeros() as usize;
                        if tx < cols {
                            Self::set_tile_span(
                                dst_row,
                                tx.saturating_sub(pad),
                                tx.saturating_add(pad).min(cols - 1),
                            );
                        }
                        w &= w - 1;
                    }
                }
            }
            self.bits.fill(0);
            for ty in 0..rows {
                let (sy0, sy1) = (ty.saturating_sub(pad), ty.saturating_add(pad).min(rows - 1));
                for sy in sy0..(sy1 + 1) {
                    for wi in 0..rw {
                        self.bits[ty * rw + wi] |= self.dilate_scratch[sy * rw + wi];
                    }
                }
            }
        }
        // Dilated tiles cover full tile bounds; disable sub-tile tight tracking until `clear()`.
        self.tight_valid = false;
    }

    /// Iteratively propagates dirty tiles to fixed point over `(bounds_px, reach_px)` backdrop-blur regions.
    ///
    /// A backdrop blur covering `bounds` samples pixels from `inflate_rect(bounds, reach + 1)`.
    /// Whenever that sampling window intersects any dirty tile, every tile of `bounds` is marked
    /// dirty (which may in turn fall inside another blur's sampling halo). Repeats until fixed
    /// point or `dirty_ratio() >= max_ratio`, returning `true` for partial damage or `false` to
    /// escalate to full-frame damage.
    pub fn dilate_blurs_fixed_point(
        &mut self,
        blurs: &mut [([u32; 4], u32)],
        max_ratio: f32,
    ) -> bool {
        if self.is_empty() || self.cols == 0 || self.rows == 0 {
            return true;
        }
        if !max_ratio.is_finite() || max_ratio <= 0.0 {
            return false;
        }
        let total = (self.cols as usize).saturating_mul(self.rows as usize);
        let limit = if max_ratio >= 1.0 {
            total.min(u32::MAX as usize) as u32
        } else {
            let prod = (total as f32) * max_ratio;
            let fl = prod as u32;
            if (fl as f32) < prod {
                fl.saturating_add(1)
            } else {
                fl
            }
        };
        for _ in 0..blurs.len() {
            if self.dirty_tile_count() >= limit {
                return false;
            }
            let mut any_hit = false;
            for (bounds, reach) in blurs.iter_mut() {
                if bounds[2] == 0 || bounds[3] == 0 {
                    continue;
                }
                let sample_win =
                    Self::inflate_rect(*bounds, reach.saturating_add(1), self.width, self.height);
                if self.intersects_rect(sample_win) {
                    self.mark_rect(*bounds);
                    bounds[2] = 0;
                    any_hit = true;
                }
            }
            if !any_hit {
                return self.dirty_tile_count() < limit;
            }
        }
        self.dirty_tile_count() < limit
    }

    pub fn intersects_rect(&self, rect: [u32; 4]) -> bool {
        let Some((tx0, tx1, ty0, ty1)) = self.tile_bounds(rect) else {
            return false;
        };
        let (w0, w1, lo, hi) = Self::span_masks(tx0, tx1);
        if self.row_words == 1 {
            let mask = lo & hi;
            for &w in &self.bits[ty0..=ty1] {
                if (w & mask) != 0 {
                    return true;
                }
            }
            return false;
        }
        (ty0..(ty1 + 1)).any(|ty| {
            let row = &self.bits[ty * self.row_words..(ty + 1) * self.row_words];
            if w0 == w1 {
                (row[w0] & lo & hi) != 0
            } else {
                (row[w0] & lo) != 0
                    || (row[w1] & hi) != 0
                    || row[w0 + 1..w1].iter().any(|&w| w != 0)
            }
        })
    }

    #[inline]
    fn is_tile_dirty(&self, tx: u32, ty: u32) -> bool {
        (self.bits[(ty as usize) * self.row_words + ((tx as usize) >> 6)] & (1u64 << (tx & 63)))
            != 0
    }
    pub fn iter_dirty_spans(&self) -> impl Iterator<Item = [u32; 4]> + '_ {
        DirtySpanIter {
            grid: self,
            tx: 0,
            ty: 0,
        }
    }

    /// Extracts at most `max_rects` pairwise-disjoint tight pixel damage rects `[x, y, w, h]` into `out`
    /// directly from [`Self::iter_dirty_spans`]. Returns `false` (leaving `out` cleared) when `max_rects == 0`
    /// with dirty tiles or the disjoint covered area exceeds `max_area_ratio` of the grid viewport.
    pub fn extract_damage_rects(
        &self,
        max_rects: usize,
        max_area_ratio: f32,
        out: &mut Vec<[u32; 4]>,
    ) -> bool {
        self.extract_damage_rects_tiered(max_rects, max_area_ratio, max_area_ratio, out)
    }

    /// Like [`Self::extract_damage_rects`], applying `direct_area_limit` when vertical span merging already
    /// fits within `max_rects` and `coalesced_area_limit` (e.g. `0.55`) when `> max_rects` spans had to be
    /// coalesced down to `max_rects`.
    pub fn extract_damage_rects_tiered(
        &self,
        max_rects: usize,
        direct_area_limit: f32,
        coalesced_area_limit: f32,
        out: &mut Vec<[u32; 4]>,
    ) -> bool {
        out.clear();
        if self.width == 0 || self.height == 0 || self.is_empty() {
            return true;
        }
        if max_rects == 0
            || !direct_area_limit.is_finite()
            || direct_area_limit <= 0.0
            || !coalesced_area_limit.is_finite()
            || coalesced_area_limit <= 0.0
        {
            return false;
        }
        let (ts, cols, has_tight) = (Self::TILE_SIZE, self.cols as usize, self.tight_valid);
        for span in self.iter_dirty_spans() {
            let px_rect = if has_tight {
                let ty = (span[1] / ts) as usize;
                let tx0 = (span[0] / ts) as usize;
                let tx1 = (span[0].saturating_add(span[2]).saturating_sub(1) / ts) as usize;
                let row = &self.tight[ty * cols..(ty + 1) * cols];
                let x0 = (tx0 as u32) * ts + u32::from(row[tx0][0]);
                let x1 = (tx1 as u32) * ts + u32::from(row[tx1][2]);
                let (mut ly0, mut ly1) = (u8::MAX, 0u8);
                for t in &row[tx0..=tx1] {
                    ly0 = ly0.min(t[1]);
                    ly1 = ly1.max(t[3]);
                }
                let y0 = (ty as u32) * ts + u32::from(ly0);
                let y1 = (ty as u32) * ts + u32::from(ly1);
                [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
            } else {
                span
            };
            if px_rect[2] == 0 || px_rect[3] == 0 {
                continue;
            }
            let next_x =
                ((span[0].saturating_add(span[2]).saturating_sub(1) / ts) + 1).saturating_mul(ts);
            // Merge vertically with an adjacent matching/tight span from the previous tile band without introducing overlaps.
            let mut merged = false;
            for i in 0..out.len() {
                let p = out[i];
                if p[1].saturating_add(p[3]) != px_rect[1] {
                    continue;
                }
                let ux0 = p[0].min(px_rect[0]);
                let ux1 = p[0]
                    .saturating_add(p[2])
                    .max(px_rect[0].saturating_add(px_rect[2]));
                let exact = p[0] == px_rect[0] && p[2] == px_rect[2];
                if !exact {
                    let union = u64::from(ux1 - ux0) * u64::from(p[3] + px_rect[3]);
                    let sum = u64::from(p[2]) * u64::from(p[3])
                        + u64::from(px_rect[2]) * u64::from(px_rect[3]);
                    if union * 4 > sum * 5 {
                        continue;
                    }
                    // Reject rightward extension into unprocessed dirty tiles further right on the current tile row.
                    if ux1 > next_x
                        && self.intersects_rect([next_x, px_rect[1], ux1 - next_x, px_rect[3]])
                    {
                        continue;
                    }
                }
                let cand = [ux0, p[1], ux1 - ux0, p[3] + px_rect[3]];
                if exact
                    || out
                        .iter()
                        .enumerate()
                        .all(|(j, &o)| j == i || !px_rects_overlap(cand, o))
                {
                    out[i] = cand;
                    merged = true;
                    break;
                }
            }
            if !merged {
                out.push(px_rect);
            }
        }
        let coalesced = out.len() > max_rects;
        if coalesced {
            let (mut a, mut b) = (Vec::with_capacity(max_rects), Vec::with_capacity(max_rects));
            let area_a = reduce_disjoint_axis(out, max_rects, false, &mut a);
            let area_b = reduce_disjoint_axis(out, max_rects, true, &mut b);
            out.clear();
            out.extend_from_slice(if area_a <= area_b { &a } else { &b });
        }
        let area_limit = if coalesced {
            coalesced_area_limit
        } else {
            direct_area_limit
        };
        let total_area: u64 = out.iter().map(|r| u64::from(r[2]) * u64::from(r[3])).sum();
        let vp_area = u64::from(self.width) * u64::from(self.height);
        if (total_area as f64) > (vp_area as f64) * f64::from(area_limit) {
            out.clear();
            return false;
        }
        true
    }
}

#[inline]
fn px_rects_overlap(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[0].saturating_add(b[2])
        && b[0] < a[0].saturating_add(a[2])
        && a[1] < b[1].saturating_add(b[3])
        && b[1] < a[1].saturating_add(a[3])
}

#[inline]
fn px_rect_union(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    let x1 = a[0].saturating_add(a[2]).max(b[0].saturating_add(b[2]));
    let y1 = a[1].saturating_add(a[3]).max(b[1].saturating_add(b[3]));
    [x0, y0, x1 - x0, y1 - y0]
}

fn cut_and_merge_runs(
    items: &[[u32; 4]],
    budget: usize,
    gap_fn: impl Fn([u32; 4], [u32; 4]) -> u32,
    out: &mut Vec<[u32; 4]>,
) {
    if items.len() <= budget {
        out.extend_from_slice(items);
        return;
    }
    if budget <= 1 {
        if let Some(&first) = items.first() {
            out.push(items[1..].iter().copied().fold(first, px_rect_union));
        }
        return;
    }
    let mut gaps: Vec<(u32, usize)> = (0..items.len() - 1)
        .map(|i| (gap_fn(items[i], items[i + 1]), i + 1))
        .collect();
    gaps.sort_unstable_by_key(|a| core::cmp::Reverse(a.0));
    let mut cuts: Vec<usize> = gaps[..budget - 1].iter().map(|&(_, idx)| idx).collect();
    cuts.sort_unstable();
    let mut start = 0usize;
    for end in cuts.into_iter().chain(core::iter::once(items.len())) {
        let acc = items[start + 1..end]
            .iter()
            .copied()
            .fold(items[start], px_rect_union);
        out.push(acc);
        start = end;
    }
}

/// Reduces pairwise-disjoint rects to `<= max_rects` strictly disjoint rects in O(N log N) via
/// primary-axis banding and largest-gap cuts, returning the exact covered pixel area.
fn reduce_disjoint_axis(
    src: &[[u32; 4]],
    max_rects: usize,
    transpose: bool,
    dst: &mut Vec<[u32; 4]>,
) -> u64 {
    dst.clear();
    let mut work: Vec<[u32; 4]> = src
        .iter()
        .map(|&r| {
            if transpose {
                [r[1], r[0], r[3], r[2]]
            } else {
                r
            }
        })
        .collect();
    work.sort_unstable_by_key(|r| (r[1], r[0]));
    let mut bands: Vec<(usize, usize, u32)> = Vec::new();
    for (i, r) in work.iter().enumerate() {
        let (ry0, ry1) = (r[1], r[1].saturating_add(r[3]));
        if let Some(last) = bands.last_mut()
            && ry0 < last.2
        {
            last.1 = i + 1;
            last.2 = last.2.max(ry1);
        } else {
            bands.push((i, i + 1, ry1));
        }
    }
    if bands.len() > max_rects {
        let boxes: Vec<[u32; 4]> = bands
            .iter()
            .map(|&(s, e, _)| work[s + 1..e].iter().copied().fold(work[s], px_rect_union))
            .collect();
        cut_and_merge_runs(
            &boxes,
            max_rects,
            |a, b| b[1].saturating_sub(a[1].saturating_add(a[3])),
            dst,
        );
    } else {
        let mut x_groups: Vec<[u32; 4]> = Vec::with_capacity(work.len());
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(bands.len());
        for &(s, e, _) in &bands {
            work[s..e].sort_unstable_by_key(|r| (r[0], r[1]));
            let gs = x_groups.len();
            for &r in &work[s..e] {
                if let Some(last) = x_groups[gs..].last_mut()
                    && r[0] < last[0].saturating_add(last[2])
                {
                    *last = px_rect_union(*last, r);
                } else {
                    x_groups.push(r);
                }
            }
            ranges.push((gs, x_groups.len()));
        }
        if x_groups.len() <= max_rects {
            dst.extend_from_slice(&x_groups);
        } else {
            let mut budgets = vec![1usize; ranges.len()];
            let mut all_gaps: Vec<(u32, usize)> = Vec::with_capacity(x_groups.len());
            for (bi, &(gs, ge)) in ranges.iter().enumerate() {
                for i in gs..ge.saturating_sub(1) {
                    all_gaps.push((
                        x_groups[i + 1][0]
                            .saturating_sub(x_groups[i][0].saturating_add(x_groups[i][2])),
                        bi,
                    ));
                }
            }
            all_gaps.sort_unstable_by_key(|a| core::cmp::Reverse(a.0));
            for &(_, bi) in all_gaps.iter().take(max_rects - ranges.len()) {
                budgets[bi] += 1;
            }
            for (&(gs, ge), &budget) in ranges.iter().zip(&budgets) {
                cut_and_merge_runs(
                    &x_groups[gs..ge],
                    budget,
                    |a, b| b[0].saturating_sub(a[0].saturating_add(a[2])),
                    dst,
                );
            }
        }
    }
    if transpose {
        for r in dst.iter_mut() {
            *r = [r[1], r[0], r[3], r[2]];
        }
    }
    dst.iter().map(|r| u64::from(r[2]) * u64::from(r[3])).sum()
}

struct DirtySpanIter<'a> {
    grid: &'a TileGrid,
    tx: u32,
    ty: u32,
}
impl Iterator for DirtySpanIter<'_> {
    type Item = [u32; 4];
    fn next(&mut self) -> Option<Self::Item> {
        while self.ty < self.grid.rows {
            while self.tx < self.grid.cols && !self.grid.is_tile_dirty(self.tx, self.ty) {
                self.tx += 1;
            }
            if self.tx < self.grid.cols {
                let start_tx = self.tx;
                while self.tx < self.grid.cols && self.grid.is_tile_dirty(self.tx, self.ty) {
                    self.tx += 1;
                }
                let (x, y) = (
                    start_tx.saturating_mul(TileGrid::TILE_SIZE),
                    self.ty.saturating_mul(TileGrid::TILE_SIZE),
                );
                let x_end = self
                    .tx
                    .saturating_mul(TileGrid::TILE_SIZE)
                    .min(self.grid.width);
                let y_end = self
                    .ty
                    .saturating_add(1)
                    .saturating_mul(TileGrid::TILE_SIZE)
                    .min(self.grid.height);
                return Some([x, y, x_end.saturating_sub(x), y_end.saturating_sub(y)]);
            }
            (self.tx, self.ty) = (0, self.ty + 1);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_ign_premultiply_and_pool_reentrancy() {
        for y in 0..64usize {
            for x in 0..64usize {
                let expected = (52.982_918f32
                    * (0.067_110_56f32 * x as f32 + 0.005_837_15f32 * y as f32).fract())
                .fract();
                assert!(
                    (IGN_64X64[(y << 6) | x] - expected).abs() < 1e-4,
                    "IGN mismatch at ({x},{y})"
                );
            }
        }
        assert_eq!(premultiply([f32::NAN, 0.5, 0.5, 1.0]), [0.0; 4]);
        assert_eq!(premultiply([0.5, 0.5, f32::INFINITY, 1.0]), [0.0; 4]);
        assert_eq!(
            (aa_coverage(f32::NAN), aa_coverage(f32::INFINITY)),
            (0.0, 0.0)
        );
        // Persistent pool re-entrancy & panic-safety check
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut vals = vec![0usize; 64];
            crate::pool::parallel_chunks_mut(&mut vals, 8, |band, slice| {
                // Re-entrant nested call must safely fall back inline without deadlocking
                let mut inner = [0usize; 4];
                crate::pool::parallel_chunks_mut(&mut inner, 2, |i, s| s.fill(i + 1));
                slice.fill(band + inner[0] + inner[3]);
            });
            for (b, chunk) in vals.as_chunks::<8>().0.iter().enumerate() {
                assert!(chunk.iter().all(|&v| v == b + 3));
            }
            let caught = std::panic::catch_unwind(|| {
                crate::pool::parallel_for(8, |idx| {
                    if idx == 3 {
                        panic!("pool test panic");
                    }
                });
            });
            assert!(caught.is_err(), "worker panic must propagate cleanly");
            let mut after = vec![0u32; 32];
            crate::pool::parallel_chunks_mut(&mut after, 8, |_, s| s.fill(7));
            assert!(
                after.iter().all(|&v| v == 7),
                "pool must remain healthy after panic"
            );
        }
    }

    #[test]
    fn p5_layer_patch_and_effect_scratch_reuse_and_trim_oversized() {
        let mut fb = LinearFramebuffer::new(1200, 800);
        fb.push_layer(
            [0, 0, 1200, 800],
            [0.0, 0.0, 1200.0, 800.0],
            0.9,
            BlendMode::SrcOver,
            None,
        );
        fb.pop_layer(&[]);
        let envelope_scratch_cap = fb.scratch_capacity_bytes();
        assert!(
            envelope_scratch_cap >= 1200 * 800 * std::mem::size_of::<[f32; 4]>() * 2,
            "layer push/pop should allocate patch_pool and effect_scratch"
        );

        // Live resizes inside the bounded 1200×800 envelope reuse scratch without reallocating.
        for (w, h) in [(900, 600), (640, 400), (1024, 700), (1200, 800)] {
            fb.resize(w, h);
            fb.push_layer(
                [0, 0, w, h],
                [0.0, 0.0, w as f32, h as f32],
                0.8,
                BlendMode::SrcOver,
                None,
            );
            fb.pop_layer(&[]);
            assert_eq!(
                fb.scratch_capacity_bytes(),
                envelope_scratch_cap,
                "P5: layer patch/effect scratch must reuse capacity within bounded envelope at {w}×{h}"
            );
        }

        // Oversized 2400×1600 layer (~61 MiB per scratch buffer, ~123 MiB total) trims cleanly
        // once resized down to 400×300 (~1.92 MiB per buffer).
        fb.resize(2400, 1600);
        fb.push_layer(
            [0, 0, 2400, 1600],
            [0.0, 0.0, 2400.0, 1600.0],
            0.9,
            BlendMode::SrcOver,
            None,
        );
        fb.pop_layer(&[]);
        let oversized_scratch_cap = fb.scratch_capacity_bytes();
        assert!(
            oversized_scratch_cap > LinearFramebuffer::MAX_RETAINED_BYTES * 2,
            "expected oversized layer scratch (>64 MiB), got {oversized_scratch_cap}"
        );

        fb.resize(400, 300);
        let trimmed_scratch_cap = fb.scratch_capacity_bytes();
        assert!(
            trimmed_scratch_cap < oversized_scratch_cap / 4,
            "P5: oversized layer patch/effect scratch must trim on shrink (was {oversized_scratch_cap}, now {trimmed_scratch_cap})"
        );
        assert!(
            trimmed_scratch_cap <= LinearFramebuffer::MAX_RETAINED_BYTES,
            "P5: trimmed scratch capacity {trimmed_scratch_cap} must stay bounded"
        );
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::TileGrid;

    /// Proves that `TileGrid::dilate_for_blur(blur_px)` marks EVERY tile `(tx, ty)` within
    /// `ceil(blur_px / TILE_SIZE)` tiles of any initially dirty tile `(sx, sy)` as dirty,
    /// preserves all previously dirty tiles, and never panics or overflows.
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_dilate_for_blur_covers_radius() {
        let mut grid = TileGrid::new(125, 120);

        let rx: u32 = kani::any();
        let ry: u32 = kani::any();
        let rw: u32 = kani::any();
        let rh: u32 = kani::any();
        grid.mark_rect([rx, ry, rw, rh]);

        let sx: usize = kani::any();
        let sy: usize = kani::any();
        let tx: usize = kani::any();
        let ty: usize = kani::any();
        kani::assume(sx < 2 && sy < 2 && tx < 2 && ty < 2);

        let was_dirty = grid.is_tile_dirty(sx as u32, sy as u32);
        let blur_px: u32 = kani::any();
        let pad = blur_px.div_ceil(TileGrid::TILE_SIZE) as usize;

        grid.dilate_for_blur(blur_px);

        if was_dirty {
            assert!(grid.is_tile_dirty(sx as u32, sy as u32));
            if sx.abs_diff(tx) <= pad && sy.abs_diff(ty) <= pad {
                assert!(grid.is_tile_dirty(tx as u32, ty as u32));
            }
        }
    }

    /// Proves iterative fixed-point blur halo propagation across chained blurs: whenever partial
    /// damage is returned (`true`), `dirty_ratio < 0.75`, every initially dirty tile stays dirty,
    /// and for EVERY blur `(b, r)` whose sampling halo `inflate_rect(b, r + 1)` intersects ANY
    /// dirty tile in the final dirty set, EVERY tile of `b` itself is guaranteed dirty.
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_dilate_blurs_fixed_point_chained_soundness() {
        let (w, h) = (125u32, 120u32); // 2x2 non-multiple-of-64 grid (total = 4 tiles, 75% limit = 3)
        let mut grid = TileGrid::new(w, h);
        // Arbitrary initial dirty-tile subset (covers all 2^4 bitmasks across both X and Y).
        grid.bits[0] = kani::any::<u64>() & 0b11;
        grid.bits[1] = kani::any::<u64>() & 0b11;
        grid.tight_valid = false;
        let init_bits = [grid.bits[0], grid.bits[1]];

        let b1: [u32; 4] = [kani::any(), kani::any(), kani::any(), kani::any()];
        let r1: u32 = kani::any();
        let b2: [u32; 4] = [kani::any(), kani::any(), kani::any(), kani::any()];
        let r2: u32 = kani::any();

        let orig = [(b1, r1), (b2, r2)];
        let mut work = orig;
        let partial = grid.dilate_blurs_fixed_point(&mut work, 0.75);

        // Monotonicity: initially dirty tiles are never cleared.
        assert!((grid.bits[0] & init_bits[0]) == init_bits[0]);
        assert!((grid.bits[1] & init_bits[1]) == init_bits[1]);

        if partial {
            assert!(grid.dirty_tile_count() < 3);
            let tx: usize = kani::any();
            let ty: usize = kani::any();
            kani::assume(tx < 2 && ty < 2);

            for &(b, r) in &orig {
                let halo = TileGrid::inflate_rect(b, r.saturating_add(1), w, h);
                if grid.intersects_rect(halo) {
                    let x0 = b[0].min(w);
                    let y0 = b[1].min(h);
                    let x1 = b[0].saturating_add(b[2]).min(w);
                    let y1 = b[1].saturating_add(b[3]).min(h);
                    if x0 < x1 && y0 < y1 {
                        let bx0 = (x0 / TileGrid::TILE_SIZE) as usize;
                        let bx1 = ((x1 - 1) / TileGrid::TILE_SIZE) as usize;
                        let by0 = (y0 / TileGrid::TILE_SIZE) as usize;
                        let by1 = ((y1 - 1) / TileGrid::TILE_SIZE) as usize;
                        if (bx0..=bx1).contains(&tx) && (by0..=by1).contains(&ty) {
                            assert!(grid.is_tile_dirty(tx as u32, ty as u32));
                        }
                    }
                }
            }
        }
    }

    /// Proves `dilate_for_blur` and `dilate_blurs_fixed_point` never panic or overflow on zero
    /// dimensions `(0, 0)` / `(0, 64)` with arbitrary `u32::MAX` radii/rects.
    #[kani::proof]
    #[kani::unwind(4)]
    fn proof_dilate_for_blur_hostile_zero_never_panic() {
        let r: [u32; 4] = [kani::any(), kani::any(), kani::any(), kani::any()];
        let blur_px: u32 = kani::any();
        let b: [u32; 4] = [kani::any(), kani::any(), kani::any(), kani::any()];
        let br: u32 = kani::any();
        let mut g0 = TileGrid::new(0, 0);
        g0.mark_rect(r);
        g0.dilate_for_blur(blur_px);
        let mut blurs0 = [(b, br)];
        assert!(g0.dilate_blurs_fixed_point(&mut blurs0, 0.75));
        let mut g1 = TileGrid::new(0, 64);
        g1.mark_rect(r);
        g1.dilate_for_blur(blur_px);
        let mut blurs1 = [(b, br)];
        assert!(g1.dilate_blurs_fixed_point(&mut blurs1, 0.75));
    }

    /// Proves `dilate_for_blur` never panics or overflows on non-multiple boundary dimensions
    /// `(63, 65)` with arbitrary `u32::MAX` radii and hostile rects.
    #[kani::proof]
    #[kani::unwind(4)]
    fn proof_dilate_for_blur_hostile_partial_tile_never_panic() {
        let r: [u32; 4] = [kani::any(), kani::any(), kani::any(), kani::any()];
        let blur_px: u32 = kani::any();
        let mut grid = TileGrid::new(63, 65);
        grid.mark_rect(r);
        grid.dilate_for_blur(blur_px);
    }
}
