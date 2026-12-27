#![deny(unsafe_code)]
//! `morf-gpu`: 32-byte SSBO Linear-Light SDF Primitives, OKLab Color Ramp Atlas,
//! Glyph/Path Encoders, and Linear-Light CPU Compositor.

pub mod clip_cells;
pub mod compositor;
pub mod effects;
pub mod fill;
pub mod glyph;
pub mod path;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod pool;
pub mod stroke;
pub use compositor::{
    BlendMode, BlurRegion, ClipMask, HdrPresentConfig, LinearFramebuffer, backdrop_blur_region,
    backdrop_effect_region, blend_premul, linear_to_srgb, mask_clip_rect,
};
pub use effects::{
    BlurPlan, ColorMatrix, EffectFn, EffectOp, EffectShaderDesc, blur_reach_px, fold_effects,
    run_effect_chain, sample_bilerp, wrap_idx,
};

use core::f32::consts::{PI, TAU};
use morf_theme::LinearRgba;

/// Most records (path tiles) or spans (columns) a primitive counts in its 16-bit parameter. A larger count
/// writes `WIDE_COUNT` there and puts the count in a [`wide_header`] where the list starts; the list follows it.
/// Nothing is ever cut short, so there is no cap to fall back on.
pub const WIDE_COUNT: u32 = 0xffff;

/// The vec4 a list of `count >= WIDE_COUNT` records or spans starts with: `[count, 0, 0, 0]` (exact as f32
/// up to 2^24, far beyond any style buffer).
#[must_use]
pub const fn wide_header(count: u32) -> [f32; 4] {
    [count as f32, 0.0, 0.0, 0.0]
}

/// Primitive kind tag stored in bits `0..8` of `GpuPrimitive::kind_flags_radius`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimitiveKind {
    Quad = 0,
    Arc = 1,
    Glyph = 2,
    Backdrop = 3,
    Shadow = 4,
    LayerBlit = 5,
    Shape = 6,
    Path = 7,
    Columns = 8,
    Image = 9,
    Shader = 10,
    Stroke = 11,
}

impl PrimitiveKind {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Quad),
            1 => Some(Self::Arc),
            2 => Some(Self::Glyph),
            3 => Some(Self::Backdrop),
            4 => Some(Self::Shadow),
            5 => Some(Self::LayerBlit),
            6 => Some(Self::Shape),
            7 => Some(Self::Path),
            8 => Some(Self::Columns),
            9 => Some(Self::Image),
            10 => Some(Self::Shader),
            11 => Some(Self::Stroke),
            _ => None,
        }
    }
}

/// Exact 32-byte GPU primitive (7.5x smaller than legacy MORF's 240-byte `Instance`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GpuPrimitive {
    pub rect_px: [f32; 4],
    pub kind_flags_radius: u32,
    pub style_id: u32,
    pub clip_id: u32,
    pub payload: f32,
}
const _: () = assert!(core::mem::size_of::<GpuPrimitive>() == 32);

/// What a custom fill shader (morf-shade `Input`) reads at one pixel centre: `local` px from the rect's top
/// left, `size` px, `uv` 0..1, `sdf` px to the rounded rect, analytic `coverage`, `time` s, `scale` device px per
/// logical px. Both renderers build it the same way: [`LinearFramebuffer::composite_shader`] and the SPIR-V prelude.
/// Immutable 1D or 2D `f32` grid (waveform, spectrum, LUT) sampled via `sample_data(uv)`.
/// Give live updating buffers a stable `id` via [`Self::with_id`] so the GPU data atlas updates the slot in place.
#[derive(Debug, Clone)]
pub struct ShaderData {
    id: u64,
    values: std::sync::Arc<[f32]>,
    size: [u32; 2],
    hash: u64,
}

impl ShaderData {
    #[must_use]
    pub fn new_1d(values: &[f32]) -> Self {
        let h = hash_f32_grid(values, [values.len() as u32, 1]);
        Self::build(h, values, [values.len() as u32, 1], h)
    }
    #[must_use]
    pub fn new_2d(values: &[f32], size: [u32; 2]) -> Self {
        let h = hash_f32_grid(values, size);
        Self::build(h, values, size, h)
    }
    #[must_use]
    pub fn with_id(id: u64, values: &[f32], size: [u32; 2]) -> Self {
        let h = hash_f32_grid(values, size);
        Self::build(id, values, size, h)
    }
    /// Builds a keyed [`ShaderData`] from an owned `Vec<f32>`, converting it directly via
    /// `Arc::from(Vec<f32>)` and avoiding an extra caller-side slice clone.
    #[must_use]
    pub fn with_id_owned(id: u64, mut values: Vec<f32>, size: [u32; 2]) -> Self {
        let h = hash_f32_grid(&values, size);
        let need = (size[0] as usize).saturating_mul(size[1] as usize);
        if values.len() >= need && need > 0 {
            values.truncate(need);
            Self {
                id,
                values: std::sync::Arc::from(values),
                size,
                hash: h,
            }
        } else {
            Self {
                id,
                values: std::sync::Arc::from([]),
                size: [0, 0],
                hash: h,
            }
        }
    }
    fn build(id: u64, values: &[f32], size: [u32; 2], hash: u64) -> Self {
        let need = (size[0] as usize).saturating_mul(size[1] as usize);
        let slice = values.get(..need).unwrap_or(&[]);
        let sz = if slice.len() == need && need > 0 {
            size
        } else {
            [0, 0]
        };
        Self {
            id,
            values: std::sync::Arc::from(slice),
            size: sz,
            hash,
        }
    }
    #[inline]
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }
    #[inline]
    #[must_use]
    pub fn values(&self) -> &[f32] {
        &self.values
    }
    #[inline]
    #[must_use]
    pub const fn size(&self) -> [u32; 2] {
        self.size
    }
    #[inline]
    #[must_use]
    pub const fn content_hash(&self) -> u64 {
        self.hash
    }
}

impl PartialEq for ShaderData {
    fn eq(&self, o: &Self) -> bool {
        self.id == o.id
            && self.size == o.size
            && self.hash == o.hash
            && self.values.len() == o.values.len()
    }
}
impl Eq for ShaderData {}

fn hash_f32_grid(values: &[f32], size: [u32; 2]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |w: u64| {
        h = (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
    };
    mix(u64::from(size[0]) | (u64::from(size[1]) << 32));
    for &v in values {
        mix(u64::from(v.to_bits()));
    }
    h
}

/// Optional borrowed data/image/ramp tables passed into [`LinearFramebuffer::composite_shader`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ShaderResources<'a> {
    pub data: &'a [f32],
    pub data_size: [u32; 2],
    pub image: &'a [u8],
    pub image_size: [u32; 2],
    pub ramp: &'a [[f32; 4]],
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShaderInput<'a> {
    pub local: [f32; 2],
    pub size: [f32; 2],
    pub uv: [f32; 2],
    pub sdf: f32,
    pub coverage: f32,
    pub time: f32,
    pub scale: f32,
    pub pointer: [f32; 2],
    pub hovered: f32,
    pub radii: [f32; 4],
    pub data: &'a [f32],
    pub data_size: [u32; 2],
    pub image: &'a [u8],
    pub image_size: [u32; 2],
    pub ramp: &'a [[f32; 4]],
}

/// A custom fill's per-pixel CPU route (morf-shade generated Rust): premultiplied linear RGBA before coverage.
pub type ShaderFn = fn(&ShaderInput<'_>, &[f32]) -> [f32; 4];

/// The radius a [`GpuPrimitive::shader`] carries (Q8.8), so the CPU route uses the same one.
#[must_use]
pub fn shader_radius(radius_px: f32) -> f32 {
    (if radius_px.is_finite() {
        radius_px.clamp(0.0, 255.996)
    } else {
        0.0
    } * 256.0)
        .round()
        / 256.0
}

const ARC_FLAG_ROUND_CAPS: u32 = 1 << 8;
const ARC_FLAG_GRADIENT: u32 = 2 << 8;
const ARC_FLAG_PACKED_ANGLES: u32 = 4 << 8;
const ARC_FLAG_WEDGE: u32 = 8 << 8;
const PATH_FLAG_STROKE: u32 = 1 << 8;
const PATH_FLAG_EVEN_ODD: u32 = 2 << 8;
const PATH_FLAG_PERSISTENT: u32 = 4 << 8;
const STROKE_FLAG_PERSISTENT: u32 = 64 << 8;
const COLUMNS_FLAG_GRAPH_FILL: u32 = 1 << 8;
const SHADOW_FLAG_INSET: u32 = 1 << 8;

/// How `quad.frag` kind 7 evaluates a [`path::PathTile`]'s records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathTileMode {
    NonZero,
    EvenOdd,
    Stroke,
}

impl From<morf_geometry::vector::FillRule> for PathTileMode {
    #[inline]
    fn from(rule: morf_geometry::vector::FillRule) -> Self {
        match rule {
            morf_geometry::vector::FillRule::NonZero => Self::NonZero,
            morf_geometry::vector::FillRule::EvenOdd => Self::EvenOdd,
        }
    }
}

impl GpuPrimitive {
    #[inline]
    pub const fn kind(&self) -> Option<PrimitiveKind> {
        PrimitiveKind::from_u8((self.kind_flags_radius & 0xff) as u8)
    }

    /// Blend mode stored in the top 4 bits of `clip_id` (0 = `SrcOver`, leaving `clip_id` unchanged by default).
    #[inline]
    #[must_use]
    pub const fn blend(&self) -> BlendMode {
        match BlendMode::from_u8(((self.clip_id >> 28) & 0xf) as u8) {
            Some(b) => b,
            None => BlendMode::SrcOver,
        }
    }

    /// Stamps `blend` into the top 4 bits of `clip_id`, preserving the 28-bit clip style index.
    #[inline]
    #[must_use]
    pub const fn with_blend(mut self, blend: BlendMode) -> Self {
        self.clip_id = (self.clip_id & 0x0fff_ffff) | ((blend as u32) << 28);
        self
    }

    /// One glyph outline drawn over `rect_px`: the glyph's font-unit bounds placed at its pen origin and scaled
    /// by its style's `border_linear[0]` (px per font unit), padded 1 px. `base` is its first texel in the
    /// [`glyph::GlyphCurves`] texture; the style's `fill_linear` is its colour.
    #[must_use]
    pub fn glyph(rect_px: [f32; 4], base: u32, style_id: u32, clip_id: u32) -> Self {
        Self {
            rect_px,
            kind_flags_radius: PrimitiveKind::Glyph as u32,
            style_id,
            clip_id,
            payload: f32::from_bits(base),
        }
    }

    /// One [`path::PathTile`]: `records` (`count` of them, from style index `first`) shade `rect_px`
    /// under `mode` (`NonZero` / `EvenOdd` fill edges and runs, or `Stroke` capsules/joins; `count == 0` fills solid).
    /// From [`WIDE_COUNT`] records up, style `first` is the [`wide_header`] and the records follow it.
    #[must_use]
    pub fn path(
        rect_px: [f32; 4],
        first: u32,
        count: u32,
        mode: PathTileMode,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        let flags = match mode {
            PathTileMode::NonZero => 0,
            PathTileMode::EvenOdd => PATH_FLAG_EVEN_ODD,
            PathTileMode::Stroke => PATH_FLAG_STROKE,
        };
        Self {
            rect_px,
            kind_flags_radius: (PrimitiveKind::Path as u32) | flags | (count.min(WIDE_COUNT) << 16),
            style_id,
            clip_id,
            payload: f32::from_bits(first),
        }
    }

    /// A vertex-extruded stroked polyline/subpath (`stroke.vert` / `stroke.frag`): `rect_px` is its whole-pixel
    /// clipped device-px bounds `[x, y, w, h]`; `first_vec4` is the `vec4` index in the style buffer of its header
    /// `[miter_limit, width_or_neg1, point_count, seg_count]` followed by the cleaned vertices; `style_id` is its
    /// path paint. Flags (bits 8..16): bit 0 = union (`MAX`-blend scratch), bit 1 = closed, bits 2..4 = cap,
    /// bits 4..6 = join, bit 6 = persistent `Records` SSBO (binding 6).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn stroke(
        rect_px: [f32; 4],
        first_vec4: u32,
        segs: u32,
        closed: bool,
        union: bool,
        cap: u8,
        join: u8,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        let flags = u32::from(union)
            | (u32::from(closed) << 1)
            | ((u32::from(cap) & 3) << 2)
            | ((u32::from(join) & 3) << 4);
        Self {
            rect_px,
            kind_flags_radius: (PrimitiveKind::Stroke as u32)
                | (flags << 8)
                | (segs.min(WIDE_COUNT) << 16),
            style_id,
            clip_id,
            payload: f32::from_bits(first_vec4),
        }
    }

    /// Like [`Self::stroke`], but `first_vec4` names a `vec4` index in the persistent `DEVICE_LOCAL` `Records` SSBO
    /// (binding 6) rather than the per-frame `Styles` SSBO (binding 1), and `style_id`'s `specular_linear[2..4]`
    /// carries the `[dx, dy]` device-px shift added to every vertex.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn stroke_persistent(
        rect_px: [f32; 4],
        first_vec4: u32,
        segs: u32,
        closed: bool,
        union: bool,
        cap: u8,
        join: u8,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        let mut p = Self::stroke(
            rect_px, first_vec4, segs, closed, union, cap, join, style_id, clip_id,
        );
        p.kind_flags_radius |= STROKE_FLAG_PERSISTENT;
        p
    }

    /// Like [`Self::path`], but `first` names slots in the persistent `DEVICE_LOCAL` `Records` SSBO (binding 6)
    /// rather than the per-frame `Styles` SSBO (binding 1). `style_id`'s `specular_linear[2..4]` holds `[dx, dy]`.
    #[must_use]
    pub fn path_persistent(
        rect_px: [f32; 4],
        first: u32,
        count: u32,
        mode: PathTileMode,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        let mut p = Self::path(rect_px, first, count, mode, style_id, clip_id);
        p.kind_flags_radius |= PATH_FLAG_PERSISTENT;
        p
    }

    /// `n` column spans `[lo, hi, rms_lo, rms_hi]` (device px) stored as vec4s from vec4 index `first` of the style
    /// buffer, across `rect_px`; the style's fill paints `lo..hi` and its border colour `rms_lo..rms_hi`.
    /// From [`WIDE_COUNT`] spans up, vec4 `first` is the [`wide_header`] and the spans follow it.
    #[must_use]
    pub fn columns(rect_px: [f32; 4], first: u32, n: u32, style_id: u32, clip_id: u32) -> Self {
        Self {
            rect_px,
            kind_flags_radius: (PrimitiveKind::Columns as u32) | (n.min(WIDE_COUNT) << 16),
            style_id,
            clip_id,
            payload: f32::from_bits(first),
        }
    }

    /// Bipolar trapezoidal `GraphFill` across `rect_px`: `n` sample Y values (device px) packed 4 per vec4 starting
    /// at vec4 index `first` (with [`wide_header`] when `n >= WIDE_COUNT`); `style_id` holds `fill_pos`, `fill_neg`,
    /// and `[baseline_px, 0, 0, 0]`.
    #[must_use]
    pub fn graph_fill(rect_px: [f32; 4], first: u32, n: u32, style_id: u32, clip_id: u32) -> Self {
        Self {
            rect_px,
            kind_flags_radius: (PrimitiveKind::Columns as u32)
                | COLUMNS_FLAG_GRAPH_FILL
                | (n.min(WIDE_COUNT) << 16),
            style_id,
            clip_id,
            payload: f32::from_bits(first),
        }
    }

    /// An SDF shape over `rect_px` (its AA margin included): the header style `header` holds `[border width, smooth-min k,
    /// plate count, squircle n]` and the border colour, then one style per plate `[centre, half size]` + corner radii;
    /// `style_id` is its path paint.
    #[must_use]
    pub fn shape(rect_px: [f32; 4], header: u32, style_id: u32, clip_id: u32) -> Self {
        Self {
            rect_px,
            kind_flags_radius: PrimitiveKind::Shape as u32,
            style_id,
            clip_id,
            payload: f32::from_bits(header),
        }
    }

    /// A custom fill over `rect_px` drawn by the frame's shader `slot` (bits 8..16): style `header` holds
    /// `[0, 0, 0, scale]` and the parameter vec4s follow it in the style buffer; `payload` is the time in s.
    #[must_use]
    pub fn shader(
        rect_px: [f32; 4],
        radius_px: f32,
        slot: u8,
        header: u32,
        clip_id: u32,
        time: f32,
    ) -> Self {
        let r_q8 = (shader_radius(radius_px) * 256.0) as u32;
        Self {
            rect_px,
            kind_flags_radius: (PrimitiveKind::Shader as u32)
                | (u32::from(slot) << 8)
                | (r_q8 << 16),
            style_id: header,
            clip_id,
            payload: time,
        }
    }

    /// Pack an instanced SDF arc / rotary ring (`start_rad` in `[-PI, PI]`, `sweep_rad` in `[-TAU, TAU]`).
    #[inline]
    pub fn arc(
        rect_px: [f32; 4],
        start_rad: f32,
        sweep_rad: f32,
        thickness_px: f32,
        round_caps: bool,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        Self::arc_ex(
            rect_px,
            start_rad,
            sweep_rad,
            thickness_px,
            round_caps,
            false,
            false,
            style_id,
            clip_id,
        )
    }

    /// Pack an instanced SDF arc with optional `path_paint` gradient (`gradient = true`).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn arc_paint(
        rect_px: [f32; 4],
        start_rad: f32,
        sweep_rad: f32,
        thickness_px: f32,
        round_caps: bool,
        gradient: bool,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        Self::arc_ex(
            rect_px,
            start_rad,
            sweep_rad,
            thickness_px,
            round_caps,
            gradient,
            false,
            style_id,
            clip_id,
        )
    }

    /// Pack an instanced filled circular pie wedge (`rect_px` centered on wedge with width/height `2 * radius`).
    #[inline]
    pub fn wedge(
        rect_px: [f32; 4],
        start_rad: f32,
        sweep_rad: f32,
        gradient: bool,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        Self::arc_ex(
            rect_px, start_rad, sweep_rad, 0.0, false, gradient, true, style_id, clip_id,
        )
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn arc_ex(
        rect_px: [f32; 4],
        start_rad: f32,
        sweep_rad: f32,
        thickness_px: f32,
        round_caps: bool,
        gradient: bool,
        wedge: bool,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        let (start_rad, sweep_rad) = (
            if start_rad.is_finite() {
                start_rad
            } else {
                0.0
            },
            if sweep_rad.is_finite() {
                sweep_rad
            } else {
                0.0
            },
        );
        let thick_q8 = ((if thickness_px.is_finite() {
            thickness_px.clamp(0.0, 255.996)
        } else {
            0.0
        }) * 256.0)
            .round() as u32;
        let flags = ARC_FLAG_PACKED_ANGLES
            | if round_caps { ARC_FLAG_ROUND_CAPS } else { 0 }
            | if gradient { ARC_FLAG_GRADIENT } else { 0 }
            | if wedge { ARC_FLAG_WEDGE } else { 0 };
        let start_q = (((start_rad / PI).clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0)
            .round()
            .clamp(0.0, 65535.0) as u32;
        let sweep_q = (16384.0 + (sweep_rad / TAU).clamp(-1.0, 1.0) * 15360.0)
            .round()
            .clamp(1024.0, 31744.0) as u32;
        Self {
            rect_px,
            kind_flags_radius: (PrimitiveKind::Arc as u32) | flags | (thick_q8 << 16),
            style_id,
            clip_id,
            payload: f32::from_bits((start_q & 0xffff) | ((sweep_q & 0xffff) << 16)),
        }
    }

    /// Unpack `(start_rad, sweep_rad, thickness_px, round_caps)` from an `Arc` primitive.
    #[inline]
    pub fn unpack_arc(&self) -> (f32, f32, f32, bool) {
        let bits = self.payload.to_bits();
        let start_rad = (((bits & 0xffff) as f32 / 65535.0) * 2.0 - 1.0) * PI;
        let sweep_rad = ((((bits >> 16) & 0xffff) as f32 - 16384.0) / 15360.0) * TAU;
        let thickness_px = (((self.kind_flags_radius >> 16) & 0xffff) as f32) / 256.0;
        (
            start_rad,
            sweep_rad,
            thickness_px,
            (self.kind_flags_radius & ARC_FLAG_ROUND_CAPS) != 0,
        )
    }

    /// Pack an analytical 2D `erf` drop or inset shadow primitive (zero blur passes).
    ///
    /// `styles[style_id]` holds `[color, box_ch, box_radii]`; when `inset` is true, `rect_px` is the
    /// element rect and `styles[style_id + 1].fill_linear` holds `elem_radii`.
    #[inline]
    pub fn shadow(
        rect_px: [f32; 4],
        sigma_px: f32,
        inset: bool,
        style_id: u32,
        clip_id: u32,
    ) -> Self {
        Self {
            rect_px,
            kind_flags_radius: (PrimitiveKind::Shadow as u32)
                | if inset { SHADOW_FLAG_INSET } else { 0 },
            style_id,
            clip_id,
            payload: if sigma_px.is_finite() {
                sigma_px.max(0.0)
            } else {
                0.0
            },
        }
    }

    /// Pack a backdrop blur over the whole-pixel `region` (see [`BlurRegion`]). Styles `style_id` (tint; clamped
    /// corner radii; `[centre, half size]` of the rounded rect) and `style_id + 1` (the blur window) must be adjacent.
    #[inline]
    #[must_use]
    pub fn backdrop(region: &BlurRegion, style_id: u32, clip_id: u32) -> Self {
        let [x0, y0, x1, y1] = region.pixels.map(|v| v as f32);
        Self {
            rect_px: [x0, y0, x1 - x0, y1 - y0],
            kind_flags_radius: PrimitiveKind::Backdrop as u32,
            style_id,
            clip_id,
            payload: region.radius as f32,
        }
    }
}

/// Resolved device-pixel geometry for an outset or inset rounded-rect shadow,
/// shared by the GPU encoder and CPU compositor so both renderers stay identical.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowGeom {
    /// Device-px quad bounding the shadow's painted area (`rect` for inset; expanded casting box for drop).
    pub bounds: [f32; 4],
    /// Casting (drop) or inner cutout (inset) center and half-size `[cx, cy, hx, hy]`.
    pub box_ch: [f32; 4],
    /// Casting or cutout clamped per-corner radii `[tl, tr, br, bl]`.
    pub box_radii: [f32; 4],
    /// Outer element clamped per-corner radii `[tl, tr, br, bl]` (used when `inset`).
    pub elem_radii: [f32; 4],
    /// Gaussian standard deviation in device pixels (`blur_px * 0.5`; `0.0` = crisp AA).
    pub sigma: f32,
}

impl ShadowGeom {
    /// Compute shared shadow geometry in device pixels, returning `None` on non-finite or collapsed inputs.
    pub fn new(
        rect: [f32; 4],
        radii: [f32; 4],
        offset: [f32; 2],
        blur_px: f32,
        spread_px: f32,
        inset: bool,
    ) -> Option<Self> {
        let [rx, ry, rw, rh] = rect;
        if ![rx, ry, rw, rh, offset[0], offset[1], blur_px, spread_px]
            .iter()
            .all(|v| v.is_finite())
            || rw <= 0.0
            || rh <= 0.0
        {
            return None;
        }
        let sigma = blur_px.max(0.0) * 0.5;
        let grow = if inset { -spread_px } else { spread_px };
        let (bx, by) = (rx + offset[0] - grow, ry + offset[1] - grow);
        let (bw, bh) = ((rw + 2.0 * grow).max(0.0), (rh + 2.0 * grow).max(0.0));
        if !inset && (bw <= 0.0 || bh <= 0.0) {
            return None;
        }
        let ((bhx, bhy), (ehx, ehy)) = ((bw * 0.5, bh * 0.5), (rw * 0.5, rh * 0.5));
        let clamp_r = |r: f32, max_r: f32| {
            if r.is_finite() {
                r.clamp(0.0, max_r)
            } else {
                0.0
            }
        };
        let box_radii = radii.map(|v| clamp_r(v + grow, bhx.min(bhy)));
        let elem_radii = radii.map(|v| clamp_r(v, ehx.min(ehy)));
        let bounds = if inset {
            rect
        } else {
            // `shadow_erf_box` clamps y to +/-3*sigma (exact zero past 3*sigma) and x decays to < 0.0014.
            let pad = if sigma <= 1e-4 {
                1.0
            } else {
                (3.0 * sigma).ceil().max(1.0)
            };
            [bx - pad, by - pad, bw + 2.0 * pad, bh + 2.0 * pad]
        };
        Some(Self {
            bounds,
            box_ch: [bx + bhx, by + bhy, bhx, bhy],
            box_radii,
            elem_radii,
            sigma,
        })
    }
}

/// 48-byte shared linear-light style record in SSBO.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GpuStyle {
    pub fill_linear: [f32; 4],
    pub border_linear: [f32; 4],
    pub specular_linear: [f32; 4],
}
const _: () = assert!(core::mem::size_of::<GpuStyle>() == 48);

/// 32-byte rounded clip record in SSBO.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GpuClip {
    pub rect_px: [f32; 4],
    pub radius: f32,
    pub _pad: [f32; 3],
}
const _: () = assert!(core::mem::size_of::<GpuClip>() == 32);

/// Width in texels of each baked OKLab ramp row in `ColorRampAtlas`.
pub const RAMP_WIDTH: usize = 256;

/// One stop in a multi-stop OKLab color ramp (`t` in `0.0..=1.0`, linear-light RGBA).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorStop {
    pub t: f32,
    pub color: LinearRgba,
}

impl ColorStop {
    #[inline]
    pub const fn new(t: f32, color: LinearRgba) -> Self {
        Self { t, color }
    }
}

/// Multi-stop OKLab 256-wide color ramp baker into `[f32; 4]` linear rows with deduplication,
/// frame-pinned LRU eviction, and dirty-row tracking.
#[derive(Debug, Default, Clone)]
pub struct ColorRampAtlas {
    pixels: Vec<[f32; 4]>,
    row_keys: Vec<Vec<(u32, [u32; 4])>>,
    row_used: Vec<u64>,
    dirty_rows: Vec<u32>,
    next_evict: u32,
    frame: u64,
    scratch_key: Vec<(u32, [u32; 4])>,
    scratch_geo: Vec<morf_geometry::vector::ColorStop>,
}

impl ColorRampAtlas {
    pub const MAX_ROWS: u32 = 256;
    pub fn new() -> Self {
        Self::default()
    }
    /// Advances the frame counter used to pin rows baked or reused during the current frame.
    ///
    /// Once called, [`Self::try_bake_ramp`] never evicts a row already used in the active frame,
    /// returning `None` if all [`Self::MAX_ROWS`] rows are pinned in the same frame.
    #[inline]
    pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        if self.frame == 0 {
            self.frame = 1;
        }
    }
    #[inline]
    pub fn row_count(&self) -> u32 {
        (self.pixels.len() / RAMP_WIDTH) as u32
    }
    #[inline]
    pub fn row_pixels(&self, row: u32) -> Option<&[[f32; 4]]> {
        let s = (row as usize).checked_mul(RAMP_WIDTH)?;
        self.pixels.get(s..s + RAMP_WIDTH)
    }
    #[inline]
    pub fn as_flat_slice(&self) -> &[[f32; 4]] {
        &self.pixels
    }
    #[inline]
    pub fn row_v(&self, row: u32) -> f32 {
        (row as f32 + 0.5) / (self.row_count().max(1) as f32)
    }
    #[inline]
    pub fn dirty_rows(&self) -> &[u32] {
        &self.dirty_rows
    }
    #[inline]
    pub fn take_dirty_rows(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.dirty_rows)
    }
    #[inline]
    pub fn drain_dirty_rows_into(&mut self, out: &mut Vec<u32>) {
        out.clear();
        if self.dirty_rows.is_empty() {
            return;
        }
        self.dirty_rows.sort_unstable();
        self.dirty_rows.dedup();
        out.extend_from_slice(&self.dirty_rows);
        self.dirty_rows.clear();
    }
    #[inline]
    pub fn clear_dirty(&mut self) {
        self.dirty_rows.clear();
    }

    fn prepare_stops(&mut self, stops: &[ColorStop]) {
        let fin = |v: f32, hi: f32| if v.is_finite() { v.clamp(0.0, hi) } else { 0.0 };
        self.scratch_geo.clear();
        self.scratch_geo
            .extend(stops.iter().map(|s| morf_geometry::vector::ColorStop {
                offset: fin(s.t, 1.0),
                rgba: [
                    fin(s.color.r, f32::INFINITY),
                    fin(s.color.g, f32::INFINITY),
                    fin(s.color.b, f32::INFINITY),
                    fin(s.color.a, 1.0),
                ],
            }));
        if self.scratch_geo.is_empty() {
            self.scratch_geo.push(morf_geometry::vector::ColorStop {
                offset: 0.0,
                rgba: [0.0; 4],
            });
        }
        self.scratch_geo
            .sort_by(|a, b| a.offset.total_cmp(&b.offset));
        self.scratch_key.clear();
        self.scratch_key.extend(
            self.scratch_geo
                .iter()
                .map(|s| (s.offset.to_bits(), s.rgba.map(f32::to_bits))),
        );
    }

    fn bake_row_pixels(&mut self, row_id: u32) {
        let base = (row_id as usize) * RAMP_WIDTH;
        for i in 0..RAMP_WIDTH {
            self.pixels[base + i] = morf_geometry::vector::Gradient::sample_stops(
                &self.scratch_geo,
                (i as f32) / ((RAMP_WIDTH - 1) as f32),
            );
        }
        if !self.dirty_rows.contains(&row_id) {
            self.dirty_rows.push(row_id);
        }
    }

    /// Bakes `stops` into an atlas row, deduplicating identical ramps and pinning rows used in the
    /// active frame (started by [`Self::begin_frame`]).
    ///
    /// When the atlas is full (`row_count() == MAX_ROWS`) and [`Self::begin_frame`] has been called,
    /// eviction selects the least-recently-used row from a prior frame and never evicts a row used in
    /// the current frame. Returns `None` without modifying any row or dirty list if all `MAX_ROWS`
    /// slots are already pinned in the current frame.
    pub fn try_bake_ramp(&mut self, stops: &[ColorStop]) -> Option<u32> {
        self.prepare_stops(stops);
        if let Some(existing) = self
            .row_keys
            .iter()
            .position(|k| k.as_slice() == self.scratch_key.as_slice())
        {
            self.row_used[existing] = self.frame;
            return Some(existing as u32);
        }
        let row_id = if self.row_count() < Self::MAX_ROWS {
            let id = self.row_count();
            self.pixels.resize(self.pixels.len() + RAMP_WIDTH, [0.0; 4]);
            self.row_keys.push(self.scratch_key.clone());
            self.row_used.push(self.frame);
            id
        } else if self.frame > 0 {
            let max_rows = Self::MAX_ROWS as usize;
            let start = (self.next_evict as usize) % max_rows;
            let mut victim: Option<(usize, u64)> = None;
            for offset in 0..max_rows {
                let idx = (start + offset) % max_rows;
                let used = self.row_used[idx];
                if used == self.frame {
                    continue;
                }
                let age = self.frame.wrapping_sub(used);
                if victim.is_none_or(|(_, best_age)| age > best_age) {
                    victim = Some((idx, age));
                }
            }
            let (idx, _) = victim?;
            let id = idx as u32;
            self.next_evict = (id + 1) % Self::MAX_ROWS;
            let slot = &mut self.row_keys[idx];
            slot.clear();
            slot.extend_from_slice(&self.scratch_key);
            self.row_used[idx] = self.frame;
            id
        } else {
            let id = self.next_evict;
            self.next_evict = (id + 1) % Self::MAX_ROWS;
            let slot = &mut self.row_keys[id as usize];
            slot.clear();
            slot.extend_from_slice(&self.scratch_key);
            self.row_used[id as usize] = self.frame;
            id
        };
        self.bake_row_pixels(row_id);
        Some(row_id)
    }

    /// Bakes `stops` into an atlas row, deduplicating identical ramps.
    ///
    /// Prefer [`Self::try_bake_ramp`] after [`Self::begin_frame`] for frame-pinned overflow
    /// handling. If all [`Self::MAX_ROWS`] slots are pinned in the active frame, this legacy
    /// wrapper falls back to round-robin eviction.
    pub fn bake_ramp(&mut self, stops: &[ColorStop]) -> u32 {
        if let Some(row_id) = self.try_bake_ramp(stops) {
            return row_id;
        }
        let id = self.next_evict;
        self.next_evict = (id + 1) % Self::MAX_ROWS;
        let slot = &mut self.row_keys[id as usize];
        slot.clear();
        slot.extend_from_slice(&self.scratch_key);
        self.row_used[id as usize] = self.frame;
        self.bake_row_pixels(id);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_primitive_bit_packing_roundtrip_for_glyphs_and_arcs() {
        assert_eq!(core::mem::size_of::<GpuPrimitive>(), 32);
        let g = GpuPrimitive::glyph([10.0, 20.0, 14.0, 18.0], 0x00ab_cdef, 7, 2);
        assert_eq!(
            (g.kind(), g.payload.to_bits(), g.style_id, g.clip_id),
            (Some(PrimitiveKind::Glyph), 0x00ab_cdef, 7, 2)
        );

        let arc = GpuPrimitive::arc(
            [4.0, 8.0, 64.0, 64.0],
            -2.356_194_5,
            4.712_389,
            5.5,
            true,
            3,
            0,
        );
        assert_eq!(arc.kind(), Some(PrimitiveKind::Arc));
        assert!(arc.payload.is_normal());
        let (start, sweep, thick, caps) = arc.unpack_arc();
        assert!(
            (start - (-2.356_194_5)).abs() < 1e-3
                && (sweep - 4.712_389).abs() < 1e-3
                && (thick - 5.5).abs() < 1e-2
                && caps
        );

        assert_eq!(
            GpuPrimitive::shadow([0.0, 0.0, 100.0, 60.0], 6.0, true, 1, 0).kind(),
            Some(PrimitiveKind::Shadow)
        );
        let nan_arc = GpuPrimitive::arc(
            [0.0, 0.0, 32.0, 32.0],
            f32::NAN,
            f32::NAN,
            f32::NAN,
            false,
            0,
            0,
        );
        let (ns, nw, nt, _) = nan_arc.unpack_arc();
        assert!(nan_arc.payload.is_normal() && ns.abs() < 1e-3 && nw.abs() < 1e-3 && nt == 0.0);
    }

    #[test]
    fn color_ramp_atlas_oklab_baking_dedup_and_dirty_tracking() {
        let mut atlas = ColorRampAtlas::new();
        let stops = [
            ColorStop::new(0.0, LinearRgba::new(0.05, 0.1, 0.85, 1.0)),
            ColorStop::new(0.5, LinearRgba::new(0.1, 0.8, 0.4, 1.0)),
            ColorStop::new(1.0, LinearRgba::new(0.95, 0.35, 0.05, 1.0)),
        ];
        let r0 = atlas.bake_ramp(&stops);
        assert_eq!(
            (r0, atlas.row_count(), atlas.dirty_rows()),
            (0, 1, &[0][..])
        );
        let row = atlas.row_pixels(r0).expect("row 0");
        assert_eq!(row.len(), RAMP_WIDTH);
        assert!(
            (row[0][2] - 0.85).abs() < 2e-2
                && (row[255][0] - 0.95).abs() < 2e-2
                && (atlas.row_v(0) - 0.5).abs() < 1e-6
        );

        assert_eq!(atlas.take_dirty_rows(), vec![0]);
        assert_eq!(atlas.bake_ramp(&[stops[2], stops[0], stops[1]]), r0);
        assert!(atlas.dirty_rows().is_empty() && atlas.row_count() == 1);

        let r1 = atlas.bake_ramp(&[
            ColorStop::new(0.0, LinearRgba::new(0.0, 0.0, 0.0, 1.0)),
            ColorStop::new(1.0, LinearRgba::new(1.0, 1.0, 1.0, 1.0)),
        ]);
        assert_eq!(
            (r1, atlas.row_count(), atlas.dirty_rows()),
            (1, 2, &[1][..])
        );
        for i in 0..ColorRampAtlas::MAX_ROWS + 8 {
            let v = (i as f32) / 512.0;
            let row_id = atlas.bake_ramp(&[ColorStop::new(0.0, LinearRgba::new(v, 0.0, 0.0, 1.0))]);
            assert!(row_id < ColorRampAtlas::MAX_ROWS);
        }
        assert_eq!(atlas.row_count(), ColorRampAtlas::MAX_ROWS);
    }

    #[test]
    fn color_ramp_atlas_frame_pinned_row_survives_animated_churn() {
        let mut atlas = ColorRampAtlas::new();
        let ramp_a = [
            ColorStop::new(0.0, LinearRgba::new(0.02, 0.08, 0.92, 1.0)),
            ColorStop::new(1.0, LinearRgba::new(0.92, 0.88, 0.04, 1.0)),
        ];
        atlas.begin_frame();
        let row_a = atlas
            .try_bake_ramp(&ramp_a)
            .expect("initial ramp A must fit");
        let expected_a = atlas
            .row_pixels(row_a)
            .expect("ramp A pixels must exist")
            .to_vec();

        for frame in 0..(ColorRampAtlas::MAX_ROWS + 64) {
            atlas.begin_frame();
            // Static ramp A is used earlier in the frame, before the animated ramp.
            let got_a = atlas
                .try_bake_ramp(&ramp_a)
                .expect("frame-pinned ramp A must hit");
            assert_eq!(got_a, row_a, "frame {frame}: ramp A changed row id");
            let v = ((frame + 1) as f32) / 1024.0;
            let anim_row = atlas
                .try_bake_ramp(&[
                    ColorStop::new(0.0, LinearRgba::new(v, 0.5, 0.25, 1.0)),
                    ColorStop::new(1.0, LinearRgba::new(0.25, v, 0.75, 1.0)),
                ])
                .expect("animated ramp must evict an older unused row");
            assert_ne!(
                anim_row, row_a,
                "frame {frame}: animated ramp evicted active row A mid-frame"
            );
            assert_eq!(
                atlas.row_pixels(row_a),
                Some(expected_a.as_slice()),
                "frame {frame}: ramp A pixels were corrupted mid-frame"
            );
        }
    }

    #[test]
    fn color_ramp_atlas_single_frame_overflow_returns_none_without_corrupting_rows() {
        let mut atlas = ColorRampAtlas::new();
        atlas.begin_frame();
        let mut snapshots = Vec::with_capacity(ColorRampAtlas::MAX_ROWS as usize);
        for i in 0..ColorRampAtlas::MAX_ROWS {
            let v = (i as f32) / (ColorRampAtlas::MAX_ROWS as f32);
            let row = atlas
                .try_bake_ramp(&[
                    ColorStop::new(0.0, LinearRgba::new(v, 0.1, 0.2, 1.0)),
                    ColorStop::new(1.0, LinearRgba::new(0.2, v, 0.9, 1.0)),
                ])
                .expect("first 256 ramps must fit");
            assert_eq!(row, i);
            snapshots.push(atlas.row_pixels(row).expect("row pixels").to_vec());
        }
        let dirty_before = atlas.dirty_rows().to_vec();

        // 257th distinct ramp in the same frame must fail cleanly without touching any row.
        let overflow = atlas.try_bake_ramp(&[
            ColorStop::new(0.0, LinearRgba::new(0.99, 0.99, 0.01, 1.0)),
            ColorStop::new(1.0, LinearRgba::new(0.01, 0.99, 0.99, 1.0)),
        ]);
        assert_eq!(overflow, None);
        assert_eq!(atlas.dirty_rows(), dirty_before.as_slice());
        for (i, expected) in snapshots.iter().enumerate() {
            assert_eq!(
                atlas.row_pixels(i as u32),
                Some(expected.as_slice()),
                "row {i} must remain unmodified after single-frame overflow"
            );
        }

        // Next frame unpins prior-frame rows so a new ramp can evict an older row cleanly.
        atlas.begin_frame();
        let next_row = atlas.try_bake_ramp(&[
            ColorStop::new(0.0, LinearRgba::new(0.99, 0.99, 0.01, 1.0)),
            ColorStop::new(1.0, LinearRgba::new(0.01, 0.99, 0.99, 1.0)),
        ]);
        assert!(
            next_row.is_some(),
            "new frame must allow evicting prior-frame rows"
        );
    }

    #[test]
    fn shader_data_with_id_owned_matches_with_id() {
        let vals = vec![0.25_f32, -0.5, 1.0, 0.0, 0.75, -1.0];
        let a = ShaderData::with_id(42, &vals, [3, 2]);
        let b = ShaderData::with_id_owned(42, vals.clone(), [3, 2]);
        assert_eq!(a, b);
        assert_eq!(a.values(), b.values());
        assert_eq!(a.size(), [3, 2]);
        assert_eq!(b.size(), [3, 2]);

        // Oversized vector truncates to exact grid size.
        let over_a = ShaderData::with_id(7, &vals, [2, 2]);
        let over_b = ShaderData::with_id_owned(7, vals.clone(), [2, 2]);
        assert_eq!(over_a, over_b);
        assert_eq!(over_a.values(), over_b.values());
        assert_eq!(over_b.values().len(), 4);

        // Undersized vector yields empty grid matching `with_id`.
        let under_a = ShaderData::with_id(9, &vals, [4, 2]);
        let under_b = ShaderData::with_id_owned(9, vals.clone(), [4, 2]);
        assert_eq!(under_a, under_b);
        assert!(under_b.values().is_empty());
        assert_eq!(under_b.size(), [0, 0]);

        // Zero-sized grid yields empty grid matching `with_id`.
        let zero_a = ShaderData::with_id(11, &vals, [0, 2]);
        let zero_b = ShaderData::with_id_owned(11, vals, [0, 2]);
        assert_eq!(zero_a, zero_b);
        assert!(zero_b.values().is_empty());
        assert_eq!(zero_b.size(), [0, 0]);
    }
}
