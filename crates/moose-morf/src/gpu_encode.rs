#![forbid(unsafe_code)]
//! Reusable [`ResolvedScene`] -> `(GpuPrimitive, GpuStyle, ColorRampAtlas)` encoder for `MorfEditor`.
//! Vector draws become path tiles (`PrimitiveKind::Path`: exact-area fills, capsule-SDF strokes) and column spans,
//! tiled once per geometry, scale and clip and re-emitted from that cache on later frames. Welds and inexact quads
//! (per-corner radii, squircles, wide borders, any gradient) become SDF shapes (`PrimitiveKind::Shape`), evaluated
//! per pixel as the CPU compositor does. Text is glyph outlines (`PrimitiveKind::Glyph`) read from the
//! [`GlyphCurves`] texture, which holds each glyph's curves once; the faceless fallback font is whole-pixel quads.
//! Nothing is rasterized on the CPU for the GPU. Clip rects ride in the style buffer (`clip_id` = style index + 1),
//! as do tile records.

use core::f32::consts::{PI, TAU};
use core::ops::Range;
use morf::font::placement::{
    FallbackLineMetrics, LineMetrics, PackedAxes, TextAlignMode, align_line_x, outline_for_render,
    resolve_glyph_face,
};
use morf::font::{FontFace, Segment, hint_px_from_q6};
use morf::geometry::Point;
use morf::geometry::vector::{
    Border, BorderAlign, Cap, Draw, FillRule, Gradient, Paint, Path, PathCmd, detect_circular_arc,
};
use morf::gpu::clip_cells::{CellBlock, CellClip, ClipCells};
use morf::gpu::glyph::{Curve, CurvesFull, GlyphCurveKey, GlyphCurves, GlyphSlot};
use morf::gpu::path::{PathTile, PathTiles};
use morf::gpu::stroke::{StrokeRun, StrokeScratch, clipped_stroke_rect};
use morf::gpu::{
    BlendMode, ColorMatrix, ColorRampAtlas, ColorStop, EffectOp, GpuPrimitive, GpuStyle,
    PathTileMode, PrimitiveKind, WIDE_COUNT, backdrop_blur_region, backdrop_effect_region,
    fold_effects, wide_header,
};
use morf::image::{Image, ImageFilter, ImageFormat, ImageStyle, fit_rect, resolve_nine_slice};
use morf::renderer::for_each_text_line;
use morf::text::quantize_subpixel_x;
use morf::theme::LinearRgba;
use morf::{PaintCmd, Rect, ResolvedScene};
use morf_hal_native::{GpuBackdrop, GpuEffectOp, GpuFrameEffects, GpuLayer, RecordArena, Split};

use crate::images::{DATA_TEXTURE_SIDE, DataSlots, ImageSlots};

/// One screen-space consumer of an image placed in `AtlasTextureId::IMAGES` (either an ordinary
/// `PaintCmd::Image` draw or a custom `PaintCmd::Shader` `.shader_image()`), used to project
/// GPU compute dirty subrects onto exact affected screen tiles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageConsumerRect {
    /// Clipped visible device-px screen rect `[x, y, w, h]`.
    pub screen_rect: [u32; 4],
    /// Unclipped device-px placement rect `[x, y, w, h]` when the consumer maps `[0..w] × [0..h]`
    /// linearly across the full image, or `None` when UV mapping is non-trivial/unknown
    /// (nine-slice, sub-rect crop, or custom `.shader_image()`), falling back conservatively to
    /// full `screen_rect` invalidation.
    pub map_rect: Option<[f32; 4]>,
    /// Source image dimensions `[w, h]` in texels.
    pub image_size: [u32; 2],
}

impl ImageConsumerRect {
    /// Projects an optional texel-space `dirty_rect` (`[x, y, w, h]`, clamped to `target_size`;
    /// `None` = conservative full target) into this consumer's visible device-px screen rect.
    #[must_use]
    pub fn project_dirty_rect(
        &self,
        dirty_rect: Option<[u32; 4]>,
        target_size: [u32; 2],
    ) -> Option<[u32; 4]> {
        if self.screen_rect[2] == 0 || self.screen_rect[3] == 0 {
            return None;
        }
        let Some([dx, dy, dw, dh]) = dirty_rect else {
            return Some(self.screen_rect);
        };
        let [tw, th] = target_size;
        if tw == 0 || th == 0 {
            return Some(self.screen_rect);
        }
        let cx0 = dx.min(tw);
        let cy0 = dy.min(th);
        let cx1 = dx.saturating_add(dw).min(tw);
        let cy1 = dy.saturating_add(dh).min(th);
        if cx1 <= cx0 || cy1 <= cy0 {
            return None;
        }
        let Some([mx, my, mw, mh]) = self.map_rect else {
            return Some(self.screen_rect);
        };
        if self.image_size != target_size
            || mw <= 0.0
            || mh <= 0.0
            || !mx.is_finite()
            || !my.is_finite()
            || !mw.is_finite()
            || !mh.is_finite()
        {
            return Some(self.screen_rect);
        }
        let exact_1to1 = (mw - tw as f32).abs() < 1e-3
            && (mh - th as f32).abs() < 1e-3
            && mx.fract() == 0.0
            && my.fract() == 0.0;
        let (pad_x, pad_y) = if exact_1to1 {
            (0.0, 0.0)
        } else {
            // Bilinear sampling (`quad.frag`) taps `fc = uv - 0.5`, so a dirty texel affects
            // screen coordinates up to half a source texel (`0.5 * scale`) past each edge.
            let scale_x = mw / tw as f32;
            let scale_y = mh / th as f32;
            (
                (0.5 * scale_x).ceil().max(1.0),
                (0.5 * scale_y).ceil().max(1.0),
            )
        };
        let u0 = cx0 as f32 / tw as f32;
        let u1 = cx1 as f32 / tw as f32;
        let v0 = cy0 as f32 / th as f32;
        let v1 = cy1 as f32 / th as f32;
        let sx0 = (mx + u0 * mw - pad_x).floor().max(0.0) as u32;
        let sy0 = (my + v0 * mh - pad_y).floor().max(0.0) as u32;
        let sx1 = (mx + u1 * mw + pad_x).ceil().max(0.0) as u32;
        let sy1 = (my + v1 * mh + pad_y).ceil().max(0.0) as u32;
        let rx0 = self.screen_rect[0];
        let ry0 = self.screen_rect[1];
        let rx1 = rx0.saturating_add(self.screen_rect[2]);
        let ry1 = ry0.saturating_add(self.screen_rect[3]);
        let ix0 = sx0.max(rx0);
        let iy0 = sy0.max(ry0);
        let ix1 = sx1.min(rx1);
        let iy1 = sy1.min(ry1);
        if ix1 > ix0 && iy1 > iy0 {
            Some([ix0, iy0, ix1 - ix0, iy1 - iy0])
        } else {
            None
        }
    }
}

/// Why a frame could not be drawn by the GPU primitives alone (the CPU pixmap is presented instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fallback {
    /// The frame's own glyphs do not fit the glyph curve texture, even emptied.
    GlyphCurves,
    /// The frame's own images do not fit the image texture, even emptied.
    Images,
    /// A CPU-only blend mode (such as `BlendMode::Overlay`) appeared in the frame.
    BlendMode,
    /// The frame's own shader data buffers do not fit the R32F data texture, even emptied.
    ShaderData,
    /// The frame names more than 256 distinct custom fill shaders (the primitive slot is a byte).
    Shaders,
    /// The frame uses more than [`ColorRampAtlas::MAX_ROWS`] distinct color ramps in one frame.
    ColorRamps,
}

impl Fallback {
    /// Every reason, in [`Self::index`] order.
    pub const ALL: [Self; 6] = [
        Self::GlyphCurves,
        Self::Images,
        Self::BlendMode,
        Self::ShaderData,
        Self::Shaders,
        Self::ColorRamps,
    ];
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Reusable encoder translating a `morf::ResolvedScene` into 32-byte `GpuPrimitive`s,
/// 48-byte `GpuStyle`s, and deduplicated OKLab `ColorRampAtlas` rows without per-frame reallocations.
type ClipEntry = ([f32; 4], u32, u32);
type SavedLayerClips = (u32, Vec<ClipEntry>);

#[derive(Debug, Default)]
pub struct GpuSceneEncoder {
    prims: Vec<GpuPrimitive>,
    styles: Vec<GpuStyle>,
    /// The scene's opaque whole-viewport background, cleared to rather than drawn (see [`Self::cover`]).
    cover: Option<[f32; 4]>,
    ramps: ColorRampAtlas,
    /// Device-px clip bbox, its `clip_id` (style index + 1), and nearest non-rect ancestor `clip_id` (`0` = rect-only).
    clip_stack: Vec<ClipEntry>,
    /// Active compositing blend mode for subsequent primitives.
    blend: BlendMode,
    stop_buf: Vec<ColorStop>,
    /// Set once the last [`Self::encode`] met a command the GPU primitives cannot draw.
    fallback: Option<Fallback>,
    /// Glyph outlines (font units) the GPU reads; uploaded by row as glyphs are added.
    curves: GlyphCurves,
    /// The curve texture filled during this encode (its earlier glyph prims are stale).
    curves_full: bool,
    curve_buf: Vec<Curve>,
    /// Plates of the shape being encoded: device-px rect and corner radii (reused, no per-frame allocation).
    plates: Vec<([f32; 4], [f32; 4])>,
    /// Device-px damage rects outside which [`Self::encode`] emits nothing (`cull_len == 0` encodes all).
    cull: [[f32; 4]; 16],
    cull_len: usize,
    tiler: PathTiles,
    strokes: StrokeScratch,
    /// Per-frame reusable scratch for unkeyed / transient dynamic stroke & polyline geometry.
    transient_records: Vec<GpuStyle>,
    transient_runs: Vec<StrokeRun>,
    /// Lightweight `(geom_hash, scale_bits) -> (distinct_frame_hits, last_frame)` tracker so
    /// animated unkeyed draws stay completely out of `cached`/`RecordArena`, while static unkeyed
    /// draws repeating for [`PROMOTE_AFTER_FRAMES`] frames promote into `cached`/`RecordArena`.
    unkeyed_seen: std::collections::HashMap<
        (u64, u32),
        (u32, u64),
        std::hash::BuildHasherDefault<WordHasher>,
    >,
    /// Local-origin cached vector draws (fills & strokes) in a stable slab indexed by `by_geom` / `by_drawing`.
    cached: Vec<Option<CachedGeo>>,
    free_cached: Vec<usize>,
    evict_cursor: usize,
    live_cached_count: usize,
    by_geom: std::collections::HashMap<u64, Vec<usize>, std::hash::BuildHasherDefault<WordHasher>>,
    by_drawing: std::collections::HashMap<
        (u64, u32, u32),
        (usize, u64),
        std::hash::BuildHasherDefault<WordHasher>,
    >,
    record_arena: RecordArena,
    persistent_records: bool,
    frame: u64,
    images: ImageSlots,
    /// Last encoded device-px screen consumers per image ID (ordinary `Image` draws and
    /// `.shader_image()` shaders) used for exact compute dirty-subrect tile invalidation.
    image_rects: Vec<(u64, ImageConsumerRect)>,
    /// Set whenever `image_rects` reaches its 512-consumer cap; forces conservative full-frame
    /// compute invalidation until a full (unculled) scene encode rebuilds complete consumer state.
    image_rects_overflowed: bool,
    /// An image did not fit the image texture during this encode.
    images_full: bool,
    /// A single image could not fit even an empty atlas (retrying cannot help).
    images_unfit: bool,
    data: DataSlots,
    /// A shader data buffer did not fit the R32F data texture during this encode, or any atlas reset on last encode.
    data_full: bool,
    data_unfit: bool,
    atlas_reset: bool,
    pending_atlas_reset: bool,
    /// The custom fill shaders this encode drew, by slot (`GpuPrimitive::shader`): id + SPIR-V/MSL/HLSL.
    shaders: Vec<morf_hal_native::GpuShader<'static>>,
    /// Custom effect shaders (`post.vert` + user SPIR-V) by slot (`GpuEffectOp::Custom::slot`).
    effect_shaders: Vec<morf_hal_native::GpuShader<'static>>,
    effect_ops: Vec<GpuEffectOp>,
    layers: Vec<GpuLayer>,
    layer_splits: Vec<Split>,
    backdrops: Vec<GpuBackdrop>,
    /// Active layer stack during encoding: `(layer_id, saved_clip_stack)`.
    layer_stack: Vec<SavedLayerClips>,
    culled_layer_depth: u32,
    /// Shaped lines by content hash, so a steady frame shapes (and allocates for) only text it has not drawn
    /// recently. Entries unused for [`SHAPE_KEEP_FRAMES`] frames are dropped.
    shapes: std::collections::HashMap<u64, Vec<ShapeEntry>>,
    /// Each keyed drawing's cull extent ([`ResolvedScene::keyed`]), so a culled encode skips a drawing it has seen
    /// in one rect test. Entries unused for [`SHAPE_KEEP_FRAMES`] frames are dropped.
    drawn: std::collections::HashMap<u64, DrawnExtent, std::hash::BuildHasherDefault<WordHasher>>,
    /// This encode's skipped runs: first command (after any cover) and count, in order.
    skips: Vec<(usize, usize)>,
    /// How many times the last encode ran `detect_circular_arc` (only on draws that survived clip and cull).
    arc_detects: usize,
    /// Reusable scratch buffers for `split_path_clip` so complex clips avoid per-frame allocations.
    clip_scratch_prims: Vec<GpuPrimitive>,
    clip_scratch_made: std::collections::HashMap<(CellBlock, bool), (CellClip, u32)>,
    clip_scratch_near: Vec<[f32; 4]>,
}

/// A keyed drawing's device-px extent at one scale: `Some(rect)` holds every rect its draws are culled by
/// (`None` inside: it draws nothing); `None` when a command is not a vector draw, so it is never skipped.
#[derive(Debug, Clone, Copy)]
struct DrawnExtent {
    scale_bits: u32,
    extent: Option<Option<[f32; 4]>>,
    used: u64,
}

/// Hashes a drawing id (a counter) in one folded multiply.
#[derive(Debug, Default)]
struct WordHasher(u64);
impl std::hash::Hasher for WordHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    #[inline]
    fn write_u32(&mut self, x: u32) {
        self.write_u64(u64::from(x));
    }
    #[inline]
    fn write_u64(&mut self, x: u64) {
        let m = u128::from(self.0 ^ x) * 0x9e37_79b9_7f4a_7c15;
        self.0 = (m as u64) ^ ((m >> 64) as u64);
    }
}

/// A shaped line and what it was shaped from: face, size, axes and text.
#[derive(Debug)]
struct ShapeEntry {
    face: u64,
    size: u32,
    axes: u64,
    features: Box<[([u8; 4], bool)]>,
    text: Box<str>,
    used: u64,
    glyphs: std::sync::Arc<[(usize, morf::font::ShapedGlyph)]>,
}
/// Frames a shaped line or promoted persistent geometry stays cached after it was last drawn.
const SHAPE_KEEP_FRAMES: u64 = 600;
/// Frames an unkeyed draw must repeat identically before promoting from the per-frame inline ring to `RecordArena`.
const PROMOTE_AFTER_FRAMES: u32 = 3;
/// Short grace window for unpromoted transient unkeyed draws (eliminates the 600-frame arena sawtooth).
const TRANSIENT_KEEP_FRAMES: u64 = 8;
/// Maximum slab slots inspected per frame by budgeted incremental eviction.
const INCREMENTAL_EVICT_BUDGET: usize = 32;
/// Maximum unclipped local fill extent (device px) tiled at local origin; larger fills tile viewport-clipped.
const MAX_LOCAL_FILL_EXTENT: f32 = 4096.0;
/// A path clip with at least this many edges is split into cells ([`ClipCells`]).
const CELL_CLIP_EDGES: usize = 48;

#[derive(Debug)]
enum CachedKind {
    Fill {
        tiles: Vec<PathTile>,
        mode: PathTileMode,
    },
    Stroke {
        runs: Vec<StrokeRun>,
    },
}

/// One local-origin vector draw's encoded tiles or stroke runs for one scale.
#[derive(Debug)]
struct CachedGeo {
    draw: Draw,
    norm: [f32; 2],
    scale_bits: u32,
    hash: u64,
    kind: CachedKind,
    records: Vec<GpuStyle>,
    arena_range: Option<Range<u32>>,
    can_persist: bool,
    hits: u32,
    used: u64,
}

impl GpuSceneEncoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Replaces the image atlas slots with `side` texels (before first use).
    pub fn set_image_side(&mut self, side: u32) {
        self.images = ImageSlots::new_side(side);
    }
    /// Routes cached path/stroke records through the persistent `DEVICE_LOCAL` `Records` SSBO (binding 6).
    /// Callers with `true` must pass `record_arena().pending_uploads()` to `GpuPresenter::submit_frame_records`
    /// and call [`Self::records_sent`] once dispatched.
    pub fn set_persistent_records(&mut self, on: bool) {
        if self.persistent_records == on {
            return;
        }
        self.cached.clear();
        self.free_cached.clear();
        self.evict_cursor = 0;
        self.live_cached_count = 0;
        self.unkeyed_seen.clear();
        self.by_geom.clear();
        self.by_drawing.clear();
        self.record_arena.clear();
        self.persistent_records = on;
    }
    #[inline]
    #[must_use]
    pub const fn persistent_records(&self) -> bool {
        self.persistent_records
    }
    /// Number of currently live cached geometry entries in the encoder slab.
    #[inline]
    #[must_use]
    pub const fn live_cached_geo_count(&self) -> usize {
        self.live_cached_count
    }
    #[inline]
    #[must_use]
    pub const fn record_arena(&self) -> &RecordArena {
        &self.record_arena
    }
    #[inline]
    pub fn records_sent(&mut self) {
        self.record_arena.mark_sent();
    }
    /// Whether the last [`Self::encode`] drew every visible command. When `false`, present the CPU pixmap.
    #[inline]
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.fallback.is_none()
    }
    /// Total internal `encode_once` passes executed over the encoder's lifetime.
    #[inline]
    #[must_use]
    pub const fn encode_passes(&self) -> u64 {
        self.frame
    }
    /// Why the last [`Self::encode`] was incomplete.
    #[inline]
    #[must_use]
    pub const fn fallback(&self) -> Option<Fallback> {
        self.fallback
    }
    /// Whether the last [`Self::encode`] reset any GPU atlas (promoting partial damage to a full frame).
    #[inline]
    #[must_use]
    pub const fn atlas_reset(&self) -> bool {
        self.atlas_reset
    }
    /// Whether an atlas reset is already queued for the next [`Self::encode`] call.
    #[inline]
    #[must_use]
    pub const fn has_pending_atlas_reset(&self) -> bool {
        self.pending_atlas_reset
    }
    #[inline]
    #[must_use]
    pub const fn glyph_curves(&self) -> &GlyphCurves {
        &self.curves
    }
    #[inline]
    #[must_use]
    pub const fn glyph_curves_mut(&mut self) -> &mut GlyphCurves {
        &mut self.curves
    }
    #[inline]
    #[must_use]
    pub fn prims(&self) -> &[GpuPrimitive] {
        &self.prims
    }
    /// How many commands the last encode passed over without looking at them: keyed drawings outside the cull.
    #[inline]
    #[must_use]
    pub fn skipped_commands(&self) -> usize {
        self.skips.iter().map(|r| r.1).sum()
    }
    /// How many draws reached `detect_circular_arc` during the last encode.
    #[inline]
    #[must_use]
    pub const fn arc_detect_calls(&self) -> usize {
        self.arc_detects
    }
    /// The last encode's opaque whole-viewport background, folded into the clear instead of drawn.
    #[inline]
    #[must_use]
    pub const fn cover(&self) -> Option<[f32; 4]> {
        self.cover
    }
    #[inline]
    #[must_use]
    pub fn styles(&self) -> &[GpuStyle] {
        &self.styles
    }
    /// The custom fill shaders the last encode's `Shader` primitives name, by slot (pass as `GpuFrame::shaders`).
    #[inline]
    #[must_use]
    pub fn shaders(&self) -> &[morf_hal_native::GpuShader<'static>] {
        &self.shaders
    }
    /// Layer, backdrop, and custom effect-shader tables for [`morf_hal_native::GpuPresenter::submit_frame_effects`].
    #[inline]
    #[must_use]
    pub fn effects(&self) -> GpuFrameEffects<'_> {
        GpuFrameEffects {
            effect_shaders: &self.effect_shaders,
            effect_ops: &self.effect_ops,
            layers: &self.layers,
            layer_splits: &self.layer_splits,
            backdrops: &self.backdrops,
        }
    }
    #[inline]
    #[must_use]
    pub const fn ramp_atlas(&self) -> &ColorRampAtlas {
        &self.ramps
    }
    #[inline]
    #[must_use]
    pub const fn ramp_atlas_mut(&mut self) -> &mut ColorRampAtlas {
        &mut self.ramps
    }
    /// The image texture's slots and staged uploads.
    #[inline]
    #[must_use]
    pub const fn images_mut(&mut self) -> &mut ImageSlots {
        &mut self.images
    }
    #[inline]
    #[must_use]
    pub const fn images(&self) -> &ImageSlots {
        &self.images
    }
    /// Last encoded device-px screen rect `[x, y, w, h]` for `image_id`, if visible in the scene.
    #[must_use]
    pub fn image_screen_rect(&self, image_id: u64) -> Option<[u32; 4]> {
        let mut out: Option<[u32; 4]> = None;
        for &(id, consumer) in &self.image_rects {
            if id != image_id {
                continue;
            }
            let r = consumer.screen_rect;
            out = Some(match out {
                None => r,
                Some(b) => {
                    let x = b[0].min(r[0]);
                    let y = b[1].min(r[1]);
                    let x1 = b[0].saturating_add(b[2]).max(r[0].saturating_add(r[2]));
                    let y1 = b[1].saturating_add(b[3]).max(r[1].saturating_add(r[3]));
                    [x, y, x1 - x, y1 - y]
                }
            });
        }
        out
    }

    /// Projects an optional texel-space `dirty_rect` (`[x, y, w, h]`, clamped to `image_size`;
    /// `None` = conservative full target) onto every visible screen-space consumer of `image_id`
    /// (both ordinary `Image` draws and `.shader_image()` shaders).
    ///
    /// Returns `None` when `image_id` has no known screen-space consumer (callers should escalate
    /// conservatively to `FrameDamage::Full`), or `Some(rects)` containing every affected device-px
    /// rect (which may be empty if the clamped subrect lies outside visible clip bounds).
    #[must_use]
    pub fn image_damage_rects(
        &self,
        image_id: u64,
        image_size: [u32; 2],
        dirty_rect: Option<[u32; 4]>,
    ) -> Option<Vec<[u32; 4]>> {
        if self.image_rects_overflowed {
            return None;
        }
        let mut found = false;
        let mut out = Vec::new();
        for &(id, consumer) in &self.image_rects {
            if id != image_id {
                continue;
            }
            found = true;
            if let Some(projected) = consumer.project_dirty_rect(dirty_rect, image_size)
                && !out.contains(&projected)
            {
                out.push(projected);
            }
        }
        found.then_some(out)
    }

    fn record_image_consumer(&mut self, img_id: u64, consumer: ImageConsumerRect) {
        if consumer.screen_rect[2] == 0 || consumer.screen_rect[3] == 0 {
            return;
        }
        if self.image_rects_overflowed {
            return;
        }
        if !self
            .image_rects
            .iter()
            .any(|&(id, existing)| id == img_id && existing == consumer)
        {
            if self.image_rects.len() >= 512 {
                self.image_rects_overflowed = true;
                return;
            }
            self.image_rects.push((img_id, consumer));
        }
    }
    #[inline]
    #[must_use]
    pub const fn data_mut(&mut self) -> &mut DataSlots {
        &mut self.data
    }
    #[inline]
    #[must_use]
    pub const fn data(&self) -> &DataSlots {
        &self.data
    }

    /// Limits the next [`Self::encode`] calls to commands that overlap `rect` (device px), so a partial-damage
    /// frame encodes and uploads only what its tiles can show. `None` encodes everything.
    pub fn set_cull(&mut self, rect: Option<[f32; 4]>) {
        if let Some(r) = rect {
            self.cull[0] = r;
            self.cull_len = 1;
        } else {
            self.cull_len = 0;
        }
    }
    /// Limits the next [`Self::encode`] calls to commands overlapping at least one rect in `rects` (device px),
    /// preserving exact L-shaped / disjoint tile culling without inflating to a full-screen bounding box.
    pub fn set_cull_rects(&mut self, rects: &[[f32; 4]]) {
        if rects.is_empty() {
            self.cull_len = 0;
        } else if rects.len() <= self.cull.len() {
            self.cull[..rects.len()].copy_from_slice(rects);
            self.cull_len = rects.len();
        } else {
            self.cull[0] = rects.iter().copied().reduce(union).unwrap_or([0.0; 4]);
            self.cull_len = 1;
        }
    }
    #[inline]
    fn overlaps_cull(&self, r: [f32; 4]) -> bool {
        self.cull_len == 0 || self.cull[..self.cull_len].iter().any(|&c| overlaps(r, c))
    }
    #[inline]
    fn culled(&self, r: [f32; 4]) -> bool {
        self.layer_stack.is_empty() && !self.overlaps_cull(r)
    }

    /// Clears encoded primitives, styles, and active clips while retaining backing capacities.
    pub fn clear(&mut self) {
        self.prims.clear();
        self.styles.clear();
        self.clip_stack.clear();
        self.shaders.clear();
        self.effect_shaders.clear();
        self.effect_ops.clear();
        self.layers.clear();
        self.layer_splits.clear();
        self.backdrops.clear();
        self.layer_stack.clear();
        self.culled_layer_depth = 0;
        self.blend = BlendMode::SrcOver;
        self.transient_records.clear();
        self.transient_runs.clear();
    }

    /// Drops all GPU-resident atlas, curve, and persistent-record caches so the next encode
    /// re-uploads everything whole into a freshly rebuilt native GPU device.
    pub fn reset_gpu_resources(&mut self) {
        self.curves.reset();
        self.ramps = ColorRampAtlas::default();
        self.images.reset();
        self.data.reset();
        self.image_rects.clear();
        self.image_rects_overflowed = false;
        self.cached.clear();
        self.free_cached.clear();
        self.evict_cursor = 0;
        self.live_cached_count = 0;
        self.unkeyed_seen.clear();
        self.by_geom.clear();
        self.by_drawing.clear();
        self.drawn.clear();
        self.shapes.clear();
        self.record_arena.clear();
        self.pending_atlas_reset = true;
    }

    /// Number of retained slab slots currently held in `cached` (for diagnostics & tests).
    #[inline]
    #[must_use]
    pub fn cached_geo_count(&self) -> usize {
        self.cached.iter().filter(|e| e.is_some()).count()
    }

    /// Emits an SDF arc / rotary knob ring primitive with HDR-capable linear RGBA fill (`RGB > 1.0` preserved).
    pub fn push_arc(
        &mut self,
        rect_px: [f32; 4],
        start_rad: f32,
        sweep_rad: f32,
        thickness_px: f32,
        round_caps: bool,
        linear_rgba: [f32; 4],
    ) {
        if !rect_px.iter().all(|v| v.is_finite()) || rect_px[2] <= 0.0 || rect_px[3] <= 0.0 {
            return;
        }
        if !thickness_px.is_finite()
            || thickness_px <= 0.0
            || !sweep_rad.is_finite()
            || sweep_rad.abs() <= 1e-6
        {
            return;
        }
        let sid = self.push_solid(linear_rgba);
        self.push_prim(GpuPrimitive::arc(
            rect_px,
            normalize_start_rad(start_rad),
            sweep_rad,
            thickness_px,
            round_caps,
            sid,
            0,
        ));
    }

    /// Emits an HDR-capable emissive solid rounded quad (`hdr_rgb_a` RGB channels may exceed `1.0` for Visage bloom).
    pub fn encode_emissive_quad(&mut self, rect_px: [f32; 4], radius_px: f32, hdr_rgb_a: [f32; 4]) {
        if !rect_px.iter().all(|v| v.is_finite()) || rect_px[2] <= 0.0 || rect_px[3] <= 0.0 {
            return;
        }
        let r_q8 = (if radius_px.is_finite() {
            radius_px.clamp(0.0, 255.996)
        } else {
            0.0
        } * 256.0)
            .round() as u32;
        let sid = self.push_solid(hdr_rgb_a);
        self.push_prim(GpuPrimitive {
            rect_px,
            kind_flags_radius: (PrimitiveKind::Quad as u32) | (r_q8 << 16),
            style_id: sid,
            clip_id: 0,
            payload: 0.0,
        });
    }

    /// Emits an HDR oscilloscope / audio visualizer polyline (round-capped oriented segment quads) from physical pixel points.
    pub fn push_audio_scope(
        &mut self,
        points_px: &[[f32; 2]],
        thickness_px: f32,
        hdr_rgba: [f32; 4],
    ) {
        if !thickness_px.is_finite() || thickness_px <= 0.0 {
            return;
        }
        let sid = self.push_solid(hdr_rgba);
        let clip_id = self.current_clip_blend();
        let area = self.cull[..self.cull_len]
            .iter()
            .copied()
            .reduce(union)
            .unwrap_or([-1e7, -1e7, 2e7, 2e7]);
        self.strokes.encode_points_px(
            points_px,
            thickness_px,
            Cap::Round,
            area,
            sid,
            clip_id,
            &mut self.styles,
            &mut self.prims,
        );
    }

    /// Encodes `scene` at physical `scale` into reusable primitive/style buffers.
    /// Pass `prepend_clear` on partial-damage tile passes (`LOAD_OP_LOAD`) so damaged tiles reset background cleanly.
    pub fn encode(
        &mut self,
        scene: &ResolvedScene,
        scale: f32,
        viewport: [u32; 2],
        prepend_clear: Option<[f32; 4]>,
    ) {
        // Uploads no frame carried (CPU presents) that grew past a whole texture: send the visible images/data whole instead.
        let mut reset = core::mem::take(&mut self.pending_atlas_reset);
        let image_side = self.images.side();
        if self.images.pending_bytes() > (image_side * image_side * 4) as usize {
            self.images.reset();
            reset = true;
        }
        if self.data.pending_bytes() > (DATA_TEXTURE_SIDE * DATA_TEXTURE_SIDE * 4) as usize {
            self.data.reset();
            reset = true;
        }
        let mut clear = prepend_clear;
        if reset && self.cull_len > 0 {
            self.set_cull(None);
            clear = None;
        }
        let (images_was_empty, data_was_empty) = (self.images.is_empty(), self.data.is_empty());
        self.encode_once(scene, scale, viewport, clear);
        let images_hopeless = self.images_full && (self.images_unfit || images_was_empty);
        let data_hopeless = self.data_full && (self.data_unfit || data_was_empty);
        if images_hopeless || data_hopeless {
            if self.images_full {
                self.images.reset();
                reset = true;
            }
            if self.data_full {
                self.data.reset();
                reset = true;
            }
            if self.fallback.is_none() {
                self.fallback = Some(if images_hopeless {
                    Fallback::Images
                } else {
                    Fallback::ShaderData
                });
            }
        } else if self.curves_full || self.images_full || self.data_full {
            // Start a full texture over with only this frame's glyphs, images or shader data (sent again whole).
            reset = true;
            if self.curves_full {
                self.curves.reset();
            }
            if self.images_full {
                self.images.reset();
            }
            if self.data_full {
                self.data.reset();
            }
            if self.cull_len > 0 {
                self.set_cull(None);
                clear = None;
            }
            self.encode_once(scene, scale, viewport, clear);
            if self.curves_full {
                self.fallback = Some(Fallback::GlyphCurves);
            } else if self.images_full {
                self.images.reset();
                self.fallback = Some(Fallback::Images);
            } else if self.data_full {
                self.data.reset();
                self.fallback = Some(Fallback::ShaderData);
            }
        }
        self.atlas_reset = reset;
    }

    fn encode_once(
        &mut self,
        scene: &ResolvedScene,
        scale: f32,
        viewport: [u32; 2],
        prepend_clear: Option<[f32; 4]>,
    ) {
        self.clear();
        self.images.begin_pass();
        if self.cull_len == 0 {
            self.image_rects.clear();
            self.image_rects_overflowed = false;
        }
        (
            self.fallback,
            self.curves_full,
            self.images_full,
            self.images_unfit,
            self.data_full,
            self.data_unfit,
            self.arc_detects,
        ) = (None, false, false, false, false, false, 0);
        self.images.begin_encode();
        self.data.begin_encode();
        self.ramps.begin_frame();
        self.frame += 1;
        let frame = self.frame;
        self.record_arena.reclaim(frame);
        self.evict_cached_budgeted(frame);
        if frame.is_multiple_of(TRANSIENT_KEEP_FRAMES) {
            self.unkeyed_seen
                .retain(|_, &mut (_, last)| frame.saturating_sub(last) < TRANSIENT_KEEP_FRAMES);
            if !self.by_drawing.is_empty() {
                self.by_drawing
                    .retain(|_, &mut (_, last)| frame.saturating_sub(last) < SHAPE_KEEP_FRAMES);
            }
        }
        if frame.is_multiple_of(SHAPE_KEEP_FRAMES) {
            self.shapes.retain(|_, v| {
                v.retain(|e| frame - e.used < SHAPE_KEEP_FRAMES);
                !v.is_empty()
            });
            self.drawn.retain(|_, d| frame - d.used < SHAPE_KEEP_FRAMES);
        }
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let vp = [0.0, 0.0, viewport[0] as f32, viewport[1] as f32];
        // A leading opaque, square-cornered solid quad over the whole viewport is the frame's clear colour: the
        // render pass clears to it (a full frame) or the tile clear paints it, and it is not drawn again.
        let mut cmds = scene.commands.as_slice();
        self.cover = None;
        if let Some(PaintCmd::Quad {
            rect,
            radius: [0.0, 0.0, 0.0, 0.0],
            fill: Some(Paint::Solid(c)),
            stroke: None,
            ..
        }) = cmds.first()
            && c[3] >= 1.0
            && rect.x * s <= 0.0
            && rect.y * s <= 0.0
            && (rect.x + rect.w) * s >= vp[2]
            && (rect.y + rect.h) * s >= vp[3]
        {
            (self.cover, cmds) = (Some(*c), &cmds[1..]);
        }
        if let Some(cc) = prepend_clear.map(|cc| self.cover.unwrap_or(cc))
            && cc[3] > 0.0
            && vp[2] > 0.0
            && vp[3] > 0.0
        {
            let sid = self.push_solid(cc);
            self.push_prim(GpuPrimitive {
                rect_px: vp,
                kind_flags_radius: PrimitiveKind::Quad as u32,
                style_id: sid,
                clip_id: 0,
                payload: 0.0,
            });
        }
        let first = scene.commands.len() - cmds.len();
        self.plan_skips(scene, first, s);
        let skips = std::mem::take(&mut self.skips);
        let (mut i, mut ki, mut next) = (0, 0usize, skips.iter().peekable());
        while let Some(cmd) = cmds.get(i) {
            if let Some(&(at, len)) = next.next_if(|r| r.0 == i)
                && self.layer_stack.is_empty()
            {
                i = at + len;
                continue;
            }
            i += 1;
            // A blend mode set inside a layer outlives it, culled or not.
            if self.culled_layer_depth > 0 && !matches!(cmd, PaintCmd::SetBlend(_)) {
                match cmd {
                    PaintCmd::PushLayer { .. } => self.culled_layer_depth += 1,
                    PaintCmd::PopLayer => self.culled_layer_depth -= 1,
                    _ => {}
                }
                continue;
            }
            match cmd {
                PaintCmd::SetBlend(m) => {
                    if m.gpu_supported() {
                        self.blend = *m;
                    } else {
                        self.fallback = Some(Fallback::BlendMode);
                    }
                }
                PaintCmd::PushClip(r) => self.push_clip(scaled_rect(*r, s), vp),
                PaintCmd::PushRoundedClip {
                    rect,
                    radius,
                    squircle_n,
                } => self.push_rounded_clip(
                    scaled_rect(*rect, s),
                    radius.map(|v| v * s),
                    *squircle_n,
                    vp,
                ),
                PaintCmd::PushPathClip { path, rule } => self.push_path_clip(
                    &morf::gpu::fill::path_edges(&path.transform(s, s, 0.0, 0.0)),
                    *rule,
                    vp,
                ),
                PaintCmd::PopClip => {
                    self.clip_stack.pop();
                }
                PaintCmd::Quad {
                    rect,
                    radius,
                    squircle_n,
                    fill,
                    stroke,
                } => {
                    let sr = scaled_rect(*rect, s);
                    if sr[2] <= 0.0 || sr[3] <= 0.0 {
                        continue;
                    }
                    let clip = self.clip(vp);
                    let padded = pad_rect(
                        sr,
                        1.0 + stroke.as_ref().map_or(0.0, |b| (b.width * s).max(0.0)),
                    );
                    if !overlaps(padded, clip) || self.culled(padded) {
                        continue;
                    }
                    if fill.is_none() && stroke.as_ref().is_none_or(|b| b.width <= 0.0) {
                        continue;
                    }
                    if !quad_exact(
                        *rect,
                        *radius,
                        *squircle_n,
                        fill.as_ref(),
                        stroke.as_ref(),
                        s,
                    ) {
                        let n = if squircle_n.is_finite() {
                            squircle_n.clamp(2.0, 8.0)
                        } else {
                            2.0
                        };
                        self.plates.clear();
                        self.plates
                            .push((sr, clamp_radii(*radius, sr[2], sr[3], s)));
                        self.push_shape(
                            0.0,
                            n,
                            fill.as_ref().unwrap_or(&CLEAR),
                            stroke.as_ref(),
                            s,
                            clip,
                        );
                        continue;
                    }
                    let avg_r = radius[0].max(0.0) * s;
                    let (border, bw_q4) =
                        stroke
                            .as_ref()
                            .filter(|b| b.width > 0.0)
                            .map_or(([0.0; 4], 0u32), |b| match b.paint {
                                Paint::Solid(c) => {
                                    (c, ((b.width * s).clamp(0.0, 15.9375) * 16.0).round() as u32)
                                }
                                Paint::Gradient(_) => ([0.0; 4], 0),
                            });
                    let (fill_linear, payload) = match fill {
                        Some(Paint::Solid(lin)) => (*lin, 0.0),
                        None if border[3] > 0.0 => ([0.0; 4], 0.0),
                        None => continue,
                        Some(Paint::Gradient(grad)) => {
                            let dir = match grad {
                                Gradient::Linear { start, end, .. } => u32::from(start.x == end.x),
                                _ => 3,
                            };
                            let stops = gradient_stops(grad);
                            (
                                gradient_peak_rgba(stops),
                                (self.bake_stops(stops) * 4 + dir + 1) as f32,
                            )
                        }
                    };
                    let r_q8 = (avg_r.clamp(0.0, 255.996) * 256.0).round() as u32;
                    let sid = self.push_style_tri(fill_linear, border, [0.0; 4]);
                    self.push_prim(GpuPrimitive {
                        rect_px: sr,
                        kind_flags_radius: (PrimitiveKind::Quad as u32)
                            | ((bw_q4 & 0xff) << 8)
                            | (r_q8 << 16),
                        style_id: sid,
                        clip_id: 0,
                        payload,
                    });
                }
                PaintCmd::TopSpecular {
                    rect,
                    radius,
                    color,
                } => {
                    let sr = scaled_rect(*rect, s);
                    if sr[2] <= 0.0
                        || sr[3] <= 0.0
                        || !overlaps(sr, self.clip(vp))
                        || self.culled(sr)
                    {
                        continue;
                    }
                    let r_q8 = (((radius[0] + radius[1] + radius[2] + radius[3]) * 0.25 * s)
                        .clamp(0.0, 255.996)
                        * 256.0)
                        .round() as u32;
                    let sid =
                        self.push_style_tri([0.0; 4], [0.0; 4], color.to_linear_rgba().to_array());
                    self.push_prim(GpuPrimitive {
                        rect_px: sr,
                        kind_flags_radius: (PrimitiveKind::Quad as u32) | (r_q8 << 16),
                        style_id: sid,
                        clip_id: 0,
                        payload: 0.0,
                    });
                }
                PaintCmd::Shadow {
                    rect,
                    radius,
                    offset,
                    blur,
                    spread,
                    color,
                    inset,
                } => {
                    let lin = color.to_linear_rgba().to_array();
                    if !lin[3].is_finite() || lin[3] <= 0.0 {
                        continue;
                    }
                    let Some(g) = morf::gpu::ShadowGeom::new(
                        scaled_rect(*rect, s),
                        radius.map(|r| r * s),
                        [offset[0] * s, offset[1] * s],
                        *blur * s,
                        *spread * s,
                        *inset,
                    ) else {
                        continue;
                    };
                    let padded = pad_rect(g.bounds, 1.0);
                    if !overlaps(padded, self.clip(vp)) || self.culled(padded) {
                        continue;
                    }
                    let sid = self.push_style_tri(lin, g.box_ch, g.box_radii);
                    if *inset {
                        self.styles
                            .push(style_tri(g.elem_radii, [0.0; 4], [0.0; 4]));
                    }
                    self.push_prim(GpuPrimitive::shadow(g.bounds, g.sigma, *inset, sid, 0));
                }
                PaintCmd::Draw(draw) => self.encode_draw(draw, [0.0, 0.0], None, false, s, vp),
                PaintCmd::Draws { draws, offset } => {
                    let cmd_idx = first + i - 1;
                    while scene.keyed.get(ki).is_some_and(|k| k.start < cmd_idx) {
                        ki += 1;
                    }
                    let drawing = scene
                        .keyed
                        .get(ki)
                        .filter(|k| k.start == cmd_idx && k.len == 1)
                        .map(|k| k.drawing);
                    for (draw_idx, draw) in draws.iter().enumerate() {
                        self.encode_draw(
                            draw,
                            *offset,
                            drawing.map(|d| (d, draw_idx as u32)),
                            true,
                            s,
                            vp,
                        );
                    }
                }
                PaintCmd::Shader {
                    rect,
                    radii,
                    shader,
                    params,
                    time,
                    pointer,
                    hovered,
                    data,
                    image,
                    ramp,
                } => {
                    let sr = scaled_rect(*rect, s);
                    let padded = pad_rect(sr, 1.0);
                    if sr[2] <= 0.0
                        || sr[3] <= 0.0
                        || !overlaps(padded, self.clip(vp))
                        || self.culled(padded)
                    {
                        continue;
                    }
                    let slot = shader_slot(
                        &mut self.shaders,
                        shader.id,
                        shader.spirv,
                        shader.msl,
                        shader.hlsl,
                    );
                    // The slot is a byte: a frame of more than 256 distinct shaders cannot be complete.
                    let Ok(slot) = u8::try_from(slot) else {
                        self.shaders.pop();
                        self.fallback = Some(Fallback::Shaders);
                        continue;
                    };
                    let (mut data_rect, mut img_rect, mut ramp_info) =
                        ([0.0f32; 4], [0.0f32; 4], [0.0f32; 4]);
                    if shader.extended {
                        if let Some(d) = data
                            && let [dw, dh] = d.size()
                            && dw > 0
                            && dh > 0
                        {
                            if dw > DATA_TEXTURE_SIDE || dh > DATA_TEXTURE_SIDE {
                                (self.data_full, self.data_unfit) = (true, true);
                            } else if !self.data_full {
                                if let Some(at) = self.data.place(d) {
                                    data_rect = [at[0] as f32, at[1] as f32, dw as f32, dh as f32];
                                } else {
                                    self.data_full = true;
                                }
                            }
                        }
                        if let Some(img) = image {
                            let t = img.texels();
                            if t.format() == ImageFormat::Rgba8 {
                                let [iw, ih] = t.size();
                                if iw > 0 && ih > 0 {
                                    if iw > self.images.side() || ih > self.images.side() {
                                        (self.images_full, self.images_unfit) = (true, true);
                                    } else if !self.images_full {
                                        if let Some(at) = self.images.place(&t) {
                                            img_rect =
                                                [at[0] as f32, at[1] as f32, iw as f32, ih as f32];
                                            let img_id = t.id();
                                            let vis = intersect(sr, self.clip(vp));
                                            let screen_r =
                                                clamp_u32_rect(vis, [vp[2] as u32, vp[3] as u32]);
                                            // Custom shaders may sample `img_rect` with arbitrary
                                            // UVs, so register conservative full-element bounds
                                            // (`map_rect: None`) in the unified consumer map.
                                            self.record_image_consumer(
                                                img_id,
                                                ImageConsumerRect {
                                                    screen_rect: screen_r,
                                                    map_rect: None,
                                                    image_size: [iw, ih],
                                                },
                                            );
                                        } else {
                                            self.images_full = true;
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(stops) = ramp
                            && !stops.is_empty()
                        {
                            ramp_info = [self.bake_stops(stops) as f32, 1.0, 0.0, 0.0];
                        }
                    }
                    let header = self.styles.len() as u32;
                    let ext_hdr = [
                        [
                            pointer[0] * s,
                            pointer[1] * s,
                            f32::from(u8::from(*hovered)),
                            s,
                        ],
                        radii.map(|v| v * s),
                        data_rect,
                        img_rect,
                        ramp_info,
                    ];
                    let compact_hdr = [[0.0, 0.0, 0.0, s]];
                    let hdr: &[[f32; 4]] = if shader.extended {
                        &ext_hdr
                    } else {
                        &compact_hdr
                    };
                    self.push_vec4s(hdr.iter().copied().chain(pack_f32_vec4s(params)));
                    self.push_prim(GpuPrimitive::shader(
                        sr,
                        radii[0] * s,
                        slot,
                        header,
                        0,
                        *time,
                    ));
                }
                PaintCmd::Image { rect, image, style } => {
                    self.encode_image([rect.x, rect.y, rect.w, rect.h], image, style, s, vp)
                }
                PaintCmd::Weld {
                    plates,
                    k,
                    fill,
                    stroke,
                } => {
                    if !k.is_finite() {
                        continue;
                    }
                    let clip = self.clip(vp);
                    self.plates.clear();
                    self.plates.extend(
                        plates
                            .iter()
                            .filter(|(r, rad)| r.w > 0.0 && r.h > 0.0 && rad.is_finite())
                            .map(|(r, rad)| {
                                let sr = scaled_rect(*r, s);
                                (sr, [(rad * s).clamp(0.0, sr[2].min(sr[3]) * 0.5); 4])
                            }),
                    );
                    self.push_shape(
                        (k * s).max(0.0),
                        2.0,
                        &Paint::Solid(fill.to_linear_rgba().to_array()),
                        stroke.as_ref(),
                        s,
                        clip,
                    );
                }
                PaintCmd::Text {
                    rect,
                    text,
                    size_px,
                    color,
                    font,
                    weight,
                    axes,
                    features,
                    align,
                    max_lines,
                    wrap,
                } => {
                    self.encode_text(
                        scaled_rect(*rect, s),
                        text,
                        (*size_px * s).max(1.0),
                        color.to_linear_rgba().to_array(),
                        font.as_deref(),
                        *weight,
                        axes,
                        features,
                        (*align).into(),
                        false,
                        *max_lines,
                        *wrap,
                        vp,
                    );
                }
                PaintCmd::BackdropBlur {
                    rect,
                    radius,
                    blur_px,
                    tint,
                } => {
                    let sigma = (*blur_px * s).max(0.0);
                    let op = [EffectOp::Blur { radius: sigma }];
                    self.encode_backdrop_cmd(
                        *rect,
                        *radius,
                        *tint,
                        s,
                        viewport,
                        if sigma > 0.0 { &op[..] } else { &[] },
                        Some(sigma),
                        0.0,
                    );
                }
                PaintCmd::BackdropEffect {
                    rect,
                    radius,
                    effects,
                    tint,
                } => {
                    let ops = effects.to_ops(s);
                    self.encode_backdrop_cmd(
                        *rect,
                        *radius,
                        *tint,
                        s,
                        viewport,
                        &ops,
                        None,
                        effects.reach_px(s),
                    );
                }
                PaintCmd::PushLayer {
                    bounds,
                    opacity,
                    blend,
                    mask,
                    effects,
                } => {
                    let (reach, sb) = (effects.reach_px(s), scaled_rect(*bounds, s));
                    if self.culled(pad_rect(sb, reach)) {
                        self.culled_layer_depth = 1;
                        continue;
                    }
                    let rect = clamp_u32_rect(pad_rect(sb, reach), viewport);
                    let ops = effects.to_ops(s);
                    let (effects_start, effects_len, tail_matrix_vec4) = self.pack_effect_ops(&ops);
                    let mask_vec4 = mask.as_ref().map(|m| {
                        let sm = if (s - 1.0).abs() > 1e-6 {
                            m.transform(s, s, 0.0, 0.0)
                        } else {
                            m.clone()
                        };
                        self.pack_alpha_mask(&sm, sb, [rect[0] as f32, rect[1] as f32])
                    });
                    let clip = self
                        .clip_stack
                        .last()
                        .map(|&(c, _, _)| clamp_u32_rect(c, viewport));
                    let layer_id = self.layers.len() as u32;
                    self.layers.push(GpuLayer {
                        rect,
                        opacity: opacity.clamp(0.0, 1.0),
                        blend: *blend,
                        tail_matrix_vec4,
                        mask_vec4,
                        effects_start,
                        effects_len,
                        clip,
                    });
                    self.layer_splits.push(Split::PushLayer {
                        prim: self.prims.len() as u32,
                        layer: layer_id,
                    });
                    let saved = core::mem::take(&mut self.clip_stack);
                    self.layer_stack.push((layer_id, saved));
                }
                PaintCmd::PopLayer => {
                    if let Some((layer_id, saved_clips)) = self.layer_stack.pop() {
                        self.clip_stack = saved_clips;
                        self.layer_splits.push(Split::PopLayer {
                            prim: self.prims.len() as u32,
                            layer: layer_id,
                        });
                    }
                }
            }
        }
        self.skips = skips;
    }

    /// Fills `skips` with container groups (zgui `Pass::descends`, `c41886b`) and keyed drawings outside `cull`,
    /// so a culled encode passes over whole subtrees without touching per-leaf maps or commands.
    fn plan_skips(&mut self, scene: &ResolvedScene, first: usize, s: f32) {
        self.skips.clear();
        if self.cull_len == 0 {
            return;
        }
        let mut skip_until = first;
        for g in &scene.groups {
            if g.len == 0 || g.start < skip_until {
                continue;
            }
            let b = g.bounds;
            if !self.overlaps_cull([b.x * s - 2.0, b.y * s - 2.0, b.w * s + 4.0, b.h * s + 4.0])
                && let Some(end) = g
                    .start
                    .checked_add(g.len)
                    .filter(|&e| e <= scene.commands.len())
            {
                self.skips.push((g.start - first, g.len));
                skip_until = end;
            }
        }
        let (group_skips, sb, frame) = (self.skips.len(), s.to_bits(), self.frame);
        let mut gi = 0usize;
        for k in &scene.keyed {
            let Some(at) = k.start.checked_sub(first) else {
                continue;
            };
            if gi > 0 && at < self.skips[gi - 1].0 {
                gi = 0;
            }
            while gi < group_skips && self.skips[gi].0 + self.skips[gi].1 <= at {
                gi += 1;
            }
            if gi < group_skips
                && at >= self.skips[gi].0
                && at + k.len <= self.skips[gi].0 + self.skips[gi].1
            {
                continue;
            }
            let Some(cmds) = k
                .start
                .checked_add(k.len)
                .and_then(|end| scene.commands.get(k.start..end))
            else {
                continue;
            };
            let offset = match cmds {
                [PaintCmd::Draws { offset, .. }] => *offset,
                _ => [0.0, 0.0],
            };
            let d = self.drawn.entry(k.drawing).or_insert(DrawnExtent {
                scale_bits: !sb,
                extent: None,
                used: frame,
            });
            if d.scale_bits != sb {
                (d.scale_bits, d.extent) = (sb, span_extent(cmds, s));
            }
            d.used = frame;
            if let Some(extent) = d.extent
                && extent.is_none_or(|r| {
                    !self.overlaps_cull([r[0] + offset[0] * s, r[1] + offset[1] * s, r[2], r[3]])
                })
            {
                self.skips.push((at, k.len));
            }
        }
        if self.skips.len() > group_skips {
            self.skips.sort_unstable_by_key(|r| r.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_clipped(
        &mut self,
        ops: &[Draw],
        offset: [f32; 2],
        keyed: Option<(u64, u32)>,
        is_local: bool,
        s: f32,
        vp: [f32; 4],
        push: impl FnOnce(&mut Self),
    ) {
        let (prims, styles) = (self.prims.len(), self.styles.len());
        push(self);
        let cr = self.clip(vp);
        if cr[2] > 0.0 && cr[3] > 0.0 && !self.culled(cr) {
            let child_drawing = keyed.map(|(drawing, parent_idx)| {
                // Splitmix-style namespace derivation so nested clipped ops hit `by_drawing`
                // in O(1) without colliding with top-level or sibling clip draw indices.
                let mut h = drawing
                    ^ (u64::from(parent_idx).wrapping_add(1)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                h ^= h >> 30;
                h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
                h ^= h >> 27;
                h
            });
            for (idx, op) in ops.iter().enumerate() {
                let child_key = child_drawing.map(|d| (d, idx as u32));
                self.encode_draw(op, offset, child_key, is_local, s, vp);
            }
        }
        self.clip_stack.pop();
        // Nothing inside drew (culled, empty): drop the clip's style too, so no primitive-less style uploads.
        if self.prims.len() == prims {
            self.styles.truncate(styles);
        }
    }

    fn encode_draw(
        &mut self,
        draw: &Draw,
        offset: [f32; 2],
        keyed: Option<(u64, u32)>,
        is_local: bool,
        s: f32,
        vp: [f32; 4],
    ) {
        let (ox, oy) = (offset[0] * s, offset[1] * s);
        match draw {
            Draw::Clip { rect, ops } => {
                let raw = geo_rect(*rect, s, [ox, oy]);
                self.encode_clipped(ops, offset, keyed, is_local, s, vp, |this| {
                    this.push_clip(raw, vp)
                });
            }
            Draw::ClipRounded {
                rect,
                radii,
                squircle_n,
                ops,
            } => {
                let raw = geo_rect(*rect, s, [ox, oy]);
                self.encode_clipped(ops, offset, keyed, is_local, s, vp, |this| {
                    this.push_rounded_clip(raw, radii.map(|v| v * s), *squircle_n, vp)
                });
            }
            Draw::ClipPath { path, rule, ops } => {
                let Some(pb) = path.control_bounds() else {
                    return;
                };
                let raw = geo_rect(pb, s, [ox, oy]);
                let cr = intersect(self.clip(vp), raw);
                if cr[2] <= 0.0 || cr[3] <= 0.0 || self.culled(cr) {
                    return;
                }
                let edges = morf::gpu::fill::path_edges(&path.transform(s, s, ox, oy));
                let (first, id) = (self.prims.len(), self.styles.len() as u32 + 1);
                self.encode_clipped(ops, offset, keyed, is_local, s, vp, |this| {
                    this.push_path_clip(&edges, *rule, vp)
                });
                if edges.len() >= CELL_CLIP_EDGES && self.prims.len() > first {
                    self.split_path_clip(first, id, &edges, *rule, vp);
                }
            }
            Draw::Fill { paint, .. }
            | Draw::Stroke { paint, .. }
            | Draw::Polyline { paint, .. } => {
                let Some(local_db) = draw_extent(draw, s) else {
                    return;
                };
                let (clip, db) = (self.clip(vp), shift_rect(local_db, [ox, oy]));
                if !db.iter().all(|v| v.is_finite()) || !overlaps(db, clip) || self.culled(db) {
                    return;
                }
                if let Draw::Stroke { path, paint, style } = draw
                    && style.dash.is_empty()
                    && style.cap != Cap::Square
                {
                    self.arc_detects += 1;
                    if let Some((cx, cy, r, start, sweep)) = detect_circular_arc(path) {
                        let thick = style.width * s;
                        let outer = r * s + thick.max(1.0) * 0.5;
                        let sr = [
                            cx * s + ox - outer,
                            cy * s + oy - outer,
                            outer * 2.0,
                            outer * 2.0,
                        ];
                        if thick.is_finite()
                            && thick > 0.0
                            && sweep.is_finite()
                            && sweep.abs() > 1e-6
                            && overlaps(sr, clip)
                            && !self.culled(sr)
                        {
                            let sid = self.path_style_shifted(paint, [ox, oy], [0.0, 0.0], s);
                            self.push_prim(GpuPrimitive::arc_paint(
                                sr,
                                normalize_start_rad(start),
                                sweep,
                                thick,
                                style.cap == Cap::Round,
                                matches!(paint, Paint::Gradient(_)),
                                sid,
                                0,
                            ));
                        }
                        return;
                    }
                }
                if let Draw::Fill { path, rule, .. } = draw
                    && (local_db[2] > MAX_LOCAL_FILL_EXTENT || local_db[3] > MAX_LOCAL_FILL_EXTENT)
                {
                    self.tiler.clear();
                    self.tiler.fill(&path.transform(s, s, ox, oy), *rule, clip);
                    if self.tiler.tiles.is_empty() {
                        return;
                    }
                    let (sid, clip_id) = (
                        self.path_style_shifted(paint, [ox, oy], [0.0, 0.0], s),
                        self.current_clip_blend(),
                    );
                    emit_tiles(
                        &mut self.styles,
                        &mut self.prims,
                        if self.layer_stack.is_empty() {
                            &self.cull[..self.cull_len]
                        } else {
                            &[]
                        },
                        [0.0, 0.0],
                        None,
                        &self.tiler.records,
                        &self.tiler.tiles,
                        PathTileMode::from(*rule),
                        sid,
                        clip_id,
                    );
                    return;
                }
                let norm = if is_local {
                    [0.0, 0.0]
                } else {
                    draw_origin(draw)
                };
                let dev_shift = [ox + norm[0] * s, oy + norm[1] * s];
                // Route unkeyed (transient/dynamic) geometry through per-frame reusable scratch
                // using the exact same local-origin `norm` + `dev_shift` encoding as `cached_geo`
                // so primitives and styles match keyed retained encoding bit-for-bit without
                // accumulating in `cached` / `RecordArena`. Static unkeyed draws that repeat
                // identically for `PROMOTE_AFTER_FRAMES` distinct frames promote into `cached`.
                let mut promote_unkeyed = false;
                if keyed.is_none() {
                    let sb = s.to_bits();
                    let hash = hash_geometry(draw, norm, sb);
                    let already_cached = self.by_geom.get(&hash).is_some_and(|bucket| {
                        bucket.iter().any(|&slot| {
                            self.cached
                                .get(slot)
                                .and_then(Option::as_ref)
                                .is_some_and(|e| {
                                    e.scale_bits == sb
                                        && same_shifted_geometry(&e.draw, e.norm, draw, norm)
                                })
                        })
                    });
                    if !already_cached {
                        let frame = self.frame;
                        let hits = match self.unkeyed_seen.entry((hash, sb)) {
                            std::collections::hash_map::Entry::Occupied(mut o) => {
                                let (h, last) = o.get_mut();
                                if *last != frame {
                                    *h = h.saturating_add(1);
                                    *last = frame;
                                }
                                *h
                            }
                            std::collections::hash_map::Entry::Vacant(v) => {
                                v.insert((1, frame));
                                1
                            }
                        };
                        if hits >= PROMOTE_AFTER_FRAMES {
                            self.unkeyed_seen.remove(&(hash, sb));
                            promote_unkeyed = true;
                        } else {
                            let off = [-norm[0] * s, -norm[1] * s];
                            let (visible, fill_mode) = match draw {
                                Draw::Fill { path, rule, .. } => {
                                    self.tiler.clear();
                                    let local = path.transform(s, s, off[0], off[1]);
                                    self.tiler.fill(&local, *rule, [-1e6, -1e6, 2e6, 2e6]);
                                    let vis = self.tiler.tiles.iter().any(|t| {
                                        let r = shift_rect(t.rect, dev_shift);
                                        overlaps(r, clip) && !self.culled(r)
                                    });
                                    (vis, Some(PathTileMode::from(*rule)))
                                }
                                Draw::Stroke { .. } | Draw::Polyline { .. } => {
                                    self.transient_records.clear();
                                    self.transient_runs.clear();
                                    match draw {
                                        Draw::Stroke { path, style, .. } => {
                                            self.strokes.encode_path_local(
                                                path,
                                                style,
                                                s,
                                                off,
                                                &mut self.transient_records,
                                                &mut self.transient_runs,
                                            )
                                        }
                                        Draw::Polyline { points, cap, .. } => {
                                            self.strokes.encode_polyline_local(
                                                points,
                                                *cap,
                                                s,
                                                off,
                                                &mut self.transient_records,
                                                &mut self.transient_runs,
                                            )
                                        }
                                        _ => unreachable!(),
                                    }
                                    let vis = self.transient_runs.iter().any(|run| {
                                        clipped_stroke_rect(run.bounds, dev_shift, clip)
                                            .is_some_and(|r| !self.culled(r))
                                    });
                                    (vis, None)
                                }
                                _ => (false, None),
                            };
                            if !visible {
                                return;
                            }
                            let (sid, clip_id) = (
                                self.path_style_shifted(paint, [ox, oy], dev_shift, s),
                                self.current_clip_blend(),
                            );
                            let cull: &[[f32; 4]] = if self.layer_stack.is_empty() {
                                &self.cull[..self.cull_len]
                            } else {
                                &[]
                            };
                            if let Some(mode) = fill_mode {
                                emit_tiles(
                                    &mut self.styles,
                                    &mut self.prims,
                                    cull,
                                    dev_shift,
                                    Some(clip),
                                    &self.tiler.records,
                                    &self.tiler.tiles,
                                    mode,
                                    sid,
                                    clip_id,
                                );
                            } else {
                                let base_v4 = self.styles.len() as u32 * 3;
                                self.styles.extend_from_slice(&self.transient_records);
                                emit_stroke_runs(
                                    &mut self.prims,
                                    cull,
                                    dev_shift,
                                    clip,
                                    base_v4,
                                    &self.transient_runs,
                                    false,
                                    sid,
                                    clip_id,
                                );
                            }
                            return;
                        }
                    }
                }
                let slot = self.cached_geo(draw, norm, keyed, s, promote_unkeyed);
                let visible = match self.cached[slot].as_ref() {
                    Some(CachedGeo {
                        kind: CachedKind::Fill { tiles, .. },
                        ..
                    }) => tiles.iter().any(|t| {
                        let r = shift_rect(t.rect, dev_shift);
                        overlaps(r, clip) && !self.culled(r)
                    }),
                    Some(CachedGeo {
                        kind: CachedKind::Stroke { runs },
                        ..
                    }) => runs.iter().any(|run| {
                        clipped_stroke_rect(run.bounds, dev_shift, clip)
                            .is_some_and(|r| !self.culled(r))
                    }),
                    None => false,
                };
                if !visible {
                    return;
                }
                let (sid, clip_id) = (
                    self.path_style_shifted(paint, [ox, oy], dev_shift, s),
                    self.current_clip_blend(),
                );
                let Some(entry) = self.cached[slot].as_ref() else {
                    return;
                };
                let cull: &[[f32; 4]] = if self.layer_stack.is_empty() {
                    &self.cull[..self.cull_len]
                } else {
                    &[]
                };
                let hit = |r: [f32; 4]| cull.is_empty() || cull.iter().any(|&c| overlaps(r, c));
                match &entry.kind {
                    CachedKind::Fill { tiles, mode } => {
                        if let Some(range) = &entry.arena_range {
                            for t in tiles {
                                let r = shift_rect(t.rect, dev_shift);
                                if overlaps(r, clip) && hit(r) {
                                    self.prims.push(GpuPrimitive::path_persistent(
                                        r,
                                        range.start + t.first,
                                        t.count,
                                        *mode,
                                        sid,
                                        clip_id,
                                    ));
                                }
                            }
                        } else {
                            emit_tiles(
                                &mut self.styles,
                                &mut self.prims,
                                cull,
                                dev_shift,
                                Some(clip),
                                &entry.records,
                                tiles,
                                *mode,
                                sid,
                                clip_id,
                            );
                        }
                    }
                    CachedKind::Stroke { runs } => {
                        let (base_v4, persist) = match &entry.arena_range {
                            Some(range) => (range.start * 3, true),
                            None => {
                                let b = self.styles.len() as u32 * 3;
                                self.styles.extend_from_slice(&entry.records);
                                (b, false)
                            }
                        };
                        emit_stroke_runs(
                            &mut self.prims,
                            cull,
                            dev_shift,
                            clip,
                            base_v4,
                            runs,
                            persist,
                            sid,
                            clip_id,
                        );
                    }
                }
            }
            Draw::Columns {
                rect,
                spans,
                peak,
                rms,
            } => {
                let r = geo_rect(*rect, s, [ox, oy]);
                if spans.is_empty()
                    || r[2] <= 0.0
                    || r[3] <= 0.0
                    || !overlaps(r, self.clip(vp))
                    || self.culled(r)
                {
                    return;
                }
                let sid = self.push_style_tri(*peak, *rms, [0.0; 4]);
                let n = u32::try_from(spans.len()).unwrap_or(u32::MAX);
                let first =
                    self.push_vec4s((n >= WIDE_COUNT).then(|| wide_header(n)).into_iter().chain(
                        spans.iter().map(|&[lo, hi, rl, rh]| {
                            let (a, b, c, d) = (lo * s + oy, hi * s + oy, rl * s + oy, rh * s + oy);
                            [a.min(b), a.max(b), c.min(d), c.max(d)]
                        }),
                    ));
                self.push_prim(GpuPrimitive::columns(r, first, n, sid, 0));
            }
            Draw::Wedge {
                center,
                radius,
                start_angle,
                sweep,
                paint,
            } => {
                let r = radius * s;
                if !r.is_finite() || r <= 0.0 || !sweep.is_finite() || sweep.abs() <= 1e-6 {
                    return;
                }
                let sr = [
                    center.x * s + ox - r,
                    center.y * s + oy - r,
                    r * 2.0,
                    r * 2.0,
                ];
                if !sr.iter().all(|v| v.is_finite())
                    || !overlaps(sr, self.clip(vp))
                    || self.culled(sr)
                {
                    return;
                }
                let sid = self.path_style_shifted(paint, [ox, oy], [0.0, 0.0], s);
                self.push_prim(GpuPrimitive::wedge(
                    sr,
                    normalize_start_rad(*start_angle),
                    *sweep,
                    matches!(paint, Paint::Gradient(_)),
                    sid,
                    0,
                ));
            }
            Draw::GraphFill {
                rect,
                values,
                baseline,
                fill_pos,
                fill_neg,
            } => {
                let r = geo_rect(*rect, s, [ox, oy]);
                if values.is_empty()
                    || r[2] <= 0.0
                    || r[3] <= 0.0
                    || !baseline.is_finite()
                    || !overlaps(r, self.clip(vp))
                    || self.culled(r)
                {
                    return;
                }
                let sid =
                    self.push_style_tri(*fill_pos, *fill_neg, [*baseline * s + oy, 0.0, 0.0, 0.0]);
                let n = u32::try_from(values.len()).unwrap_or(u32::MAX);
                let first =
                    self.push_vec4s((n >= WIDE_COUNT).then(|| wide_header(n)).into_iter().chain(
                        values.chunks(4).map(|ch| {
                            core::array::from_fn(|j| ch.get(j).map_or(0.0, |&v| v * s + oy))
                        }),
                    ));
                self.push_prim(GpuPrimitive::graph_fill(r, first, n, sid, 0));
            }
            Draw::Image { rect, image, style } => self.encode_image(
                [rect.x + offset[0], rect.y + offset[1], rect.w, rect.h],
                image,
                style,
                s,
                vp,
            ),
            Draw::Text(t) => {
                if t.text.is_empty() || !t.size_px.is_finite() || t.size_px <= 0.0 {
                    return;
                }
                let srect = geo_rect(t.rect, s, [ox, oy]);
                let ssz = (t.size_px * s).max(1.0);
                let face = t.font.as_ref().and_then(|f| f.downcast_ref::<FontFace>());
                let align = match t.align {
                    morf::geometry::DrawTextAlign::Start => TextAlignMode::Start,
                    morf::geometry::DrawTextAlign::Center => TextAlignMode::Center,
                    morf::geometry::DrawTextAlign::End => TextAlignMode::End,
                };
                if let Some(c) = t.clip {
                    let (prims, styles) = (self.prims.len(), self.styles.len());
                    self.push_clip(geo_rect(c, s, [ox, oy]), vp);
                    let cr = self.clip(vp);
                    if cr[2] > 0.0 && cr[3] > 0.0 && !self.culled(cr) {
                        self.encode_text(
                            srect,
                            &t.text,
                            ssz,
                            t.color,
                            face,
                            t.weight,
                            &t.axes,
                            &t.features,
                            align,
                            true,
                            None,
                            false,
                            vp,
                        );
                    }
                    self.clip_stack.pop();
                    if self.prims.len() == prims {
                        self.styles.truncate(styles);
                    }
                } else {
                    self.encode_text(
                        srect,
                        &t.text,
                        ssz,
                        t.color,
                        face,
                        t.weight,
                        &t.axes,
                        &t.features,
                        align,
                        true,
                        None,
                        false,
                        vp,
                    );
                }
            }
            Draw::Hit { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_text(
        &mut self,
        srect: [f32; 4],
        text: &str,
        ssz: f32,
        col: [f32; 4],
        font: Option<&FontFace>,
        weight: u16,
        axes: &[([u8; 4], f32)],
        features: &[([u8; 4], bool)],
        align: TextAlignMode,
        point_anchor: bool,
        max_lines: Option<usize>,
        wrap: bool,
        vp: [f32; 4],
    ) {
        let clip = self.clip(vp);
        let metrics = LineMetrics::for_face(font, ssz);
        if let Some(face) = font {
            if face.units_per_em == 0 {
                return;
            }
            let packed = PackedAxes::pack(axes, weight);
            let axis_pairs = packed.as_slice();
            let (axes_hash, face_hash) = (packed.hash(), face.content_hash());
            let sid = self.push_style_tri(col, [metrics.outline_scale, 0.0, 0.0, 0.0], [0.0; 4]);
            for_each_text_line(
                text,
                srect,
                wrap,
                max_lines,
                &metrics,
                Some(clip),
                |l| face.measure_text_width_with_features(l, ssz, axis_pairs, features),
                |_li, _n, line, _line_y, by| {
                    let shaped =
                        self.shaped(face, face_hash, axes_hash, line, ssz, axis_pairs, features);
                    let lw = shaped.last().map_or(0.0, |(_, g)| g.x_offset + g.x_advance);
                    let lx = align_line_x(srect[0], srect[2], align, lw, point_anchor);
                    for (fi, sg) in shaped.iter() {
                        let gx = lx + sg.x_offset;
                        if gx + sg.x_advance + ssz < clip[0] || gx - ssz > clip[0] + clip[2] {
                            continue;
                        }
                        let (px_x, subpx_x) = quantize_subpixel_x(gx, ssz);
                        let (gface, ghash, gsc) =
                            resolve_glyph_face(face, face_hash, *fi, metrics.outline_px);
                        if gsc <= 0.0 {
                            continue;
                        }
                        let gsid = if *fi == 0 || gface.units_per_em == face.units_per_em {
                            sid
                        } else {
                            self.push_style_tri(col, [gsc, 0.0, 0.0, 0.0], [0.0; 4])
                        };
                        let key = GlyphCurveKey {
                            font_hash: ghash,
                            axes_hash,
                            glyph_id: sg.glyph_id,
                            hint_ppem: metrics.hint_q6,
                        };
                        let Some(GlyphSlot::At(base)) = self
                            .curves
                            .get(key)
                            .or_else(|| self.add_glyph(gface, key, axis_pairs))
                        else {
                            continue;
                        };
                        let bb = self.curves.texels()[base as usize];
                        let o = [px_x as f32 + f32::from(subpx_x) * 0.25, by as f32];
                        let gr = [
                            o[0] + bb[0] * gsc - 0.5,
                            o[1] - bb[3] * gsc - 0.5,
                            (bb[2] - bb[0]) * gsc + 1.0,
                            (bb[3] - bb[1]) * gsc + 1.0,
                        ];
                        if overlaps(gr, clip) && !self.culled(gr) {
                            self.push_prim(GpuPrimitive::glyph(gr, base, gsid, 0));
                        }
                    }
                },
            );
        } else {
            let sid = self.push_solid(col);
            for_each_text_line(
                text,
                srect,
                wrap,
                max_lines,
                &metrics,
                Some(clip),
                |l| FallbackLineMetrics::measure_width(l, ssz),
                |_li, _n, line, line_y, _by| {
                    let lx = align_line_x(
                        srect[0],
                        srect[2],
                        align,
                        FallbackLineMetrics::measure_width(line, ssz),
                        point_anchor,
                    );
                    self.push_fallback_line(line, lx, line_y, ssz, sid, clip);
                },
            );
        }
    }

    fn encode_image(
        &mut self,
        rect: [f32; 4],
        image: &Image,
        style: &ImageStyle,
        s: f32,
        vp: [f32; 4],
    ) {
        let (sr, ss) = (rect.map(|v| v * s), style.scaled(s));
        if sr[2] <= 0.0 || sr[3] <= 0.0 || ss.tint[3].is_nan() || ss.tint[3] <= 0.0 {
            return;
        }
        let t = image.texels();
        let ([w, h], [ox, oy], lut) = (t.size(), t.origin(), t.format() != ImageFormat::Rgba8);
        let img_r = fit_rect(sr, [w, h], ss.fit, ss.texel_scale);
        let vis = intersect(sr, img_r);
        let has_radii = ss.radii.iter().any(|&r| r.is_finite() && r > 0.0);
        let check_r = pad_rect(vis, if has_radii { 1.0 } else { 0.0 });
        if vis[2] <= 0.0
            || vis[3] <= 0.0
            || !overlaps(check_r, self.clip(vp))
            || self.culled(check_r)
        {
            return;
        }
        if self.images_full {
            return;
        }
        if w > self.images.side() || h > self.images.side() {
            if ss.nine_slice.is_some() || ox != 0 || oy != 0 || t.is_gpu_only() {
                (self.images_full, self.images_unfit) = (true, true);
                return;
            }
            self.encode_tiled_image(sr, img_r, vis, &t, image, &ss, has_radii, vp);
            return;
        }
        let Some(at) = self.images.place(&t) else {
            self.images_full = true;
            return;
        };
        let img_id = t.id();
        drop(t);
        let vis_clipped = intersect(vis, self.clip(vp));
        let screen_r = clamp_u32_rect(vis_clipped, [vp[2] as u32, vp[3] as u32]);
        let map_rect = (ss.nine_slice.is_none() && ox == 0 && oy == 0).then_some(img_r);
        self.record_image_consumer(
            img_id,
            ImageConsumerRect {
                screen_rect: screen_r,
                map_rect,
                image_size: [w, h],
            },
        );
        let row = if lut {
            self.bake_stops(image.ramp()) as f32
        } else {
            0.0
        };
        let tm = lut
            .then_some(ss.tone_map)
            .flatten()
            .map(|t| [t.cutoff, t.base, t.inv_span, t.gamma]);
        let rads = if has_radii {
            clamp_radii(ss.radii, sr[2], sr[3], 1.0)
        } else {
            [0.0; 4]
        };
        let (s_src, s_dst, has_slice) = ss.nine_slice.map_or(([0.0; 4], [0.0; 4], 0.0), |ins| {
            let (a, b) = resolve_nine_slice(ins, [w, h], [img_r[2], img_r[3]], ss.texel_scale);
            (a, b, 1.0)
        });
        self.emit_image_prim(
            vis,
            img_r,
            sr,
            [at[0] as f32, at[1] as f32, w as f32, h as f32],
            [ox as f32, oy as f32, f32::from(u8::from(lut)), row],
            ss.tint,
            ss.filter == ImageFilter::Linear,
            !ss.is_plain_box(),
            rads,
            has_radii,
            s_src,
            s_dst,
            has_slice,
            tm,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_image_prim(
        &mut self,
        vis: [f32; 4],
        img_r: [f32; 4],
        sr: [f32; 4],
        atlas_rect: [f32; 4],
        spec: [f32; 4],
        tint: [f32; 4],
        linear: bool,
        emit_box_extra: bool,
        rads: [f32; 4],
        has_radii: bool,
        s_src: [f32; 4],
        s_dst: [f32; 4],
        has_slice: f32,
        tm: Option<[f32; 4]>,
    ) {
        let mut flags = u32::from(linear);
        let payload = if !emit_box_extra && tm.is_none() {
            0.0
        } else {
            let extra = self.styles.len() as u32;
            if emit_box_extra {
                flags |= 2;
                self.styles.push(style_tri(img_r, sr, rads));
                self.styles.push(style_tri(
                    s_src,
                    s_dst,
                    [f32::from(u8::from(has_radii)), has_slice, 0.0, 0.0],
                ));
            }
            if let Some(tm_vec) = tm {
                flags |= 4;
                self.styles.push(style_tri(tm_vec, [0.0; 4], [0.0; 4]));
            }
            f32::from_bits(extra)
        };
        let sid = self.push_style_tri(tint, atlas_rect, spec);
        self.push_prim(GpuPrimitive {
            rect_px: vis,
            kind_flags_radius: (PrimitiveKind::Image as u32) | (flags << 8),
            style_id: sid,
            clip_id: 0,
            payload,
        });
    }

    // Tile geometry, destination, viewport and style are all independent inputs.
    #[allow(clippy::too_many_arguments)]
    fn encode_tiled_image(
        &mut self,
        sr: [f32; 4],
        img_r: [f32; 4],
        vis: [f32; 4],
        t: &morf::image::Texels,
        image: &Image,
        ss: &ImageStyle,
        has_radii: bool,
        vp: [f32; 4],
    ) {
        let ([w, h], lut) = (t.size(), t.format() != ImageFormat::Rgba8);
        let side = self.images.side();
        let max_tex = (side / 2).saturating_sub(4).max(1) as f32;
        let (sx, sy) = (w as f32 / img_r[2], h as f32 / img_r[3]);
        if !sx.is_finite() || !sy.is_finite() || sx > (side - 4) as f32 || sy > (side - 4) as f32 {
            (self.images_full, self.images_unfit) = (true, true);
            return;
        }
        let axis_step = |dim: u32, span: f32, scale: f32| {
            if dim <= side {
                span
            } else {
                (max_tex / scale).floor().max(1.0)
            }
        };
        let (step_x, step_y) = (axis_step(w, vis[2], sx), axis_step(h, vis[3], sy));
        let pad = i64::from(ss.filter == ImageFilter::Linear);
        let row = if lut {
            self.bake_stops(image.ramp()) as f32
        } else {
            0.0
        };
        let tm = lut
            .then_some(ss.tone_map)
            .flatten()
            .map(|t| [t.cutoff, t.base, t.inv_span, t.gamma]);
        let rads = if has_radii {
            clamp_radii(ss.radii, sr[2], sr[3], 1.0)
        } else {
            [0.0; 4]
        };
        let (clip, vx1, vy1) = (self.clip(vp), vis[0] + vis[2], vis[1] + vis[3]);
        let next_edge = |c0: f32, end: f32, dim: u32, step: f32| {
            if dim <= side {
                end
            } else {
                let n = (c0.floor() + step).min(end);
                if n <= c0 + 1e-4 { end } else { n }
            }
        };
        let tex_span = |c0: f32, c1: f32, origin: f32, dim: u32, scale: f32| {
            if dim <= side {
                (0, dim)
            } else {
                let u0 = ((c0.floor() - origin) * scale).floor() as i64 - pad;
                let u1 = ((c1.ceil() - origin) * scale).ceil() as i64 + pad;
                let a0 = u0.clamp(0, (dim - 1) as i64) as u32;
                (a0, u1.clamp((a0 + 1) as i64, dim as i64) as u32)
            }
        };
        let mut y0 = vis[1];
        while y0 < vy1 - 1e-4 {
            let y1 = next_edge(y0, vy1, h, step_y);
            let (ay0, ay1) = tex_span(y0, y1, img_r[1], h, sy);
            let mut x0 = vis[0];
            while x0 < vx1 - 1e-4 {
                let x1 = next_edge(x0, vx1, w, step_x);
                let tv = [x0, y0, x1 - x0, y1 - y0];
                let ck = pad_rect(tv, if has_radii { 1.0 } else { 0.0 });
                if overlaps(ck, clip) && !self.culled(ck) {
                    let (ax0, ax1) = tex_span(x0, x1, img_r[0], w, sx);
                    let (aw, ah) = (ax1 - ax0, ay1 - ay0);
                    if aw > side || ah > side {
                        (self.images_full, self.images_unfit) = (true, true);
                        return;
                    }
                    let Some(at) = self.images.place_subrect(t, [ax0, ay0, aw, ah]) else {
                        self.images_full = true;
                        return;
                    };
                    let tile_img_r = [
                        (f64::from(img_r[0])
                            + (f64::from(ax0) / f64::from(w)) * f64::from(img_r[2]))
                            as f32,
                        (f64::from(img_r[1])
                            + (f64::from(ay0) / f64::from(h)) * f64::from(img_r[3]))
                            as f32,
                        ((f64::from(aw) / f64::from(w)) * f64::from(img_r[2])) as f32,
                        ((f64::from(ah) / f64::from(h)) * f64::from(img_r[3])) as f32,
                    ];
                    if has_radii {
                        self.push_clip(tv, vp);
                    }
                    self.emit_image_prim(
                        tv,
                        tile_img_r,
                        sr,
                        [at[0] as f32, at[1] as f32, aw as f32, ah as f32],
                        [0.0, 0.0, f32::from(u8::from(lut)), row],
                        ss.tint,
                        ss.filter == ImageFilter::Linear,
                        true,
                        rads,
                        has_radii,
                        [0.0; 4],
                        [0.0; 4],
                        0.0,
                        tm,
                    );
                    if has_radii {
                        self.clip_stack.pop();
                    }
                }
                x0 = x1;
            }
            y0 = y1;
        }
    }

    /// Returns the slab slot for `draw` encoded at local origin `norm` and scale `s`.
    ///
    /// Geometry Lanes policy:
    /// - Keyed static drawings (`keyed.is_some()`) stage directly into `record_arena` on frame 0.
    /// - Unkeyed dynamic draws (`keyed.is_none()`) emit via the per-frame inline style ring by default
    ///   and promote to `record_arena` only after [`PROMOTE_AFTER_FRAMES`] (3) distinct matching frames.
    fn cached_geo(
        &mut self,
        draw: &Draw,
        norm: [f32; 2],
        keyed: Option<(u64, u32)>,
        s: f32,
        promote: bool,
    ) -> usize {
        let (sb, frame) = (s.to_bits(), self.frame);
        let touch_entry = |entry: &mut CachedGeo,
                           arena: &mut RecordArena,
                           persistent_records: bool,
                           allow_promote: bool| {
            if entry.used != frame {
                entry.hits = entry.hits.saturating_add(1);
            }
            entry.used = frame;
            if persistent_records
                && entry.can_persist
                && entry.arena_range.is_none()
                && !entry.records.is_empty()
                && (allow_promote || entry.hits >= PROMOTE_AFTER_FRAMES)
            {
                entry.arena_range = Some(arena.alloc_and_stage(&entry.records));
                entry.records.clear();
                entry.records.shrink_to_fit();
            }
        };
        if let Some((drawing, idx)) = keyed
            && let Some(&mut (slot, ref mut last_used)) =
                self.by_drawing.get_mut(&(drawing, idx, sb))
            && let Some(entry) = self.cached.get_mut(slot).and_then(Option::as_mut)
        {
            *last_used = frame;
            touch_entry(entry, &mut self.record_arena, self.persistent_records, true);
            return slot;
        }
        let hash = hash_geometry(draw, norm, sb);
        if let Some(bucket) = self.by_geom.get(&hash) {
            for &slot in bucket {
                if let Some(entry) = self.cached.get_mut(slot).and_then(Option::as_mut)
                    && entry.scale_bits == sb
                    && same_shifted_geometry(&entry.draw, entry.norm, draw, norm)
                {
                    touch_entry(
                        entry,
                        &mut self.record_arena,
                        self.persistent_records,
                        keyed.is_some(),
                    );
                    if let Some((drawing, idx)) = keyed {
                        self.by_drawing.insert((drawing, idx, sb), (slot, frame));
                    }
                    return slot;
                }
            }
        }
        let mut records = Vec::new();
        let (kind, can_persist) = match draw {
            Draw::Fill { path, rule, .. } => {
                self.tiler.clear();
                let local = path.transform(s, s, -norm[0] * s, -norm[1] * s);
                self.tiler.fill(&local, *rule, [-1e6, -1e6, 2e6, 2e6]);
                let tiles = self.tiler.tiles.clone();
                records.clone_from(&self.tiler.records);
                let ok = tiles.iter().all(|t| t.count < WIDE_COUNT);
                (
                    CachedKind::Fill {
                        tiles,
                        mode: PathTileMode::from(*rule),
                    },
                    ok,
                )
            }
            Draw::Stroke { .. } | Draw::Polyline { .. } => {
                let mut runs = Vec::new();
                let off = [-norm[0] * s, -norm[1] * s];
                match draw {
                    Draw::Stroke { path, style, .. } => {
                        self.strokes
                            .encode_path_local(path, style, s, off, &mut records, &mut runs)
                    }
                    Draw::Polyline { points, cap, .. } => self.strokes.encode_polyline_local(
                        points,
                        *cap,
                        s,
                        off,
                        &mut records,
                        &mut runs,
                    ),
                    _ => unreachable!(),
                }
                let ok = runs.iter().all(|r| r.segs < WIDE_COUNT);
                (CachedKind::Stroke { runs }, ok)
            }
            _ => (
                CachedKind::Fill {
                    tiles: Vec::new(),
                    mode: PathTileMode::NonZero,
                },
                false,
            ),
        };
        let arena_range = (self.persistent_records
            && (keyed.is_some() || promote)
            && can_persist
            && !records.is_empty())
        .then(|| self.record_arena.alloc_and_stage(&records));
        let records = if arena_range.is_some() {
            Vec::new()
        } else {
            records
        };
        let entry = CachedGeo {
            draw: draw.clone(),
            norm,
            scale_bits: sb,
            hash,
            kind,
            records,
            arena_range,
            can_persist,
            hits: if promote { PROMOTE_AFTER_FRAMES } else { 1 },
            used: frame,
        };
        let slot = match self.free_cached.pop() {
            Some(slot) => {
                self.cached[slot] = Some(entry);
                slot
            }
            None => {
                self.cached.push(Some(entry));
                self.cached.len() - 1
            }
        };
        self.live_cached_count += 1;
        self.by_geom.entry(hash).or_default().push(slot);
        if let Some((drawing, idx)) = keyed {
            self.by_drawing.insert((drawing, idx, sb), (slot, frame));
        }
        slot
    }

    /// Incrementally evicts expired slab entries in O(1) budgeted work per frame:
    /// unpromoted transient draws expire after [`TRANSIENT_KEEP_FRAMES`], promoted entries after [`SHAPE_KEEP_FRAMES`].
    fn evict_cached_budgeted(&mut self, frame: u64) {
        let len = self.cached.len();
        if len == 0 {
            return;
        }
        let steps =
            len.min(INCREMENTAL_EVICT_BUDGET.max(len.div_ceil(TRANSIENT_KEEP_FRAMES as usize)));
        let mut evicted = false;
        for _ in 0..steps {
            let slot = self.evict_cursor % len;
            self.evict_cursor = (slot + 1) % len;
            let expired = self.cached[slot].as_ref().is_some_and(|e| {
                let keep = if e.arena_range.is_some() {
                    SHAPE_KEEP_FRAMES
                } else {
                    TRANSIENT_KEEP_FRAMES
                };
                frame.saturating_sub(e.used) >= keep
            });
            if !expired {
                continue;
            }
            let Some(entry) = self.cached[slot].take() else {
                continue;
            };
            if let Some(bucket) = self.by_geom.get_mut(&entry.hash) {
                bucket.retain(|&s| s != slot);
                if bucket.is_empty() {
                    self.by_geom.remove(&entry.hash);
                }
            }
            if let Some(range) = entry.arena_range {
                self.record_arena.retire(range, frame);
            }
            self.free_cached.push(slot);
            self.live_cached_count = self.live_cached_count.saturating_sub(1);
            evicted = true;
        }
        if evicted {
            self.by_drawing
                .retain(|_, &mut (slot, _)| self.cached.get(slot).is_some_and(Option::is_some));
        }
    }

    /// Paint style of a path primitive: solid colour in `fill`, or gradient geometry (device px) in `border` and
    /// `(type 1 linear / 2 radial / 3 conic, ramp row, shift_x, shift_y)` in `specular`.
    fn path_style(&mut self, paint: &Paint, s: f32) -> u32 {
        self.path_style_shifted(paint, [0.0, 0.0], [0.0, 0.0], s)
    }

    fn path_style_shifted(
        &mut self,
        paint: &Paint,
        paint_shift: [f32; 2],
        dev_shift: [f32; 2],
        s: f32,
    ) -> u32 {
        match paint {
            Paint::Solid(c) => {
                self.push_style_tri(*c, [0.0; 4], [0.0, 0.0, dev_shift[0], dev_shift[1]])
            }
            Paint::Gradient(g) => {
                let (code, geo, stops, focal) = gradient_params(g, s, paint_shift);
                let row = self.bake_stops(stops);
                let style = style_tri(
                    gradient_peak_rgba(stops),
                    geo,
                    [code as f32, row as f32, dev_shift[0], dev_shift[1]],
                );
                if let Some(f) = focal {
                    // Focal parameters sit in `styles[s3 + 3u]`: pushed as a consecutive pair without dedup.
                    let sid = self.styles.len() as u32;
                    self.styles.push(style);
                    self.styles.push(style_tri(f, [0.0; 4], [0.0; 4]));
                    sid
                } else {
                    self.push_style(style)
                }
            }
        }
    }

    fn bake_stops(&mut self, stops: &[morf::geometry::vector::ColorStop]) -> u32 {
        self.stop_buf.clear();
        self.stop_buf.extend(stops.iter().map(|st| {
            ColorStop::new(
                st.offset,
                LinearRgba::new(st.rgba[0], st.rgba[1], st.rgba[2], st.rgba[3]),
            )
        }));
        match self.ramps.try_bake_ramp(&self.stop_buf) {
            Some(row) => row,
            None => {
                if self.fallback.is_none() {
                    self.fallback = Some(Fallback::ColorRamps);
                }
                0
            }
        }
    }

    #[inline]
    fn clip(&self, vp: [f32; 4]) -> [f32; 4] {
        self.clip_stack.last().map_or(vp, |c| c.0)
    }

    fn push_clip_entry(
        &mut self,
        bounds: [f32; 4],
        vp: [f32; 4],
        kind: f32,
        border: [f32; 4],
        extra: f32,
        is_shape: bool,
    ) {
        let (r, parent_shape, id) = (
            intersect(self.clip(vp), bounds),
            self.clip_stack.last().map_or(0, |c| c.2),
            self.styles.len() as u32 + 1,
        );
        self.styles.push(style_tri(
            r,
            border,
            [kind, parent_shape as f32, extra, 0.0],
        ));
        self.clip_stack
            .push((r, id, if is_shape { id } else { parent_shape }));
    }

    fn push_clip(&mut self, rect: [f32; 4], vp: [f32; 4]) {
        self.push_clip_entry(rect, vp, 0.0, [0.0; 4], 0.0, false);
    }

    fn push_rounded_clip(&mut self, raw: [f32; 4], radii: [f32; 4], squircle_n: f32, vp: [f32; 4]) {
        let br = morf::gpu::mask_clip_rect(raw);
        let n = if squircle_n.is_finite() {
            squircle_n.clamp(2.0, 8.0)
        } else {
            2.0
        };
        self.push_clip_entry([br.x, br.y, br.w, br.h], vp, 1.0, raw, n, true);
        self.styles.push(style_tri(
            clamp_radii(radii, raw[2].max(0.0), raw[3].max(0.0), 1.0),
            [0.0; 4],
            [0.0; 4],
        ));
    }

    fn push_path_clip(&mut self, edges: &[[f32; 4]], rule: FillRule, vp: [f32; 4]) {
        self.push_edge_clip(path_clip_bounds(edges), edges, rule, vp);
    }

    /// Gives every primitive from `first` on that is clipped by the path clip `id` (just popped) its own small clip,
    /// with only the edges near it ([`ClipCells`]). Path tiles are cut at the cells, so their inner cells lose the
    /// clip test and their outer cells are not drawn at all; other primitives take the block of cells they touch.
    /// A stroke is one primitive per run, so a long stroke still gets most of the clip: draw such marks as fills.
    fn split_path_clip(
        &mut self,
        first: usize,
        id: u32,
        edges: &[[f32; 4]],
        rule: FillRule,
        vp: [f32; 4],
    ) {
        const ID: u32 = 0x0fff_ffff;
        let bounds = path_clip_bounds(edges);
        let visible = intersect(self.clip(vp), bounds);
        let outer = self.clip_stack.last().map_or(0, |c| c.1) & ID;
        let cells = ClipCells::new(edges, visible);
        let mut prims = std::mem::take(&mut self.clip_scratch_prims);
        prims.clear();
        prims.extend(self.prims.drain(first..));
        let mut made = std::mem::take(&mut self.clip_scratch_made);
        made.clear();
        let mut near = std::mem::take(&mut self.clip_scratch_near);
        near.clear();
        for p in prims.drain(..) {
            if p.clip_id & ID != id {
                self.prims.push(p);
                continue;
            }
            let is_path = p.kind_flags_radius & 0xff == PrimitiveKind::Path as u32;
            // Quads and strokes shade up to a pixel past their rect.
            let area = if is_path {
                intersect(p.rect_px, visible)
            } else {
                pad_rect(p.rect_px, 2.0)
            };
            let Some([c0, r0, c1, r1]) = cells.block(area) else {
                continue;
            };
            let mut place = |this: &mut Self, block: CellBlock| {
                *made.entry((block, is_path)).or_insert_with(|| {
                    let kind = cells.clip(block, rule, &mut near);
                    let at = match kind {
                        CellClip::Outside => 0,
                        CellClip::Inside if is_path => outer,
                        CellClip::Inside => {
                            // Unlike a cut tile, it may still reach past the clip's bounds.
                            this.push_clip(bounds, vp);
                            this.clip_stack.pop().map_or(0, |c| c.1)
                        }
                        CellClip::Edges => {
                            this.push_edge_clip(bounds, &near, rule, vp);
                            this.clip_stack.pop().map_or(0, |c| c.1)
                        }
                    };
                    (kind, at)
                })
            };
            let blend = p.clip_id & !ID;
            if !is_path {
                let (kind, at) = place(self, [c0, r0, c1, r1]);
                if kind != CellClip::Outside {
                    self.prims.push(GpuPrimitive {
                        clip_id: at | blend,
                        ..p
                    });
                }
                continue;
            }
            for r in r0..=r1 {
                let mut run: Option<(u32, [f32; 4])> = None;
                for c in c0..=c1 {
                    let (kind, at) = place(self, [c, r, c, r]);
                    let cut = intersect(area, cells.rect([c, r, c, r]));
                    if kind == CellClip::Outside || cut[2] <= 0.0 || cut[3] <= 0.0 {
                        continue;
                    }
                    if let Some((prev, rect)) = &mut run
                        && *prev == at
                        && rect[0] + rect[2] == cut[0]
                    {
                        rect[2] += cut[2];
                        continue;
                    }
                    if let Some((clip, rect_px)) = run.replace((at, cut)) {
                        self.prims.push(GpuPrimitive {
                            rect_px,
                            clip_id: clip | blend,
                            ..p
                        });
                    }
                }
                if let Some((clip, rect_px)) = run {
                    self.prims.push(GpuPrimitive {
                        rect_px,
                        clip_id: clip | blend,
                        ..p
                    });
                }
            }
        }
        self.clip_scratch_prims = prims;
        self.clip_scratch_made = made;
        self.clip_scratch_near = near;
    }

    fn push_edge_clip(&mut self, br: [f32; 4], edges: &[[f32; 4]], rule: FillRule, vp: [f32; 4]) {
        let edge_base = ((self.styles.len() + 1) * 3) as f32;
        self.push_clip_entry(
            br,
            vp,
            2.0,
            [
                edge_base,
                edges.len() as f32,
                f32::from(u8::from(rule == FillRule::EvenOdd)),
                0.0,
            ],
            0.0,
            true,
        );
        self.push_vec4s(edges.iter().copied());
    }

    #[inline]
    fn current_clip_blend(&self) -> u32 {
        (self.clip_stack.last().map_or(0, |c| c.1) & 0x0fff_ffff) | ((self.blend as u32) << 28)
    }

    #[inline]
    fn push_prim(&mut self, mut p: GpuPrimitive) {
        p.clip_id = self.current_clip_blend();
        self.prims.push(p);
    }

    /// Draws [`Self::plates`] welded by smooth-min `k` (device px), superellipse `n`, as one SDF shape with paint
    /// `fill` and optional `border` (logical units, like `PaintCmd`), cropped to `clip`.
    fn push_shape(
        &mut self,
        k: f32,
        n: f32,
        fill: &Paint,
        border: Option<&Border>,
        s: f32,
        clip: [f32; 4],
    ) {
        let active = border.filter(|b| b.width.is_finite() && b.width > 0.0);
        let (bw, inset, outset) = active.map_or((0.0, 0.0, 0.0), |b| {
            let w = b.width * s;
            let (i, o) = b.align.extents(w);
            (w, i, o)
        });
        let pad = k + outset + 2.0;
        let Some(b) = self
            .plates
            .iter()
            .map(|(r, _)| pad_rect(*r, pad))
            .reduce(union)
        else {
            return;
        };
        let r = intersect(b, clip);
        if r[2] <= 0.0 || r[3] <= 0.0 || self.culled(r) {
            return;
        }
        let sid = self.path_style(fill, s);
        let (bc, bsid_tag) = match active.map(|b| &b.paint) {
            None => ([0.0; 4], 0.0),
            Some(Paint::Solid(c)) => (*c, 0.0),
            Some(paint @ Paint::Gradient(_)) => ([0.0; 4], (self.path_style(paint, s) + 1) as f32),
        };
        // Header and plates are read as one run: no dedup against the previous style.
        let header = self.styles.len() as u32;
        self.styles.push(style_tri(
            [bw, k, self.plates.len() as f32, n],
            bc,
            [inset, outset, bsid_tag, 0.0],
        ));
        self.styles
            .extend(self.plates.iter().map(|&([x, y, w, h], radii)| {
                style_tri(
                    [x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5],
                    radii,
                    [0.0; 4],
                )
            }));
        self.push_prim(GpuPrimitive::shape(r, header, sid, 0));
    }

    /// Stores `key`'s outline in the curve texture (the CPU raster's outline: same contours, no implicit closing
    /// edge). `None` when the texture is full: the frame is encoded again into an emptied texture.
    fn add_glyph(
        &mut self,
        face: &FontFace,
        key: GlyphCurveKey,
        axes: &[(&str, f32)],
    ) -> Option<GlyphSlot> {
        let outline_px = if key.hint_ppem != 0 {
            hint_px_from_q6(key.hint_ppem)
        } else {
            0.0
        };
        let Ok(outline) = outline_for_render(face, key.glyph_id, key.hint_ppem, outline_px, axes)
        else {
            self.curves.insert_blank(key);
            return Some(GlyphSlot::Blank);
        };
        self.curve_buf.clear();
        for c in &outline.contours {
            let mut cur = [c.start.x, c.start.y];
            for seg in &c.segments {
                let (p1, to, line) = match *seg {
                    Segment::Line { to } => (
                        [(cur[0] + to.x) * 0.5, (cur[1] + to.y) * 0.5],
                        [to.x, to.y],
                        true,
                    ),
                    Segment::Quad { ctrl, to } => ([ctrl.x, ctrl.y], [to.x, to.y], false),
                };
                self.curve_buf.push(Curve {
                    p0: cur,
                    p1,
                    p2: to,
                    line,
                });
                cur = to;
            }
        }
        match self
            .curves
            .insert(key, &self.curve_buf, outline.units_per_em)
        {
            Ok(slot) => Some(slot),
            Err(CurvesFull) => {
                self.curves_full = true;
                None
            }
        }
    }

    /// One line of the faceless fallback font as whole-pixel quads, laid out as the CPU's `draw_fallback_text`:
    /// each lit 5x7 cell covers the device pixels whose scaled cell index is it, so every pixel is wholly in or out.
    fn push_fallback_line(
        &mut self,
        line: &str,
        x: f32,
        line_y: f32,
        size_px: f32,
        sid: u32,
        clip: [f32; 4],
    ) {
        let fm = FallbackLineMetrics::for_line(line_y, size_px);
        for (i, ch) in line.chars().enumerate() {
            let x0 = (x + i as f32 * fm.adv).round() as i32;
            let bits = morf::fallback_glyph_bits(ch);
            if bits == 0 {
                continue;
            }
            for row in 0..7u32 {
                let (y0, y1) = FallbackLineMetrics::cell_span(row, 7, fm.gh);
                let mut col = 0u32;
                while col < 5 {
                    let lit = |c: u32| (bits >> ((6 - row) * 5 + (4 - c))) & 1 != 0;
                    if !lit(col) {
                        col += 1;
                        continue;
                    }
                    let first = col;
                    while col < 5 && lit(col) {
                        col += 1;
                    }
                    let ((xa, _), (_, xb)) = (
                        FallbackLineMetrics::cell_span(first, 5, fm.gw),
                        FallbackLineMetrics::cell_span(col - 1, 5, fm.gw),
                    );
                    let r = [
                        (x0 + xa as i32) as f32,
                        (fm.dst_y + y0 as i32) as f32,
                        (xb - xa) as f32,
                        (y1 - y0) as f32,
                    ];
                    if r[2] > 0.0 && r[3] > 0.0 && overlaps(r, clip) && !self.culled(r) {
                        self.push_prim(GpuPrimitive {
                            rect_px: r,
                            kind_flags_radius: PrimitiveKind::Quad as u32,
                            style_id: sid,
                            clip_id: 0,
                            payload: 0.0,
                        });
                    }
                }
            }
        }
    }

    #[inline]
    fn push_vec4s(&mut self, vecs: impl IntoIterator<Item = [f32; 4]>) -> u32 {
        let base = (self.styles.len() * 3) as u32;
        let mut it = vecs.into_iter();
        while let Some(fill_linear) = it.next() {
            let (border_linear, specular_linear) =
                (it.next().unwrap_or([0.0; 4]), it.next().unwrap_or([0.0; 4]));
            self.styles.push(GpuStyle {
                fill_linear,
                border_linear,
                specular_linear,
            });
        }
        base
    }

    fn pack_color_matrix(&mut self, m: ColorMatrix) -> u32 {
        let v = m.0;
        self.push_vec4s([
            [v[0], v[1], v[2], v[3]],
            [v[5], v[6], v[7], v[8]],
            [v[10], v[11], v[12], v[13]],
            [v[15], v[16], v[17], v[18]],
            [v[4], v[9], v[14], v[19]],
        ])
    }

    fn pack_alpha_mask(&mut self, mask: &Paint, bounds: [f32; 4], origin: [f32; 2]) -> u32 {
        let bd = [
            bounds[0] - origin[0],
            bounds[1] - origin[1],
            bounds[2],
            bounds[3],
        ];
        match mask {
            Paint::Solid(c) => self.push_vec4s([bd, *c, [0.0; 4], [0.0; 4]]),
            Paint::Gradient(g) => {
                let (code, mut geom, stops, _) = gradient_params(g, 1.0, [-origin[0], -origin[1]]);
                let base_kind = match code & 7 {
                    1 => 1.0,
                    2 | 4 => 2.0,
                    _ => {
                        geom[3] = 0.0;
                        3.0
                    }
                };
                let row = self.bake_stops(stops) as f32;
                self.push_vec4s([bd, [0.0; 4], geom, [base_kind, row, 0.0, 0.0]])
            }
        }
    }

    fn pack_effect_ops(&mut self, ops: &[EffectOp]) -> (u32, u32, Option<u32>) {
        let (steps, tail) = fold_effects(ops);
        let start = self.effect_ops.len() as u32;
        for step in steps {
            let gpu_op = match step {
                EffectOp::Blur { radius } => GpuEffectOp::Blur { sigma: radius },
                EffectOp::Bloom {
                    threshold,
                    radius,
                    intensity,
                } => GpuEffectOp::Bloom {
                    threshold,
                    radius,
                    intensity,
                },
                EffectOp::Glow {
                    color,
                    radius,
                    intensity,
                } => GpuEffectOp::Glow {
                    color_vec4: self.push_vec4s([color]),
                    radius,
                    intensity,
                },
                EffectOp::Shadow {
                    offset,
                    radius,
                    color,
                } => GpuEffectOp::Shadow {
                    offset,
                    radius,
                    color_vec4: self.push_vec4s([color]),
                },
                EffectOp::ColorMatrix(m) => GpuEffectOp::ColorMatrix {
                    style_vec4: self.pack_color_matrix(m),
                },
                EffectOp::Custom {
                    desc,
                    params,
                    time,
                    scale,
                } => {
                    let slot = shader_slot(
                        &mut self.effect_shaders,
                        desc.id,
                        desc.spirv,
                        desc.msl,
                        desc.hlsl,
                    ) as u32;
                    let param_vec4 = if params.is_empty() {
                        0
                    } else {
                        self.push_vec4s(pack_f32_vec4s(&params))
                    };
                    GpuEffectOp::Custom {
                        slot,
                        param_vec4,
                        time,
                        scale,
                    }
                }
            };
            self.effect_ops.push(gpu_op);
        }
        let tail_mat = (!tail.is_identity()).then(|| self.pack_color_matrix(tail));
        (start, self.effect_ops.len() as u32 - start, tail_mat)
    }

    // Backdrop rect, radius, tint, scale, viewport, ops and blur region are all distinct inputs.
    #[allow(clippy::too_many_arguments)]
    fn encode_backdrop_cmd(
        &mut self,
        rect: Rect,
        radius: [f32; 4],
        tint: morf::Color,
        s: f32,
        viewport: [u32; 2],
        ops: &[EffectOp],
        blur_sigma: Option<f32>,
        reach_px: f32,
    ) {
        let (sr, tint_lin) = (scaled_rect(rect, s), tint.to_linear_rgba().to_array());
        if !tint_lin.iter().all(|v| v.is_finite()) {
            return;
        }
        let clip = self
            .clip_stack
            .last()
            .map(|&([x, y, w, h], _, _)| morf::geometry::Rect { x, y, w, h });
        let region = match blur_sigma {
            Some(sigma) => backdrop_blur_region(sr, sigma, viewport, clip),
            None => backdrop_effect_region(sr, reach_px, viewport, clip),
        };
        let Some(region) = region else { return };
        let [x0, y0, x1, y1] = region.pixels.map(|v| v as f32);
        if self.culled([x0, y0, x1 - x0, y1 - y0]) {
            return;
        }
        let (hx, hy, ta) = (sr[2] * 0.5, sr[3] * 0.5, tint_lin[3].clamp(0.0, 1.0));
        let (effects_start, effects_len, tail_mat) = self.pack_effect_ops(ops);
        let [sx0, sy0, _, _] = region.window;
        let sid = self.styles.len() as u32;
        self.styles.push(style_tri(
            [tint_lin[0] * ta, tint_lin[1] * ta, tint_lin[2] * ta, ta],
            clamp_radii(radius, sr[2], sr[3], s),
            [sr[0] + hx - sx0 as f32, sr[1] + hy - sy0 as f32, hx, hy],
        ));
        self.styles.push(style_tri(
            [tail_mat.map_or(-1.0, |v| v as f32), 0.0, 0.0, 0.0],
            region.window.map(|v| v as f32),
            region.pixels.map(|v| v as f32),
        ));
        let prim_idx = self.prims.len() as u32;
        let mut prim = GpuPrimitive::backdrop(&region, sid, 0);
        prim.payload = blur_sigma.unwrap_or(0.0);
        self.push_prim(prim);
        self.backdrops.push(GpuBackdrop {
            pixels: region.pixels,
            window: region.window,
            style_vec4: sid * 3,
            effects_start,
            effects_len,
            prim: prim_idx,
        });
    }

    #[inline]
    fn push_solid(&mut self, fill_linear: [f32; 4]) -> u32 {
        self.push_style_tri(fill_linear, [0.0; 4], [0.0; 4])
    }

    #[inline]
    fn push_style_tri(&mut self, fill: [f32; 4], border: [f32; 4], spec: [f32; 4]) -> u32 {
        self.push_style(style_tri(fill, border, spec))
    }

    fn push_style(&mut self, style: GpuStyle) -> u32 {
        if self.styles.last() == Some(&style) {
            return (self.styles.len() - 1) as u32;
        }
        let id = self.styles.len() as u32;
        self.styles.push(style);
        id
    }
}

#[inline]
const fn style_tri(
    fill_linear: [f32; 4],
    border_linear: [f32; 4],
    specular_linear: [f32; 4],
) -> GpuStyle {
    GpuStyle {
        fill_linear,
        border_linear,
        specular_linear,
    }
}

/// Whether the GPU quad primitive paints this quad exactly as the CPU does: one corner radius, a round
/// (not squircle) shape, a Q4.4-representable border, and a solid fill or an edge-to-edge axis-aligned linear ramp.
fn quad_exact(
    rect: Rect,
    radius: [f32; 4],
    squircle_n: f32,
    fill: Option<&Paint>,
    stroke: Option<&Border>,
    s: f32,
) -> bool {
    let paint_ok = match fill {
        None | Some(Paint::Solid(_)) => true,
        Some(Paint::Gradient(Gradient::Linear { start, end, .. })) => {
            (start.y == end.y && start.x == rect.x && end.x == rect.x + rect.w)
                || (start.x == end.x && start.y == rect.y && end.y == rect.y + rect.h)
        }
        Some(Paint::Gradient(_)) => false,
    };
    paint_ok
        && radius.iter().all(|&r| r == radius[0])
        && radius[0] * s <= 255.0
        && (!squircle_n.is_finite() || squircle_n <= 2.0)
        && stroke.is_none_or(|b| {
            b.align == BorderAlign::Inside
                && matches!(b.paint, Paint::Solid(_))
                && b.width * s <= 15.9375
        })
}

/// Peak linear RGBA across gradient stops (placed in `styles[s3]` so `hdr_peak` detects emissive gradient stops).
fn gradient_peak_rgba(stops: &[morf::geometry::vector::ColorStop]) -> [f32; 4] {
    stops.iter().fold([0.0; 4], |acc, st| {
        [
            acc[0].max(st.rgba[0]),
            acc[1].max(st.rgba[1]),
            acc[2].max(st.rgba[2]),
            acc[3].max(st.rgba[3]),
        ]
    })
}

#[inline]
fn shift_rect(r: [f32; 4], shift: [f32; 2]) -> [f32; 4] {
    [r[0] + shift[0], r[1] + shift[1], r[2], r[3]]
}

#[inline]
fn fbits(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

#[inline]
fn norm_pt(p: Point, n: [f32; 2]) -> Point {
    if n == [0.0, 0.0] {
        p
    } else {
        Point::new(p.x - n[0], p.y - n[1])
    }
}

fn draw_origin(draw: &Draw) -> [f32; 2] {
    let pt = match draw {
        Draw::Fill { path, .. } | Draw::Stroke { path, .. } => {
            path.cmds.iter().find_map(|c| match *c {
                PathCmd::MoveTo(p)
                | PathCmd::LineTo(p)
                | PathCmd::QuadTo(p, _)
                | PathCmd::CubicTo(p, _, _) => Some(p),
                PathCmd::Close => None,
            })
        }
        Draw::Polyline { points, .. } => points.first().map(|&(p, _)| p),
        _ => None,
    };
    match pt {
        Some(p) if p.x.is_finite() && p.y.is_finite() => [p.x, p.y],
        _ => [0.0, 0.0],
    }
}

fn gradient_params(
    g: &Gradient,
    s: f32,
    [ox, oy]: [f32; 2],
) -> (
    u32,
    [f32; 4],
    &[morf::geometry::vector::ColorStop],
    Option<[f32; 4]>,
) {
    let pt = |p: Point| (p.x * s + ox, p.y * s + oy);
    match g {
        Gradient::Linear { start, end, stops } => {
            let ((x0, y0), (x1, y1)) = (pt(*start), pt(*end));
            (1, [x0, y0, x1, y1], stops, None)
        }
        Gradient::LinearEx {
            start,
            end,
            spread,
            stops,
        } => {
            let ((x0, y0), (x1, y1)) = (pt(*start), pt(*end));
            (1 | (spread.code() << 3), [x0, y0, x1, y1], stops, None)
        }
        Gradient::Radial {
            center,
            radius,
            stops,
        }
        | Gradient::BoxRadial {
            center,
            radius,
            stops,
        } => {
            let (cx, cy) = pt(*center);
            (2, [cx, cy, radius * s, 0.0], stops, None)
        }
        Gradient::FocalRadial {
            center,
            radius,
            focal,
            focal_radius,
            spread,
            stops,
        } => {
            let ((cx, cy), (fx, fy)) = (pt(*center), pt(*focal));
            (
                4 | (spread.code() << 3),
                [cx, cy, radius * s, 0.0],
                stops,
                Some([fx, fy, focal_radius * s, 0.0]),
            )
        }
        Gradient::Conic {
            center,
            start_angle,
            stops,
        } => {
            let (cx, cy) = pt(*center);
            (3, [cx, cy, *start_angle, TAU], stops, None)
        }
        Gradient::ConicEx {
            center,
            start_angle,
            sweep_angle,
            spread,
            stops,
        } => {
            let (cx, cy) = pt(*center);
            (
                3 | (spread.code() << 3),
                [cx, cy, *start_angle, *sweep_angle],
                stops,
                None,
            )
        }
        Gradient::BoxLinear { angle_deg, stops } => {
            let a = angle_deg.to_radians();
            let (sn, cs) = (a.sin(), -a.cos());
            let len = sn.abs() + cs.abs();
            let (hx, hy) = (sn * len * 0.5, cs * len * 0.5);
            (
                1,
                [
                    (0.5 - hx) * s + ox,
                    (0.5 - hy) * s + oy,
                    (0.5 + hx) * s + ox,
                    (0.5 + hy) * s + oy,
                ],
                stops,
                None,
            )
        }
    }
}

#[inline]
fn clamp_radii(radii: [f32; 4], w: f32, h: f32, s: f32) -> [f32; 4] {
    let max_r = w.min(h) * 0.5;
    radii.map(|r| {
        if r.is_finite() {
            (r * s).clamp(0.0, max_r)
        } else {
            0.0
        }
    })
}

#[inline]
fn shift_cmd(cmd: PathCmd, n: [f32; 2]) -> PathCmd {
    match cmd {
        PathCmd::MoveTo(p) => PathCmd::MoveTo(norm_pt(p, n)),
        PathCmd::LineTo(p) => PathCmd::LineTo(norm_pt(p, n)),
        PathCmd::QuadTo(c, p) => PathCmd::QuadTo(norm_pt(c, n), norm_pt(p, n)),
        PathCmd::CubicTo(a, b, p) => PathCmd::CubicTo(norm_pt(a, n), norm_pt(b, n), norm_pt(p, n)),
        PathCmd::Close => PathCmd::Close,
    }
}

fn hash_path(h: &mut WordHasher, path: &Path, norm: [f32; 2]) {
    use std::hash::Hasher;
    let hp = |h: &mut WordHasher, p: Point| {
        h.write_u64(u64::from(fbits(p.x)) | (u64::from(fbits(p.y)) << 32));
    };
    h.write_u64(path.cmds.len() as u64);
    for &cmd in &path.cmds {
        match shift_cmd(cmd, norm) {
            PathCmd::MoveTo(p) => {
                h.write_u64(1);
                hp(h, p);
            }
            PathCmd::LineTo(p) => {
                h.write_u64(2);
                hp(h, p);
            }
            PathCmd::QuadTo(c, p) => {
                h.write_u64(3);
                hp(h, c);
                hp(h, p);
            }
            PathCmd::CubicTo(c1, c2, p) => {
                h.write_u64(4);
                hp(h, c1);
                hp(h, c2);
                hp(h, p);
            }
            PathCmd::Close => h.write_u64(5),
        }
    }
}

fn hash_geometry(draw: &Draw, norm: [f32; 2], scale_bits: u32) -> u64 {
    use std::hash::Hasher;
    let mut h = WordHasher::default();
    h.write_u32(scale_bits);
    match draw {
        Draw::Fill { path, rule, .. } => {
            h.write_u64(10 + *rule as u64);
            hash_path(&mut h, path, norm);
        }
        Draw::Stroke { path, style, .. } => {
            h.write_u64(20);
            for v in [style.width, style.miter_limit, style.dash_offset] {
                h.write_u32(fbits(v));
            }
            h.write_u64(
                (style.cap as u64) | ((style.join as u64) << 4) | ((style.dash.len() as u64) << 8),
            );
            for &d in &style.dash {
                h.write_u32(fbits(d));
            }
            hash_path(&mut h, path, norm);
        }
        Draw::Polyline { points, cap, .. } => {
            h.write_u64(30 + *cap as u64);
            h.write_u64(points.len() as u64);
            for &(p, w) in points {
                let q = norm_pt(p, norm);
                h.write_u64(u64::from(fbits(q.x)) | (u64::from(fbits(q.y)) << 32));
                h.write_u32(fbits(w));
            }
        }
        _ => h.write_u64(0),
    }
    h.finish()
}

fn same_shifted_path(p: &Path, na: [f32; 2], q: &Path, nb: [f32; 2]) -> bool {
    if na == [0.0, 0.0] && nb == [0.0, 0.0] {
        return p == q;
    }
    p.cmds.len() == q.cmds.len()
        && p.cmds
            .iter()
            .zip(&q.cmds)
            .all(|(&a, &b)| shift_cmd(a, na) == shift_cmd(b, nb))
}

/// Whether `a` (at local origin `na`) and `b` (at local origin `nb`) encode alike (same shape; paint may differ).
fn same_shifted_geometry(a: &Draw, na: [f32; 2], b: &Draw, nb: [f32; 2]) -> bool {
    match (a, b) {
        (
            Draw::Fill {
                path: p, rule: r1, ..
            },
            Draw::Fill {
                path: q, rule: r2, ..
            },
        ) => r1 == r2 && same_shifted_path(p, na, q, nb),
        (
            Draw::Stroke {
                path: p, style: x, ..
            },
            Draw::Stroke {
                path: q, style: y, ..
            },
        ) => x == y && same_shifted_path(p, na, q, nb),
        (
            Draw::Polyline {
                points: p, cap: x, ..
            },
            Draw::Polyline {
                points: q, cap: y, ..
            },
        ) => {
            if x != y || p.len() != q.len() {
                return false;
            }
            if na == [0.0, 0.0] && nb == [0.0, 0.0] {
                return p == q;
            }
            p.iter()
                .zip(q)
                .all(|(&(p0, w0), &(q0, w1))| norm_pt(p0, na) == norm_pt(q0, nb) && w0 == w1)
        }
        _ => false,
    }
}

/// Appends each tile of `tiles` overlapping optional `clip` and `cull`: its records after the styles, then its primitive.
// Styles, primitives, culling, shift, clip and tile records are all separate buffers/inputs.
#[allow(clippy::too_many_arguments)]
fn emit_stroke_runs(
    prims: &mut Vec<GpuPrimitive>,
    cull: &[[f32; 4]],
    dev_shift: [f32; 2],
    clip: [f32; 4],
    base_v4: u32,
    runs: &[StrokeRun],
    persist: bool,
    sid: u32,
    clip_id: u32,
) {
    let hit = |r: [f32; 4]| cull.is_empty() || cull.iter().any(|&c| overlaps(r, c));
    for run in runs {
        let Some(r) = clipped_stroke_rect(run.bounds, dev_shift, clip) else {
            continue;
        };
        if !hit(r) {
            continue;
        }
        let first = base_v4 + run.first_vec4;
        prims.push(if persist {
            GpuPrimitive::stroke_persistent(
                r, first, run.segs, run.closed, run.union, run.cap, run.join, sid, clip_id,
            )
        } else {
            GpuPrimitive::stroke(
                r, first, run.segs, run.closed, run.union, run.cap, run.join, sid, clip_id,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_tiles(
    styles: &mut Vec<GpuStyle>,
    prims: &mut Vec<GpuPrimitive>,
    cull: &[[f32; 4]],
    shift: [f32; 2],
    clip: Option<[f32; 4]>,
    records: &[GpuStyle],
    tiles: &[PathTile],
    mode: PathTileMode,
    sid: u32,
    clip_id: u32,
) {
    for t in tiles {
        let r = shift_rect(t.rect, shift);
        if clip.is_some_and(|cl| !overlaps(r, cl))
            || (!cull.is_empty() && !cull.iter().any(|&c| overlaps(r, c)))
        {
            continue;
        }
        let first = styles.len() as u32;
        if t.count >= WIDE_COUNT {
            styles.push(GpuStyle {
                fill_linear: wide_header(t.count),
                border_linear: [0.0; 4],
                specular_linear: [0.0; 4],
            });
        }
        styles.extend_from_slice(&records[t.first as usize..][..t.count as usize]);
        prims.push(GpuPrimitive::path(r, first, t.count, mode, sid, clip_id));
    }
}

/// Whole-pixel bounds of a path clip.
fn path_clip_bounds(edges: &[[f32; 4]]) -> [f32; 4] {
    morf::gpu::fill::edges_bounds(edges).map_or([0.0; 4], |b| {
        let mr = morf::gpu::mask_clip_rect(b);
        [mr.x, mr.y, mr.w, mr.h]
    })
}

#[inline]
fn scaled_rect(r: Rect, s: f32) -> [f32; 4] {
    [r.x * s, r.y * s, r.w * s, r.h * s]
}
#[inline]
fn geo_rect(r: morf::geometry::Rect, s: f32, o: [f32; 2]) -> [f32; 4] {
    [r.x * s + o[0], r.y * s + o[1], r.w * s, r.h * s]
}
#[inline]
fn pad_rect(r: [f32; 4], p: f32) -> [f32; 4] {
    [r[0] - p, r[1] - p, r[2] + 2.0 * p, r[3] + 2.0 * p]
}
fn pack_f32_vec4s(vals: &[f32]) -> impl Iterator<Item = [f32; 4]> + '_ {
    vals.chunks(4)
        .map(|c| core::array::from_fn(|i| c.get(i).copied().unwrap_or(0.0)))
}
fn shader_slot(
    list: &mut Vec<morf_hal_native::GpuShader<'static>>,
    id: u64,
    spirv: &'static [u32],
    msl: &'static str,
    hlsl: &'static str,
) -> usize {
    list.iter().position(|s| s.id == id).unwrap_or_else(|| {
        list.push(morf_hal_native::GpuShader {
            id,
            spirv,
            msl,
            hlsl,
        });
        list.len() - 1
    })
}
fn clamp_u32_rect(r: [f32; 4], vp: [u32; 2]) -> [u32; 4] {
    let (vw, vh) = (vp[0] as f32, vp[1] as f32);
    let (x0, y0) = (
        r[0].floor().clamp(0.0, vw) as u32,
        r[1].floor().clamp(0.0, vh) as u32,
    );
    let (x1, y1) = (
        (r[0] + r[2]).ceil().clamp(0.0, vw) as u32,
        (r[1] + r[3]).ceil().clamp(0.0, vh) as u32,
    );
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

#[inline]
fn normalize_start_rad(rad: f32) -> f32 {
    if !rad.is_finite() {
        return 0.0;
    }
    if (-PI..=PI).contains(&rad) {
        rad
    } else {
        (rad + PI).rem_euclid(TAU) - PI
    }
}

/// Paint of a quad with no fill (only its border shows).
const CLEAR: Paint = Paint::Solid([0.0; 4]);

#[inline]
fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    [
        x0,
        y0,
        (a[0] + a[2]).max(b[0] + b[2]) - x0,
        (a[1] + a[3]).max(b[1] + b[3]) - y0,
    ]
}
#[inline]
fn union_opt(a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> Option<[f32; 4]> {
    match (a, b) {
        (Some(a), Some(b)) => Some(union(a, b)),
        (a, b) => a.or(b),
    }
}

#[inline]
fn intersect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (x0, y0) = (a[0].max(b[0]), a[1].max(b[1]));
    [
        x0,
        y0,
        ((a[0] + a[2]).min(b[0] + b[2]) - x0).max(0.0),
        ((a[1] + a[3]).min(b[1] + b[3]) - y0).max(0.0),
    ]
}

/// The union of the device-px rects `cmds`' draws/quads are culled by in [`GpuSceneEncoder`] (`Some(None)`:
/// they draw nothing); `None` when a command is outside that set. A single `PaintCmd::Draws` span returns its
/// local extent (offset is applied in `plan_skips`); multi-command spans (e.g. `Ui::memo`) bake each `offset` in.
fn span_extent(cmds: &[PaintCmd], s: f32) -> Option<Option<[f32; 4]>> {
    let local_only = matches!(cmds, [PaintCmd::Draws { .. }]);
    cmds.iter().try_fold(None, |acc, c| match c {
        PaintCmd::Draw(d) => Some(union_opt(acc, draw_extent(d, s))),
        PaintCmd::Draws { draws, offset } => {
            let ext = draws
                .iter()
                .filter_map(|d| draw_extent(d, s))
                .reduce(union)
                .map(|r| {
                    if local_only {
                        r
                    } else {
                        shift_rect(r, [offset[0] * s, offset[1] * s])
                    }
                });
            Some(union_opt(acc, ext))
        }
        PaintCmd::Quad { rect, stroke, .. }
            if rect.x.is_finite()
                && rect.y.is_finite()
                && rect.w.is_finite()
                && rect.h.is_finite() =>
        {
            let sr = scaled_rect(*rect, s);
            let b = (sr[2] > 0.0 && sr[3] > 0.0).then(|| {
                pad_rect(
                    sr,
                    1.0 + stroke.as_ref().map_or(0.0, |b| (b.width * s).max(0.0)),
                )
            });
            Some(union_opt(acc, b))
        }
        _ => None,
    })
}

/// Conservative device-px rect [`GpuSceneEncoder::encode_draw`] culls `draw` by (via `Draw::fast_bounds` so
/// culled paths avoid `detect_circular_arc` and cubic-root `Path::bounds`); `None` when it draws nothing.
fn draw_extent(draw: &Draw, s: f32) -> Option<[f32; 4]> {
    if let Draw::Text(t) = draw {
        let b = t.ink_bounds_scaled(s)?;
        return Some([b.x, b.y, b.w, b.h]);
    }
    let b = draw.fast_bounds()?;
    if matches!(
        draw,
        Draw::Clip { .. } | Draw::ClipRounded { .. } | Draw::ClipPath { .. }
    ) && (b.w <= 0.0 || b.h <= 0.0)
    {
        return None;
    }
    let sr = geo_rect(b, s, [0.0, 0.0]);
    let pad = if matches!(
        draw,
        Draw::Columns { .. } | Draw::Image { .. } | Draw::GraphFill { .. }
    ) {
        0.0
    } else {
        1.0
    };
    Some(pad_rect(sr, pad))
}

#[inline]
fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

/// Upfront GPU effect/HDR/tile-merge requirements scanned from a `ResolvedScene` before encoding.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SceneGpuReq {
    pub scene_has_effects: bool,
    pub tile_merges_tiles: bool,
    pub tile_has_effects: bool,
    pub tile_hdr_peak: f32,
    pub merged_hdr_peak: f32,
}

pub(crate) fn gradient_stops(g: &Gradient) -> &[morf::geometry::vector::ColorStop] {
    match g {
        Gradient::Linear { stops, .. }
        | Gradient::LinearEx { stops, .. }
        | Gradient::Radial { stops, .. }
        | Gradient::FocalRadial { stops, .. }
        | Gradient::Conic { stops, .. }
        | Gradient::ConicEx { stops, .. }
        | Gradient::BoxLinear { stops, .. }
        | Gradient::BoxRadial { stops, .. } => stops,
    }
}

fn rgb_peak(c: [f32; 4]) -> f32 {
    0.0f32.max(c[0]).max(c[1]).max(c[2])
}

fn paint_peak(p: &Paint) -> f32 {
    match p {
        Paint::Solid(c) => rgb_peak(*c),
        Paint::Gradient(g) => gradient_stops(g)
            .iter()
            .fold(0.0f32, |m, st| m.max(rgb_peak(st.rgba))),
    }
}

fn draw_peak(d: &Draw) -> f32 {
    match d {
        Draw::Fill { paint, .. }
        | Draw::Stroke { paint, .. }
        | Draw::Polyline { paint, .. }
        | Draw::Wedge { paint, .. } => paint_peak(paint),
        Draw::Columns { peak, .. } => rgb_peak(*peak),
        Draw::GraphFill { fill_pos, .. } => rgb_peak(*fill_pos),
        Draw::Text(t) => rgb_peak(t.color),
        Draw::Image { style, .. } => rgb_peak(style.tint),
        Draw::Clip { ops, .. } | Draw::ClipRounded { ops, .. } | Draw::ClipPath { ops, .. } => {
            ops.iter().fold(0.0f32, |m, op| m.max(draw_peak(op)))
        }
        Draw::Hit { .. } => 0.0,
    }
}

fn cmd_is_gpu_effect(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::BackdropBlur { .. }
            | PaintCmd::BackdropEffect { .. }
            | PaintCmd::PushLayer { .. }
            | PaintCmd::Shader { .. }
    ) || matches!(cmd, PaintCmd::SetBlend(m) if *m != BlendMode::SrcOver)
}

/// Whether `scene` declares any effect/shader/non-SrcOver-blend command (same predicate as
/// [`scan_scene_gpu_requirements`], so full-frame tracking never disagrees with partial scans on
/// culled/offscreen effect commands).
pub(crate) fn scene_has_gpu_effects(scene: &ResolvedScene) -> bool {
    scene.commands.iter().any(cmd_is_gpu_effect)
}

pub(crate) fn scan_scene_gpu_requirements(
    scene: &ResolvedScene,
    s: f32,
    tiles: &[[u32; 4]],
    merged: Option<[u32; 4]>,
) -> SceneGpuReq {
    let mut tbuf = [[0.0f32; 4]; 16];
    let tlen = tiles.len().min(tbuf.len());
    for (dst, src) in tbuf[..tlen].iter_mut().zip(tiles) {
        *dst = src.map(|v| v as f32);
    }
    let tf = &tbuf[..tlen];
    let mf = merged.map(|m| m.map(|v| v as f32));
    let color_peak = |c: morf::Color| rgb_peak(c.to_linear_rgba().to_array());
    let mut req = SceneGpuReq::default();
    let mut blend = BlendMode::SrcOver;
    for cmd in &scene.commands {
        req.scene_has_effects |= cmd_is_gpu_effect(cmd);
        let (r, peak) = match cmd {
            PaintCmd::SetBlend(m) => {
                blend = *m;
                continue;
            }
            PaintCmd::BackdropBlur { rect, blur_px, .. } => {
                let b = pad_rect(scaled_rect(*rect, s), blur_px.max(0.0) * s * 3.0 + 4.0);
                if tf.iter().any(|&t| overlaps(b, t)) {
                    req.tile_merges_tiles = true;
                    req.tile_has_effects = true;
                }
                continue;
            }
            PaintCmd::BackdropEffect { rect, effects, .. }
            | PaintCmd::PushLayer {
                bounds: rect,
                effects,
                ..
            } => {
                let b = pad_rect(scaled_rect(*rect, s), effects.reach_px(s) + 2.0);
                if tf.iter().any(|&t| overlaps(b, t)) {
                    req.tile_merges_tiles = true;
                    req.tile_has_effects = true;
                }
                continue;
            }
            PaintCmd::Shader { rect, .. } => {
                req.tile_has_effects |= tf
                    .iter()
                    .any(|&t| overlaps(pad_rect(scaled_rect(*rect, s), 2.0), t));
                continue;
            }
            PaintCmd::Quad {
                rect, fill, stroke, ..
            } => {
                let pad = stroke.as_ref().map_or(0.0, |b| b.width.max(0.0) * s) + 2.0;
                let p = fill
                    .as_ref()
                    .map_or(0.0, paint_peak)
                    .max(stroke.as_ref().map_or(0.0, |b| paint_peak(&b.paint)));
                (Some(pad_rect(scaled_rect(*rect, s), pad)), p)
            }
            PaintCmd::TopSpecular { rect, color, .. } | PaintCmd::Text { rect, color, .. } => (
                Some(pad_rect(scaled_rect(*rect, s), 4.0)),
                color_peak(*color),
            ),
            PaintCmd::Shadow {
                rect,
                offset,
                blur,
                spread,
                color,
                ..
            } => {
                let pad = (blur.abs() * 3.0 + spread.abs() + offset[0].abs().max(offset[1].abs()))
                    * s
                    + 4.0;
                (
                    Some(pad_rect(scaled_rect(*rect, s), pad)),
                    color_peak(*color),
                )
            }
            PaintCmd::Image { rect, style, .. } => (
                Some(pad_rect(scaled_rect(*rect, s), 2.0)),
                rgb_peak(style.tint),
            ),
            PaintCmd::Weld { fill, stroke, .. } => (
                None,
                color_peak(*fill).max(stroke.as_ref().map_or(0.0, |b| paint_peak(&b.paint))),
            ),
            PaintCmd::Draw(d) => (None, draw_peak(d)),
            PaintCmd::Draws { draws, .. } => {
                (None, draws.iter().fold(0.0f32, |m, d| m.max(draw_peak(d))))
            }
            _ => continue,
        };
        if r.is_none_or(|b| tf.iter().any(|&t| overlaps(b, t))) {
            req.tile_hdr_peak = req.tile_hdr_peak.max(peak);
            req.tile_has_effects |= blend != BlendMode::SrcOver;
        }
        if mf.is_some_and(|m| r.is_none_or(|b| overlaps(b, m))) {
            req.merged_hdr_peak = req.merged_hdr_peak.max(peak);
        }
    }
    req
}

impl GpuSceneEncoder {
    /// `line` shaped by `face` at `size` px with `axes` and OpenType `features`, from the cache when this exact line was shaped before.
    #[allow(clippy::too_many_arguments)]
    fn shaped(
        &mut self,
        face: &FontFace,
        face_hash: u64,
        axes_hash: u64,
        line: &str,
        size: f32,
        axes: &[(&str, f32)],
        features: &[([u8; 4], bool)],
    ) -> std::sync::Arc<[(usize, morf::font::ShapedGlyph)]> {
        let mut key = face_hash
            ^ axes_hash.rotate_left(17)
            ^ u64::from(size.to_bits()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for &b in line.as_bytes() {
            key = (key ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        for &(tag, on) in features {
            let v = u64::from(u32::from_le_bytes(tag)) ^ (u64::from(on) << 32);
            key = (key ^ v).wrapping_mul(0x0100_0000_01b3);
        }
        let (frame, sb) = (self.frame, size.to_bits());
        let bucket = self.shapes.entry(key).or_default();
        if let Some(e) = bucket.iter_mut().find(|e| {
            e.face == face_hash
                && e.size == sb
                && e.axes == axes_hash
                && e.features.as_ref() == features
                && *e.text == *line
        }) {
            e.used = frame;
            return std::sync::Arc::clone(&e.glyphs);
        }
        let glyphs: std::sync::Arc<[(usize, morf::font::ShapedGlyph)]> = face
            .shape_text_with_fallbacks_and_features(line, size, axes, features)
            .into();
        bucket.push(ShapeEntry {
            face: face_hash,
            size: sb,
            axes: axes_hash,
            features: features.into(),
            text: line.into(),
            used: frame,
            glyphs: std::sync::Arc::clone(&glyphs),
        });
        glyphs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::KeyedSpan;
    use morf::geometry::Point;
    use morf::geometry::vector::{Cap, Join, Path, StrokeStyle};

    #[test]
    fn unkeyed_animated_geometry_stays_flat_for_2000_frames() {
        let mut enc = GpuSceneEncoder::new();
        enc.set_persistent_records(true);

        for frame in 0..2_000u32 {
            let phase = frame as f32 * 0.05;
            let mut fill_path = Path::new();
            fill_path.move_to(Point::new(10.0, 20.0 + phase.sin() * 10.0));
            fill_path.line_to(Point::new(80.0, 30.0 + phase.cos() * 10.0));
            fill_path.line_to(Point::new(40.0, 90.0));
            fill_path.close();

            let mut stroke_path = Path::new();
            stroke_path.move_to(Point::new(0.0, 100.0));
            for i in 1..12 {
                stroke_path.line_to(Point::new(
                    i as f32 * 10.0,
                    100.0 + (phase + i as f32 * 0.4).sin() * 20.0,
                ));
            }
            let poly: Vec<(Point, f32)> = (0..8)
                .map(|i| {
                    (
                        Point::new(i as f32 * 12.0, 150.0 + (phase + i as f32).cos() * 8.0),
                        2.0,
                    )
                })
                .collect();

            let scene = ResolvedScene {
                keyed: Vec::new(),
                groups: Vec::new(),
                node_count: 1,
                commands: vec![PaintCmd::Draws {
                    draws: std::sync::Arc::from(vec![
                        Draw::Fill {
                            path: fill_path,
                            rule: FillRule::NonZero,
                            paint: Paint::Solid([0.8, 0.3, 0.2, 1.0]),
                        },
                        Draw::Stroke {
                            path: stroke_path,
                            paint: Paint::Solid([0.2, 0.8, 0.5, 1.0]),
                            style: StrokeStyle {
                                width: 2.0,
                                cap: Cap::Round,
                                join: Join::Round,
                                ..StrokeStyle::default()
                            },
                        },
                        Draw::Polyline {
                            points: poly,
                            cap: Cap::Round,
                            paint: Paint::Solid([0.3, 0.5, 1.0, 1.0]),
                        },
                    ]),
                    offset: [0.0, 0.0],
                }],
            };
            enc.encode(&scene, 1.0, [256, 256], None);
            assert!(enc.is_complete());
            assert_eq!(
                enc.record_arena().tail(),
                0,
                "frame {frame}: unkeyed geometry must not grow RecordArena"
            );
            assert_eq!(
                enc.record_arena().pending_bytes(),
                0,
                "frame {frame}: unkeyed geometry must not stage persistent records"
            );
            assert_eq!(enc.record_arena().free_fragment_count(), 0);
            assert_eq!(
                enc.cached_geo_count(),
                0,
                "frame {frame}: unkeyed geometry must not accumulate in cached slab"
            );
        }

        // Keyed retained drawing still uses RecordArena as expected.
        let mut keyed_path = Path::new();
        keyed_path.move_to(Point::new(10.0, 10.0));
        keyed_path.line_to(Point::new(60.0, 10.0));
        keyed_path.line_to(Point::new(35.0, 50.0));
        keyed_path.close();
        let keyed_scene = ResolvedScene {
            keyed: vec![KeyedSpan {
                start: 0,
                len: 1,
                drawing: 7,
            }],
            groups: Vec::new(),
            node_count: 1,
            commands: vec![PaintCmd::Draws {
                draws: std::sync::Arc::from(vec![Draw::Fill {
                    path: keyed_path,
                    rule: FillRule::NonZero,
                    paint: Paint::Solid([1.0, 1.0, 1.0, 1.0]),
                }]),
                offset: [0.0, 0.0],
            }],
        };
        enc.encode(&keyed_scene, 1.0, [256, 256], None);
        assert!(
            enc.record_arena().tail() > 0,
            "keyed geometry must still retain in RecordArena"
        );
        assert_eq!(enc.cached_geo_count(), 1);
    }

    #[test]
    fn unkeyed_and_keyed_encode_identical_prims_and_styles() {
        let mut fill_path = Path::new();
        fill_path.move_to(Point::new(12.0, 18.0));
        fill_path.line_to(Point::new(76.0, 24.0));
        fill_path.line_to(Point::new(44.0, 82.0));
        fill_path.close();

        let mut stroke_path = Path::new();
        stroke_path.move_to(Point::new(8.0, 96.0));
        stroke_path.line_to(Point::new(48.0, 128.0));
        stroke_path.line_to(Point::new(96.0, 108.0));

        let poly = vec![
            (Point::new(14.0, 160.0), 2.0),
            (Point::new(54.0, 178.0), 3.5),
            (Point::new(94.0, 162.0), 1.5),
        ];

        let draws: std::sync::Arc<[Draw]> = std::sync::Arc::from(vec![
            Draw::Fill {
                path: fill_path,
                rule: FillRule::NonZero,
                paint: Paint::Solid([0.8, 0.3, 0.2, 1.0]),
            },
            Draw::Stroke {
                path: stroke_path,
                paint: Paint::Solid([0.2, 0.8, 0.5, 1.0]),
                style: StrokeStyle {
                    width: 2.5,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            },
            Draw::Polyline {
                points: poly,
                cap: Cap::Round,
                paint: Paint::Solid([0.3, 0.5, 1.0, 1.0]),
            },
        ]);
        let unkeyed_scene = ResolvedScene {
            keyed: Vec::new(),
            groups: Vec::new(),
            node_count: 1,
            commands: vec![PaintCmd::Draws {
                draws: std::sync::Arc::clone(&draws),
                offset: [7.5, 11.25],
            }],
        };
        let keyed_scene = ResolvedScene {
            keyed: vec![KeyedSpan {
                start: 0,
                len: 1,
                drawing: 99,
            }],
            groups: Vec::new(),
            node_count: 1,
            commands: vec![PaintCmd::Draws {
                draws,
                offset: [7.5, 11.25],
            }],
        };

        let mut enc_u = GpuSceneEncoder::new();
        let mut enc_k = GpuSceneEncoder::new();
        enc_u.encode(&unkeyed_scene, 2.0, [320, 420], None);
        enc_k.encode(&keyed_scene, 2.0, [320, 420], None);
        assert_eq!(
            enc_u.prims(),
            enc_k.prims(),
            "unkeyed and keyed prims must match bit-for-bit"
        );
        assert_eq!(
            enc_u.styles(),
            enc_k.styles(),
            "unkeyed and keyed styles must match bit-for-bit"
        );
    }

    fn linear_gradient_quad(x: f32, c0: [f32; 3], c1: [f32; 3]) -> PaintCmd {
        PaintCmd::Quad {
            rect: Rect::new(x, 0.0, 4.0, 20.0),
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Gradient(Gradient::linear(
                Point::new(x, 0.0),
                Point::new(x + 4.0, 0.0),
                vec![
                    morf::geometry::vector::ColorStop {
                        offset: 0.0,
                        rgba: [c0[0], c0[1], c0[2], 1.0],
                    },
                    morf::geometry::vector::ColorStop {
                        offset: 1.0,
                        rgba: [c1[0], c1[1], c1[2], 1.0],
                    },
                ],
            ))),
            stroke: None,
        }
    }

    #[test]
    fn color_ramp_overflow_triggers_fallback_without_corrupting_existing_rows() {
        let mut commands: Vec<PaintCmd> = (0..ColorRampAtlas::MAX_ROWS)
            .map(|i| {
                let v = (i as f32) / (ColorRampAtlas::MAX_ROWS as f32);
                linear_gradient_quad(i as f32, [v, 0.1, 0.2], [0.2, v, 0.8])
            })
            .collect();

        let scene_256 = ResolvedScene {
            keyed: Vec::new(),
            groups: Vec::new(),
            node_count: commands.len(),
            commands: commands.clone(),
        };
        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene_256, 1.0, [512, 64], None);
        assert!(enc.is_complete());
        assert_eq!(enc.fallback(), None);
        assert_eq!(enc.ramp_atlas().row_count(), ColorRampAtlas::MAX_ROWS);

        let snapshots: Vec<Vec<[f32; 4]>> = (0..ColorRampAtlas::MAX_ROWS)
            .map(|row| enc.ramp_atlas().row_pixels(row).expect("row").to_vec())
            .collect();

        // Add a 257th distinct gradient to the same frame: must trip Fallback::ColorRamps
        // without corrupting any of rows 0..256.
        commands.push(linear_gradient_quad(
            256.0,
            [0.99, 0.99, 0.01],
            [0.01, 0.99, 0.99],
        ));
        let scene_257 = ResolvedScene {
            keyed: Vec::new(),
            groups: Vec::new(),
            node_count: commands.len(),
            commands,
        };
        enc.encode(&scene_257, 1.0, [512, 64], None);
        assert!(!enc.is_complete());
        assert_eq!(enc.fallback(), Some(Fallback::ColorRamps));
        for (row, expected) in snapshots.iter().enumerate() {
            assert_eq!(
                enc.ramp_atlas().row_pixels(row as u32),
                Some(expected.as_slice()),
                "row {row} must remain unmodified when 257th ramp overflows"
            );
        }
    }

    #[test]
    fn static_gradient_ramp_survives_300_frames_of_animated_gradients() {
        let mut enc = GpuSceneEncoder::new();
        let static_quad = linear_gradient_quad(0.0, [0.05, 0.15, 0.95], [0.95, 0.85, 0.05]);
        let mut row_a: Option<u32> = None;
        let mut pixels_a: Vec<[f32; 4]> = Vec::new();

        for frame in 0..300u32 {
            let v = ((frame + 1) as f32) / 512.0;
            let anim_quad = linear_gradient_quad(10.0, [v, 0.4, 0.2], [0.2, v, 0.7]);
            let scene = ResolvedScene {
                keyed: Vec::new(),
                groups: Vec::new(),
                node_count: 2,
                commands: vec![static_quad.clone(), anim_quad],
            };
            enc.encode(&scene, 1.0, [128, 64], None);
            assert!(enc.is_complete(), "frame {frame}: unexpected fallback");
            assert_eq!(enc.fallback(), None);

            // First quad payload encodes (row * 4 + dir + 1) as f32.
            let payload = enc.prims()[0].payload as u32;
            assert!(payload >= 1, "frame {frame}: missing gradient payload");
            let cur_row = (payload - 1) / 4;
            match row_a {
                None => {
                    row_a = Some(cur_row);
                    pixels_a = enc
                        .ramp_atlas()
                        .row_pixels(cur_row)
                        .expect("static ramp pixels")
                        .to_vec();
                }
                Some(expected_row) => {
                    assert_eq!(
                        cur_row, expected_row,
                        "frame {frame}: static ramp row id drifted"
                    );
                    assert_eq!(
                        enc.ramp_atlas().row_pixels(expected_row),
                        Some(pixels_a.as_slice()),
                        "frame {frame}: static ramp pixels corrupted under animated churn"
                    );
                }
            }
        }
    }

    #[test]
    fn animated_keyed_drawing_with_identical_geometry_keeps_by_drawing_bounded() {
        use morf::KeyedSpan;
        use morf::geometry::Point;
        use morf::geometry::vector::{Draw, Paint, Path};

        let mut path = Path::new();
        path.move_to(Point::new(10.0, 10.0));
        path.line_to(Point::new(90.0, 12.0));
        path.line_to(Point::new(82.0, 50.0));
        path.line_to(Point::new(45.0, 58.0));
        path.line_to(Point::new(12.0, 44.0));
        path.close();

        let mut enc = GpuSceneEncoder::new();
        for i in 1..=2_000u64 {
            let color = [((i % 255) as f32) / 255.0, 0.4, 0.7, 1.0];
            let scene = ResolvedScene {
                keyed: vec![KeyedSpan {
                    drawing: i,
                    start: 0,
                    len: 1,
                }],
                groups: Vec::new(),
                node_count: 1,
                commands: vec![PaintCmd::Draws {
                    draws: std::sync::Arc::from([Draw::Fill {
                        path: path.clone(),
                        paint: Paint::Solid(color),
                        rule: morf::geometry::vector::FillRule::NonZero,
                    }]),
                    offset: [0.0, 0.0],
                }],
            };
            enc.encode(&scene, 1.0, [128, 64], None);
            assert!(
                !enc.by_drawing.is_empty(),
                "frame {i}: keyed vector draw must exercise by_drawing cache"
            );
            assert!(
                enc.by_drawing.len() <= SHAPE_KEEP_FRAMES as usize + 16,
                "frame {i}: by_drawing leaked unboundedly ({} entries, limit {})",
                enc.by_drawing.len(),
                SHAPE_KEEP_FRAMES as usize + 16
            );
        }
        assert!(
            enc.by_drawing.len() <= SHAPE_KEEP_FRAMES as usize + 16,
            "final by_drawing len {} exceeds bound",
            enc.by_drawing.len()
        );
    }

    #[test]
    fn clipped_keyed_draws_populate_by_drawing_and_culled_clip_path_skips() {
        use morf::KeyedSpan;
        use morf::geometry::Point;
        use morf::geometry::vector::{Draw, FillRule, Paint, Path};

        let mut clip_path = Path::new();
        clip_path.move_to(Point::new(10.0, 10.0));
        clip_path.line_to(Point::new(90.0, 10.0));
        clip_path.line_to(Point::new(90.0, 50.0));
        clip_path.line_to(Point::new(10.0, 50.0));
        clip_path.close();

        let mut inner = Path::new();
        inner.move_to(Point::new(12.0, 12.0));
        inner.line_to(Point::new(88.0, 14.0));
        inner.line_to(Point::new(86.0, 48.0));
        inner.line_to(Point::new(14.0, 46.0));
        inner.close();

        let scene = ResolvedScene {
            keyed: vec![KeyedSpan {
                drawing: 0xC11F_CAFE,
                start: 0,
                len: 1,
            }],
            groups: Vec::new(),
            node_count: 1,
            commands: vec![PaintCmd::Draws {
                draws: std::sync::Arc::from([Draw::clip_path(
                    clip_path,
                    FillRule::NonZero,
                    vec![Draw::Fill {
                        path: inner,
                        paint: Paint::Solid([0.3, 0.7, 1.0, 1.0]),
                        rule: FillRule::NonZero,
                    }],
                )]),
                offset: [0.0, 0.0],
            }],
        };

        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, 1.0, [128, 64], None);
        let entries_after_first = enc.by_drawing.len();
        assert!(
            entries_after_first > 0,
            "keyed fill inside Draw::ClipPath must populate by_drawing on first frame"
        );
        assert!(!enc.prims().is_empty());

        // Second visible frame with the same drawing key must hit by_drawing with zero churn.
        enc.encode(&scene, 1.0, [128, 64], None);
        assert_eq!(
            enc.by_drawing.len(),
            entries_after_first,
            "second visible frame must reuse existing by_drawing entry without growing"
        );
        assert!(!enc.prims().is_empty());

        // Damage rect completely outside the ClipPath bounds must cull before flattening/emitting.
        enc.set_cull(Some([100.0, 0.0, 28.0, 64.0]));
        enc.encode(&scene, 1.0, [128, 64], None);
        assert!(
            enc.prims().is_empty(),
            "culled Draw::ClipPath must emit zero primitives"
        );
        assert!(
            enc.styles().is_empty(),
            "culled Draw::ClipPath must emit zero clip styles"
        );
    }

    #[test]
    fn l4a13_complex_path_clip_retains_scratch_capacity_across_frames() {
        let mut clip = Path::new();
        let n = 64usize;
        for i in 0..n {
            let a = (i as f32 / n as f32) * core::f32::consts::TAU;
            let p = Point::new(64.0 + 48.0 * a.cos(), 64.0 + 48.0 * a.sin());
            if i == 0 {
                clip.move_to(p);
            } else {
                clip.line_to(p);
            }
        }
        clip.close();

        let mut inner = Path::new();
        inner.move_to(Point::new(10.0, 10.0));
        inner.line_to(Point::new(118.0, 10.0));
        inner.line_to(Point::new(118.0, 118.0));
        inner.line_to(Point::new(10.0, 118.0));
        inner.close();

        let draw = Draw::ClipPath {
            path: clip,
            rule: FillRule::NonZero,
            ops: vec![Draw::Fill {
                path: inner,
                paint: Paint::Solid([0.8, 0.4, 0.2, 1.0]),
                rule: FillRule::NonZero,
            }],
        };
        let scene = ResolvedScene {
            commands: vec![PaintCmd::Draws {
                draws: std::sync::Arc::from([draw]),
                offset: [0.0, 0.0],
            }],
            ..ResolvedScene::default()
        };

        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, 1.0, [128, 128], None);
        let prims_cap = enc.clip_scratch_prims.capacity();
        let made_cap = enc.clip_scratch_made.capacity();
        let near_cap = enc.clip_scratch_near.capacity();
        assert!(
            prims_cap > 0,
            "first complex clip must populate prims scratch"
        );
        assert!(
            made_cap > 0,
            "first complex clip must populate made map scratch"
        );
        assert!(
            near_cap > 0,
            "first complex clip must populate near scratch"
        );

        let prims_ptr = enc.clip_scratch_prims.as_ptr();
        let near_ptr = enc.clip_scratch_near.as_ptr();
        enc.encode(&scene, 1.0, [128, 128], None);
        assert_eq!(enc.clip_scratch_prims.capacity(), prims_cap);
        assert_eq!(enc.clip_scratch_prims.as_ptr(), prims_ptr);
        assert_eq!(enc.clip_scratch_made.capacity(), made_cap);
        assert_eq!(enc.clip_scratch_near.capacity(), near_cap);
        assert_eq!(enc.clip_scratch_near.as_ptr(), near_ptr);
    }
}
