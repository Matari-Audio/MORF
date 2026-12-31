#![forbid(unsafe_code)]
//! Tree-ordered `PaintCmd` draw list and HiDPI-scaled `SoftwareRenderer` backed by `morf-gpu` & `morf-text`.

use crate::draw_hash::Mix64;
use crate::dsl::TextAlign;
use morf_core::Rect;
pub use morf_font::placement::fallback_glyph_bits;
use morf_font::placement::{
    FallbackLineMetrics, LineMetrics, PackedAxes, TextAlignMode, align_line_x, outline_for_render,
    resolve_glyph_face, text_ink_bounds,
};
use morf_geometry::vector::{Border, BorderAlign, Draw, Gradient, Paint};
use morf_gpu::compositor::{ClipMask, LinearFramebuffer, TileGrid};
use morf_text::{CachedGlyph, RasterGlyphCache, RasterGlyphKey, quantize_subpixel_x, wrap_lines};
use morf_theme::{Color, LinearRgba};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum PaintCmd {
    Quad {
        rect: Rect,
        radius: [f32; 4],
        squircle_n: f32,
        fill: Option<Paint>,
        stroke: Option<Border>,
    },
    BackdropBlur {
        rect: Rect,
        radius: [f32; 4],
        blur_px: f32,
        tint: Color,
    },
    /// Backdrop effect chain (`Blur`, `ColorMatrix`, custom `sample(uv)` shaders) over `rect`.
    BackdropEffect {
        rect: Rect,
        radius: [f32; 4],
        effects: crate::EffectChain,
        tint: Color,
    },
    TopSpecular {
        rect: Rect,
        radius: [f32; 4],
        color: Color,
    },
    Shadow {
        rect: Rect,
        radius: [f32; 4],
        offset: [f32; 2],
        blur: f32,
        spread: f32,
        color: Color,
        inset: bool,
    },
    Weld {
        plates: Vec<(Rect, f32)>,
        k: f32,
        fill: Color,
        stroke: Option<Border>,
    },
    Draw(Draw),
    /// Shared local `(0, 0)`-origin vector draws shifted by `offset` (logical px) when rendered.
    Draws {
        draws: Arc<[Draw]>,
        offset: [f32; 2],
    },
    /// `image` over `rect`, configured by `style` (filter, tint, fit, rounded crop, 9-slice).
    Image {
        rect: Rect,
        image: crate::image::Image,
        style: crate::image::ImageStyle,
    },
    Text {
        rect: Rect,
        text: crate::dsl::TextStr,
        size_px: f32,
        color: Color,
        font: Option<Arc<morf_font::FontFace>>,
        weight: u16,
        axes: Vec<([u8; 4], f32)>,
        features: Vec<([u8; 4], bool)>,
        align: TextAlign,
        max_lines: Option<usize>,
        wrap: bool,
    },
    /// A custom fill over `rect` (corner `radius`): `shader`'s CPU route here, its SPIR-V on the GPU. `time` is
    /// the frame clock in s (0 for shaders that do not read it).
    Shader {
        rect: Rect,
        radii: [f32; 4],
        shader: &'static crate::ShaderDesc,
        params: Vec<f32>,
        time: f32,
        pointer: [f32; 2],
        hovered: bool,
        data: Option<crate::ShaderData>,
        image: Option<crate::image::Image>,
        ramp: Option<Vec<morf_geometry::vector::ColorStop>>,
    },
    SetBlend(morf_gpu::BlendMode),
    PushClip(Rect),
    /// Pushes a rounded or squircle clip mask (`squircle_n = 2.0` for circular corners); paired with [`Self::PopClip`].
    PushRoundedClip {
        rect: Rect,
        radius: [f32; 4],
        squircle_n: f32,
    },
    /// Pushes an arbitrary closed-path clip mask evaluated with exact-area coverage under `rule`; paired with [`Self::PopClip`].
    PushPathClip {
        path: morf_geometry::vector::Path,
        rule: morf_geometry::vector::FillRule,
    },
    PopClip,
    /// Pushes an isolated linear layer over `bounds` (expanded by `effects.reach_px(scale)`).
    PushLayer {
        bounds: Rect,
        opacity: f32,
        blend: crate::BlendMode,
        mask: Option<Paint>,
        effects: crate::EffectChain,
    },
    /// Pops the top layer, runs its effect chain, and composites it back onto the parent target.
    PopLayer,
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedScene {
    pub commands: Vec<PaintCmd>,
    pub node_count: usize,
    /// Where keyed canvases' draws sit in `commands`. A drawing id names one list of commands for good: every span
    /// with the same `drawing`, in this scene or any other, holds equal commands, so a consumer may keep work it
    /// did for a drawing (diff records, encode culling) and reuse it whenever the id comes back.
    pub keyed: Vec<KeyedSpan>,
    /// Preorder container command ranges with conservative logical-px ink bounds (zgui `Pass::descends`, `c41886b`).
    pub groups: Vec<GroupSpan>,
}

/// `len` commands from `start` in [`ResolvedScene::commands`], all of them one keyed drawing's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyedSpan {
    pub drawing: u64,
    pub start: usize,
    pub len: usize,
}

/// `len` balanced non-overlay commands from `start` in [`ResolvedScene::commands`] whose ink lies in `bounds` (logical px).
/// `hash` is a non-zero structural content+bounds hash of `commands[start..start + len]`, or `0` when unhashed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupSpan {
    pub start: usize,
    pub len: usize,
    pub bounds: Rect,
    pub hash: u64,
}

impl KeyedSpan {
    /// A drawing id no earlier call returned (in this process).
    #[must_use]
    pub fn fresh_drawing() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub struct Pixmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
    id: u64,
    generation: u64,
}

impl Clone for Pixmap {
    fn clone(&self) -> Self {
        Self {
            width: self.width,
            height: self.height,
            data: self.data.clone(),
            id: Self::fresh_id(),
            generation: 0,
        }
    }
}

impl PartialEq for Pixmap {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.data == other.data
    }
}

impl Eq for Pixmap {}

impl Pixmap {
    /// Upper byte cap above which oversized pixmap capacity is trimmed when shrinking to less
    /// than half the allocated buffer, avoiding both per-drag reallocation and unbounded retention.
    pub const MAX_RETAINED_BYTES: usize = 32 * 1024 * 1024;

    fn fresh_id() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            data: vec![
                0;
                (width as usize)
                    .checked_mul(height as usize)
                    .and_then(|n| n.checked_mul(4))
                    .expect("pixmap overflow")
            ],
            id: Self::fresh_id(),
            generation: 0,
        }
    }
    /// Resizes the pixmap in place while reusing its existing `Vec<u8>` capacity across live
    /// resizes (shrinking only when capacity exceeds both `2×` needed bytes and
    /// [`Self::MAX_RETAINED_BYTES`]).
    pub fn resize_in_place(&mut self, width: u32, height: u32) {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .expect("pixmap overflow");
        if self.width == width && self.height == height && self.data.len() == len {
            return;
        }
        self.width = width;
        self.height = height;
        if len <= self.data.capacity() {
            let old_len = self.data.len();
            if len <= old_len {
                self.data.truncate(len);
                self.data.fill(0);
            } else {
                self.data.fill(0);
                self.data.resize(len, 0);
            }
        } else {
            self.data.clear();
            self.data.resize(len, 0);
        }
        let cap = self.data.capacity();
        if cap > len.saturating_mul(2) && cap > Self::MAX_RETAINED_BYTES {
            self.data.shrink_to(len);
        }
        self.bump_generation();
    }
    /// Releases the pixel buffer back to `0×0` with zero heap capacity (e.g. when a GPU editor
    /// recovers cleanly from CPU fallback).
    pub fn release(&mut self) {
        if self.width == 0 && self.height == 0 && self.data.capacity() == 0 {
            return;
        }
        self.width = 0;
        self.height = 0;
        self.data = Vec::new();
        self.bump_generation();
    }
    /// Heap capacity currently allocated for pixel storage in bytes.
    #[inline]
    #[must_use]
    pub fn capacity_bytes(&self) -> usize {
        self.data.capacity()
    }
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }
    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }
    /// Monotonic write generation bumped on renderer writes and mutable pixel access.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }
    #[inline]
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data
    }
    #[inline]
    pub fn data_mut(&mut self) -> &mut [u8] {
        self.bump_generation();
        &mut self.data
    }
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }
}

#[derive(Debug)]
struct ShapedEntry {
    face: u64,
    text: Box<str>,
    size: u32,
    axes: Box<[([u8; 4], u32)]>,
    features: Box<[([u8; 4], bool)]>,
    tick: u64,
    glyphs: Arc<[(usize, morf_font::ShapedGlyph)]>,
}

#[derive(Debug, Default)]
struct ShapedCache {
    buckets: HashMap<u64, Vec<ShapedEntry>>,
    len: usize,
    tick: u64,
}

#[derive(Debug)]
pub struct SoftwareRenderer {
    fb: LinearFramebuffer,
    clear_color: [f32; 4],
    scale: f32,
    glyph_cache: RasterGlyphCache,
    raster_scratch: morf_font::RasterScratch,
    shaped_cache: ShapedCache,
    tile_grid: TileGrid,
    static_fb: Option<LinearFramebuffer>,
    static_prefix_len: usize,
    static_prefix_hash: u64,
    diff: DiffScratch,
    last_damage_rects: Vec<Rect>,
    last_scale: f32,
    last_clear_color: [f32; 4],
    last_scene_hash: Option<(u64, u32, u32)>,
    /// Last rendered destination `(pixmap_id, write_generation)` so switching targets or
    /// intervening writes by another renderer / `data_mut()` never skip flushing.
    last_target: Option<(u64, u64)>,
    /// Reusable clip and layer stacks for `replay_commands` (zero per-call heap allocs).
    replay_clips: Vec<(morf_geometry::Rect, bool)>,
    replay_layers: Vec<(Vec<morf_gpu::EffectOp>, Option<morf_geometry::Rect>)>,
    /// [`Self::prepare_scaled`] advanced the diff baseline without drawing, so the next render must be full.
    pixels_stale: bool,
    /// Debug hot-reload CPU overrides keyed by the base `ShaderDesc::id`. Empty in release builds.
    shader_overrides: Vec<(u64, crate::ShaderCpuOverride)>,
    /// Optional HDR present + Dual-Kawase bloom config matching GPU `PresentConfig` / `post.frag`.
    hdr_present: Option<morf_gpu::HdrPresentConfig>,
    /// Number of inner commands skipped via whole-`GroupSpan` culling during the last CPU partial render.
    last_skipped_group_cmds: usize,
}

impl SoftwareRenderer {
    pub fn new(w: u32, h: u32) -> Self {
        let cc = [0.02, 0.022, 0.028, 1.0];
        Self {
            fb: LinearFramebuffer::new(0, 0),
            clear_color: cc,
            scale: 1.0,
            glyph_cache: RasterGlyphCache::default(),
            raster_scratch: morf_font::RasterScratch::new(),
            shaped_cache: ShapedCache::default(),
            tile_grid: TileGrid::new(w, h),
            static_fb: None,
            static_prefix_len: 0,
            static_prefix_hash: 0,
            diff: DiffScratch::default(),
            last_damage_rects: Vec::new(),
            last_scale: 1.0,
            last_clear_color: cc,
            last_scene_hash: None,
            last_target: None,
            replay_clips: Vec::new(),
            replay_layers: Vec::new(),
            pixels_stale: false,
            shader_overrides: Vec::new(),
            hdr_present: None,
            last_skipped_group_cmds: 0,
        }
    }
    /// Configures HDR present (exposure, C1 soft roll-off above 0.95, and 3-level Dual-Kawase bloom)
    /// to match the GPU `post.frag` present chain on CPU fallback renders.
    pub fn set_hdr_present(&mut self, cfg: Option<morf_gpu::HdrPresentConfig>) {
        if self.hdr_present != cfg {
            self.hdr_present = cfg;
            self.invalidate_cache(true);
        }
    }
    /// Replaces the CPU evaluator for `base_id` (used by debug shader hot reload) and invalidates cached damage.
    pub fn set_shader_override(&mut self, base_id: u64, cpu: crate::ShaderCpuOverride) {
        if let Some(slot) = self
            .shader_overrides
            .iter_mut()
            .find(|(id, _)| *id == base_id)
        {
            slot.1 = cpu;
        } else {
            self.shader_overrides.push((base_id, cpu));
        }
        self.invalidate_cache(true);
    }
    fn invalidate_cache(&mut self, stale: bool) {
        self.last_scene_hash = None;
        self.last_target = None;
        self.diff.forget();
        self.last_damage_rects.clear();
        self.static_prefix_len = 0;
        self.static_prefix_hash = 0;
        if stale {
            self.pixels_stale = true;
        }
    }
    #[inline]
    pub fn set_clear_color(&mut self, color: Color) {
        self.clear_color = color.to_linear_rgba().to_array();
        self.invalidate_cache(false);
    }
    #[inline]
    #[must_use]
    pub const fn clear_color(&self) -> [f32; 4] {
        self.clear_color
    }
    #[inline]
    pub fn set_scale(&mut self, scale: f32) {
        if scale.is_finite() && scale > 0.0 {
            self.scale = scale;
        }
    }
    #[inline]
    pub fn scale(&self) -> f32 {
        self.scale
    }
    #[inline]
    pub fn glyph_cache(&self) -> &RasterGlyphCache {
        &self.glyph_cache
    }
    #[inline]
    pub fn last_scene_hash(&self) -> Option<u64> {
        self.last_scene_hash.map(|(h, _, _)| h)
    }
    #[inline]
    pub fn last_damage_rects(&self) -> &[Rect] {
        &self.last_damage_rects
    }
    /// The last frame's damage as whole device px `[x, y, w, h]`, covering every touched px, clipped to `w` x `h`.
    pub fn damage_px(&self, w: u32, h: u32) -> impl Iterator<Item = [u32; 4]> + '_ {
        self.last_damage_rects.iter().filter_map(move |&r| {
            let px = to_px_rect(r, w, h);
            (px[2] > 0 && px[3] > 0).then_some(px)
        })
    }
    #[inline]
    #[must_use]
    pub fn static_prefix_len(&self) -> usize {
        self.static_prefix_len
    }
    /// How many of the last diffed scene's command records were reused from a cached keyed drawing rather than
    /// hashed afresh ([`ResolvedScene::keyed`]).
    #[inline]
    #[must_use]
    pub const fn copied_records(&self) -> usize {
        self.diff.copied
    }
    /// How many [`GroupSpan`] subtrees matched verbatim in `DiffScratch::record` on the last frame.
    #[inline]
    #[must_use]
    pub const fn skipped_group_spans(&self) -> usize {
        self.diff.skipped_group_spans
    }
    /// How many inner commands were skipped via whole-[`GroupSpan`] culling during the last CPU partial render.
    #[inline]
    #[must_use]
    pub const fn skipped_group_cmds(&self) -> usize {
        self.last_skipped_group_cmds
    }
    /// The linear framebuffer is allocated by the first CPU render at a size, so GPU-presented editors never hold it.
    /// Invalidates cached CPU pixels for a `w` x `h` frame while retaining backing `LinearFramebuffer`
    /// capacity for in-place reuse across live resizes. The diff baseline stays, so [`Self::prepare_scaled`]
    /// damages only what changed plus the newly exposed edge; [`Self::render_scene_scaled`] repaints in full.
    pub fn resize(&mut self, w: u32, h: u32) {
        self.tile_grid.resize(w, h);
        self.static_prefix_len = 0;
        self.static_prefix_hash = 0;
        self.last_target = None;
        self.last_damage_rects.clear();
        self.pixels_stale = true;
    }
    /// Releases CPU linear framebuffers (`fb` and `static_fb`) while preserving the diff baseline
    /// so GPU-presented editors do not retain stranded CPU raster memory after fallback recovery.
    pub fn release_cpu_buffers(&mut self) {
        self.fb.release();
        self.static_fb = None;
        self.static_prefix_len = 0;
        self.static_prefix_hash = 0;
        self.last_target = None;
        self.pixels_stale = true;
    }
    /// Total heap capacity currently held by CPU linear framebuffers (`fb` + `static_fb`) in bytes.
    #[inline]
    #[must_use]
    pub fn cpu_buffer_capacity_bytes(&self) -> usize {
        self.fb.capacity_bytes()
            + self
                .static_fb
                .as_ref()
                .map_or(0, LinearFramebuffer::capacity_bytes)
    }
    pub fn render_scene(&mut self, scene: &ResolvedScene, pixmap: &mut Pixmap) {
        self.render_scene_scaled(scene, self.scale, pixmap);
    }

    /// Damage-only pass for frames another backend draws: updates [`Self::last_damage_rects`] and the diff
    /// baseline with no pixel work. The next [`Self::render_scene_scaled`] then repaints in full.
    pub fn prepare_scaled(&mut self, scene: &ResolvedScene, scale: f32, w: u32, h: u32) {
        let s = norm_scale(scale);
        let scene_hash = self.diff.record(scene, s, w, h, self.clear_color);
        if self.last_scene_hash == Some((scene_hash, w, h)) {
            self.last_damage_rects.clear();
            return;
        }
        let last = self.last_scene_hash.map(|(_, lw, lh)| (lw, lh));
        if self.tile_grid.dimensions() != (w, h) {
            self.tile_grid.resize(w, h);
        }
        let same = last.is_some()
            && self.last_scale.to_bits() == s.to_bits()
            && self.last_clear_color == self.clear_color;
        if same && self.diff.tile_damage(&mut self.tile_grid, w, h).is_some() {
            let (lw, lh) = last.unwrap_or((w, h));
            for px in [
                [lw, 0, w.saturating_sub(lw), h],
                [0, lh, w, h.saturating_sub(lh)],
            ] {
                if px[2] > 0 && px[3] > 0 {
                    self.tile_grid.mark_rect(px);
                }
            }
            if !self.damage_spans(w, h) {
                self.last_damage_rects.clear();
                self.last_damage_rects.push(px_to_rect([0, 0, w, h]));
            }
        } else {
            self.last_damage_rects.clear();
            self.last_damage_rects.push(px_to_rect([0, 0, w, h]));
        }
        self.diff.commit();
        (
            self.last_scale,
            self.last_clear_color,
            self.last_scene_hash,
            self.pixels_stale,
        ) = (s, self.clear_color, Some((scene_hash, w, h)), true);
    }

    /// Extracts at most 16 pairwise-disjoint tight pixel damage rects into `diff.spans` and
    /// [`Self::last_damage_rects`] directly from `TileGrid`, returning `false` when dirty area exceeds
    /// the partial-repaint threshold (75% for direct `<= 16` spans, 55% when coalescing `> 16` spans).
    /// Also ensures no active `BackdropBlur`/`BackdropEffect` sampling window is split across multiple
    /// disjoint spans (which would cause partial-window blur/ghosting artifacts).
    fn damage_spans(&mut self, w: u32, h: u32) -> bool {
        const MAX_DAMAGE_RECTS: usize = 16;
        const DIRECT_AREA_LIMIT: f32 = 0.75;
        const COALESCE_AREA_LIMIT: f32 = 0.55;
        self.last_damage_rects.clear();
        if !self.tile_grid.extract_damage_rects_tiered(
            MAX_DAMAGE_RECTS,
            DIRECT_AREA_LIMIT,
            COALESCE_AREA_LIMIT,
            &mut self.diff.spans,
        ) {
            return false;
        }
        if !self.diff.spans.is_empty() && w > 0 && h > 0 {
            let mut changed = true;
            while changed {
                changed = false;
                for c in &self.diff.curr {
                    let RecKind::Blur(reach) = c.kind else {
                        continue;
                    };
                    if reach == u32::MAX {
                        self.diff.spans.clear();
                        return false;
                    }
                    let Some(b) = c.bounds else {
                        self.diff.spans.clear();
                        return false;
                    };
                    let bpx = to_px_rect(b, w, h);
                    if bpx[2] == 0 || bpx[3] == 0 {
                        continue;
                    }
                    let bx1 = bpx[0].saturating_add(bpx[2]);
                    let by1 = bpx[1].saturating_add(bpx[3]);
                    // Blur sampling reads `window = inflate(bpx, reach + 1)`; every dirty span
                    // intersecting `window` must be painted in the same replay pass as `bpx`.
                    let win = TileGrid::inflate_rect(bpx, reach.saturating_add(1), w, h);
                    let (wx0, wy0, wx1, wy1) = (
                        win[0],
                        win[1],
                        win[0].saturating_add(win[2]),
                        win[1].saturating_add(win[3]),
                    );
                    let mut hit_count = 0usize;
                    let mut single_contains_blur = false;
                    for &sp in &self.diff.spans {
                        let sx1 = sp[0].saturating_add(sp[2]);
                        let sy1 = sp[1].saturating_add(sp[3]);
                        if sp[0] < wx1 && wx0 < sx1 && sp[1] < wy1 && wy0 < sy1 {
                            hit_count += 1;
                            if sp[0] <= bpx[0] && sp[1] <= bpx[1] && sx1 >= bx1 && sy1 >= by1 {
                                single_contains_blur = true;
                            }
                        }
                    }
                    if hit_count > 0 && !(hit_count == 1 && single_contains_blur) {
                        // First union `bpx` with every span intersecting the sampling halo `win`.
                        let mut merged = [bpx[0], bpx[1], bx1, by1];
                        let mut i = 0usize;
                        while i < self.diff.spans.len() {
                            let sp = self.diff.spans[i];
                            let sx1 = sp[0].saturating_add(sp[2]);
                            let sy1 = sp[1].saturating_add(sp[3]);
                            if sp[0] < wx1 && wx0 < sx1 && sp[1] < wy1 && wy0 < sy1 {
                                merged = [
                                    merged[0].min(sp[0]),
                                    merged[1].min(sp[1]),
                                    merged[2].max(sx1),
                                    merged[3].max(sy1),
                                ];
                                self.diff.spans.swap_remove(i);
                            } else {
                                i += 1;
                            }
                        }
                        // Then absorb any remaining span overlapping `merged` so spans stay pairwise disjoint.
                        let mut absorbed = true;
                        while absorbed {
                            absorbed = false;
                            let mut j = 0usize;
                            while j < self.diff.spans.len() {
                                let sp = self.diff.spans[j];
                                let sx1 = sp[0].saturating_add(sp[2]);
                                let sy1 = sp[1].saturating_add(sp[3]);
                                if sp[0] < merged[2]
                                    && merged[0] < sx1
                                    && sp[1] < merged[3]
                                    && merged[1] < sy1
                                {
                                    merged = [
                                        merged[0].min(sp[0]),
                                        merged[1].min(sp[1]),
                                        merged[2].max(sx1),
                                        merged[3].max(sy1),
                                    ];
                                    self.diff.spans.swap_remove(j);
                                    absorbed = true;
                                } else {
                                    j += 1;
                                }
                            }
                        }
                        self.diff.spans.push([
                            merged[0],
                            merged[1],
                            merged[2] - merged[0],
                            merged[3] - merged[1],
                        ]);
                        changed = true;
                    }
                }
            }
            let total_area: u64 = self
                .diff
                .spans
                .iter()
                .map(|r| u64::from(r[2]) * u64::from(r[3]))
                .sum();
            let vp_area = u64::from(w) * u64::from(h);
            if self.diff.spans.len() > MAX_DAMAGE_RECTS
                || (total_area as f64) > (vp_area as f64) * f64::from(DIRECT_AREA_LIMIT)
            {
                self.diff.spans.clear();
                return false;
            }
        }
        self.last_damage_rects
            .extend(self.diff.spans.iter().copied().map(px_to_rect));
        true
    }

    fn replay_cleared(&mut self, cmds: &[PaintCmd], s: f32, vp: Rect, clear_lin: LinearRgba) {
        let (start, fill) = find_opaque_cover(cmds, s, vp).unwrap_or((0, clear_lin));
        self.fb.clear_parallel(fill);
        self.replay_commands(&cmds[start..], &[], start, s, None);
    }

    pub fn render_scene_scaled(&mut self, scene: &ResolvedScene, scale: f32, out: &mut Pixmap) {
        let s = norm_scale(scale);
        if std::mem::take(&mut self.pixels_stale) {
            self.last_scene_hash = None;
            self.last_target = None;
            self.diff.forget();
        }
        let scene_hash = self
            .diff
            .record(scene, s, out.width, out.height, self.clear_color);
        let expected_len = (out.width as usize)
            .saturating_mul(out.height as usize)
            .saturating_mul(4);
        let target_matches = self.last_target == Some((out.id, out.generation));
        if out.data.len() == expected_len
            && self.last_scene_hash == Some((scene_hash, out.width, out.height))
        {
            if target_matches {
                self.last_damage_rects.clear();
                return;
            }
            if self.fb.width == out.width && self.fb.height == out.height {
                match self.hdr_present {
                    Some(cfg) => self.fb.write_hdr_srgb_rgba8(cfg, &mut out.data),
                    None => self.fb.write_srgb_rgba8(true, &mut out.data),
                }
                out.bump_generation();
                self.last_damage_rects.clear();
                self.last_damage_rects
                    .push(px_to_rect([0, 0, out.width, out.height]));
                self.last_target = Some((out.id, out.generation));
                return;
            }
        }
        if self.fb.width != out.width || self.fb.height != out.height {
            self.fb.resize(out.width, out.height);
            let needed_fb_bytes = (out.width as usize)
                .saturating_mul(out.height as usize)
                .saturating_mul(std::mem::size_of::<[f32; 4]>());
            if let Some(sfb) = self.static_fb.as_mut() {
                let sfb_cap = sfb.capacity_bytes();
                if sfb_cap > needed_fb_bytes.saturating_mul(2)
                    && sfb_cap > LinearFramebuffer::MAX_RETAINED_BYTES
                {
                    self.static_fb = None;
                }
            }
            self.tile_grid.resize(out.width, out.height);
            self.static_prefix_len = 0;
            self.static_prefix_hash = 0;
            self.last_target = None;
            self.last_damage_rects.clear();
            self.diff.forget();
        }
        let [cr, cg, cb, ca] = self.clear_color;
        let (clear_lin, vp) = (
            LinearRgba::new(cr, cg, cb, ca),
            px_to_rect([0, 0, out.width, out.height]),
        );
        let tile_dmg = if out.data.len() == expected_len
            && self.last_scale.to_bits() == s.to_bits()
            && self.last_clear_color == self.clear_color
        {
            self.diff
                .tile_damage(&mut self.tile_grid, out.width, out.height)
        } else {
            None
        };
        self.last_skipped_group_cmds = 0;
        if let Some(prefix_len) = tile_dmg
            && self.damage_spans(out.width, out.height)
        {
            let spans = std::mem::take(&mut self.diff.spans);
            if prefix_len > 0 && !spans.is_empty() {
                let ph = hash_records(
                    &self.diff.curr[..prefix_len],
                    s,
                    out.width,
                    out.height,
                    self.clear_color,
                );
                if self.static_prefix_len != prefix_len
                    || self.static_prefix_hash != ph
                    || !self
                        .static_fb
                        .as_ref()
                        .is_some_and(|b| b.width == out.width && b.height == out.height)
                {
                    let mut sfb = self
                        .static_fb
                        .take()
                        .unwrap_or_else(|| LinearFramebuffer::new(0, 0));
                    if sfb.width != out.width || sfb.height != out.height {
                        sfb.resize(out.width, out.height);
                    }
                    std::mem::swap(&mut self.fb, &mut sfb);
                    self.replay_cleared(&scene.commands[..prefix_len], s, vp, clear_lin);
                    std::mem::swap(&mut self.fb, &mut sfb);
                    (
                        self.static_fb,
                        self.static_prefix_len,
                        self.static_prefix_hash,
                    ) = (Some(sfb), prefix_len, ph);
                }
            }
            let partial_out = target_matches && self.hdr_present.is_none();
            for &px_rect in &spans {
                let dmg_r = px_to_rect(px_rect);
                let dmg_clip = to_geo(dmg_r);
                if prefix_len > 0
                    && let Some(sfb) = self.static_fb.as_ref()
                {
                    self.fb.blit_rect_from(sfb, px_rect);
                    self.replay_commands(
                        &scene.commands[prefix_len..],
                        &scene.groups,
                        prefix_len,
                        s,
                        Some(dmg_clip),
                    );
                } else {
                    let (start, fill) =
                        find_opaque_cover(&scene.commands, s, dmg_r).unwrap_or((0, clear_lin));
                    self.fb.clear_rect_parallel(px_rect, fill);
                    self.replay_commands(
                        &scene.commands[start..],
                        &scene.groups,
                        start,
                        s,
                        Some(dmg_clip),
                    );
                }
                if partial_out {
                    self.fb.write_srgb_rgba8_rect(px_rect, true, &mut out.data);
                }
            }
            if !partial_out {
                match self.hdr_present {
                    Some(cfg) => self.fb.write_hdr_srgb_rgba8(cfg, &mut out.data),
                    None => self.fb.write_srgb_rgba8(true, &mut out.data),
                }
            }
            if !partial_out || !spans.is_empty() {
                out.bump_generation();
            }
            self.diff.spans = spans;
        } else {
            self.last_damage_rects.clear();
            self.last_damage_rects.push(vp);
            (self.static_prefix_len, self.static_prefix_hash) = (0, 0);
            self.replay_cleared(&scene.commands, s, vp, clear_lin);
            match self.hdr_present {
                Some(cfg) => self.fb.write_hdr_srgb_rgba8(cfg, &mut out.data),
                None => self.fb.write_srgb_rgba8(true, &mut out.data),
            }
            out.bump_generation();
        }
        self.diff.commit();
        (
            self.last_scale,
            self.last_clear_color,
            self.last_scene_hash,
            self.last_target,
        ) = (
            s,
            self.clear_color,
            Some((scene_hash, out.width, out.height)),
            Some((out.id, out.generation)),
        );
    }

    fn replay_commands(
        &mut self,
        commands: &[PaintCmd],
        groups: &[GroupSpan],
        cmd_offset: usize,
        s: f32,
        base_clip: Option<morf_geometry::Rect>,
    ) {
        self.fb.set_clip_rect(base_clip);
        self.fb.set_blend_mode(morf_gpu::BlendMode::SrcOver);
        self.fb.clear_clip_masks();
        let mut clip_stack = std::mem::take(&mut self.replay_clips);
        let mut layer_ops = std::mem::take(&mut self.replay_layers);
        clip_stack.clear();
        layer_ops.clear();
        let scaled_s = (s - 1.0).abs() > 1e-6;
        let push_clip = |fb: &mut LinearFramebuffer,
                         cs: &mut Vec<(morf_geometry::Rect, bool)>,
                         clip: Option<morf_geometry::Rect>,
                         sr: morf_geometry::Rect,
                         mask: Option<morf_gpu::ClipMask>| {
            let next = clip.map_or(sr, |cur| intersect_rect(cur, sr));
            cs.push((next, mask.is_some()));
            fb.set_clip_rect(Some(next));
            if let Some(m) = mask {
                fb.push_clip_mask(m);
            }
        };
        let mut idx = 0usize;
        let mut gi = groups.partition_point(|g| g.start < cmd_offset);
        while idx < commands.len() {
            let abs_idx = cmd_offset + idx;
            if let Some(dmg) = base_clip
                && layer_ops.is_empty()
            {
                while gi < groups.len() && (groups[gi].len == 0 || groups[gi].start < abs_idx) {
                    gi += 1;
                }
                let mut skipped_len = 0usize;
                while gi < groups.len() && groups[gi].start == abs_idx {
                    let g = groups[gi];
                    if g.len > 0 && idx + g.len <= commands.len() {
                        let gb = Rect {
                            x: g.bounds.x * s - 2.0,
                            y: g.bounds.y * s - 2.0,
                            w: g.bounds.w * s + 4.0,
                            h: g.bounds.h * s + 4.0,
                        };
                        if !rects_overlap(gb, to_core(dmg)) {
                            skipped_len = g.len;
                            break;
                        }
                    }
                    gi += 1;
                }
                if skipped_len > 0 {
                    idx += skipped_len;
                    self.last_skipped_group_cmds += skipped_len;
                    continue;
                }
            }
            let cmd = &commands[idx];
            idx += 1;
            let eff_base = layer_ops.last().and_then(|(_, lr)| *lr).or(base_clip);
            let clip = clip_stack.last().map(|c| c.0).or(eff_base);
            if let Some(dmg) = base_clip
                && layer_ops.is_empty()
                && !matches!(
                    cmd,
                    PaintCmd::PushClip(_)
                        | PaintCmd::PushRoundedClip { .. }
                        | PaintCmd::PushPathClip { .. }
                        | PaintCmd::PopClip
                        | PaintCmd::SetBlend(_)
                        | PaintCmd::PushLayer { .. }
                        | PaintCmd::PopLayer
                )
                && let Some(b) = cmd_bounds(cmd, s)
                && !rects_overlap(b, to_core(dmg))
            {
                continue;
            }
            match cmd {
                PaintCmd::SetBlend(m) => self.fb.set_blend_mode(*m),
                PaintCmd::PushClip(r) => push_clip(
                    &mut self.fb,
                    &mut clip_stack,
                    clip,
                    morf_geometry::Rect {
                        x: r.x * s,
                        y: r.y * s,
                        w: r.w * s,
                        h: r.h * s,
                    },
                    None,
                ),
                PaintCmd::PushRoundedClip {
                    rect: r,
                    radius,
                    squircle_n,
                } => {
                    let raw = scale_arr(*r, s);
                    push_clip(
                        &mut self.fb,
                        &mut clip_stack,
                        clip,
                        morf_gpu::mask_clip_rect(raw),
                        Some(morf_gpu::ClipMask::rounded(
                            raw,
                            radius.map(|v| v * s),
                            *squircle_n,
                        )),
                    );
                }
                PaintCmd::PushPathClip { path, rule } => {
                    let edges = morf_gpu::fill::path_edges(&path.transform(s, s, 0.0, 0.0));
                    let sr = morf_gpu::fill::edges_bounds(&edges).map_or(
                        morf_geometry::Rect {
                            x: 0.0,
                            y: 0.0,
                            w: 0.0,
                            h: 0.0,
                        },
                        morf_gpu::mask_clip_rect,
                    );
                    let mask = ClipMask::path(
                        &edges,
                        *rule,
                        [self.fb.width, self.fb.height],
                        Some(clip.map_or(sr, |cur| intersect_rect(cur, sr))),
                    );
                    push_clip(&mut self.fb, &mut clip_stack, clip, sr, Some(mask));
                }
                PaintCmd::PopClip => {
                    if let Some((_, had_mask)) = clip_stack.pop()
                        && had_mask
                    {
                        self.fb.pop_clip_mask();
                    }
                    self.fb
                        .set_clip_rect(clip_stack.last().map(|c| c.0).or(eff_base));
                }
                PaintCmd::PushLayer {
                    bounds,
                    opacity,
                    blend,
                    mask,
                    effects,
                } => {
                    let (reach, sb) = (effects.reach_px(s), scale_arr(*bounds, s));
                    let lr = to_px_rect(
                        Rect {
                            x: sb[0] - reach,
                            y: sb[1] - reach,
                            w: sb[2] + 2.0 * reach,
                            h: sb[3] + 2.0 * reach,
                        },
                        self.fb.width,
                        self.fb.height,
                    );
                    let smask = mask.as_ref().map(|m| {
                        if scaled_s {
                            m.transform(s, s, 0.0, 0.0)
                        } else {
                            m.clone()
                        }
                    });
                    self.fb.push_layer(lr, sb, *opacity, *blend, smask);
                    layer_ops.push((effects.to_ops(s), Some(to_geo(px_to_rect(lr)))));
                }
                PaintCmd::PopLayer => {
                    if let Some((ops, _)) = layer_ops.pop() {
                        self.fb.pop_layer(&ops);
                    }
                }
                PaintCmd::BackdropBlur {
                    rect,
                    radius,
                    blur_px,
                    tint,
                } => self.fb.composite_backdrop_blur(
                    scale_arr(*rect, s),
                    radius.map(|v| v * s),
                    *blur_px * s,
                    tint.to_linear_rgba(),
                ),
                PaintCmd::BackdropEffect {
                    rect,
                    radius,
                    effects,
                    tint,
                } => {
                    let ops = effects.to_ops(s);
                    self.fb.composite_backdrop_effect(
                        scale_arr(*rect, s),
                        radius.map(|v| v * s),
                        &ops,
                        effects.reach_px(s),
                        tint.to_linear_rgba(),
                    );
                }
                PaintCmd::TopSpecular {
                    rect,
                    radius,
                    color,
                } => self.fb.composite_top_specular(
                    scale_arr(*rect, s),
                    radius.map(|v| v * s),
                    color.to_linear_rgba(),
                ),
                PaintCmd::Shadow {
                    rect,
                    radius,
                    offset,
                    blur,
                    spread,
                    color,
                    inset,
                } => self.fb.composite_shadow(
                    scale_arr(*rect, s),
                    radius.map(|v| v * s),
                    [offset[0] * s, offset[1] * s],
                    *blur * s,
                    *spread * s,
                    color.to_linear_rgba(),
                    *inset,
                ),
                PaintCmd::Weld {
                    plates,
                    k,
                    fill,
                    stroke,
                } => {
                    let scaled: Vec<([f32; 4], f32)> = plates
                        .iter()
                        .map(|(r, rad)| (scale_arr(*r, s), *rad * s))
                        .collect();
                    let sborder = stroke.as_ref().map(|b| {
                        if scaled_s {
                            std::borrow::Cow::Owned(b.transform(s, s, 0.0, 0.0))
                        } else {
                            std::borrow::Cow::Borrowed(b)
                        }
                    });
                    self.fb.composite_weld_plates(
                        &scaled,
                        *k * s,
                        fill.to_linear_rgba(),
                        sborder.as_deref(),
                    );
                }
                PaintCmd::Quad {
                    rect,
                    radius,
                    squircle_n,
                    fill,
                    stroke,
                } => {
                    if rect.w <= 0.0 || rect.h <= 0.0 {
                        continue;
                    }
                    let sborder = stroke.as_ref().filter(|b| b.width > 0.0).map(|b| {
                        if scaled_s {
                            std::borrow::Cow::Owned(b.transform(s, s, 0.0, 0.0))
                        } else {
                            std::borrow::Cow::Borrowed(b)
                        }
                    });
                    if fill.is_none() && sborder.is_none() {
                        continue;
                    }
                    let spaint = match fill {
                        None => std::borrow::Cow::Owned(Paint::Solid([0.0; 4])),
                        Some(p) if scaled_s => std::borrow::Cow::Owned(p.transform(s, s, 0.0, 0.0)),
                        Some(p) => std::borrow::Cow::Borrowed(p),
                    };
                    self.fb.composite_sdf_quad_paint(
                        scale_arr(*rect, s),
                        radius.map(|v| v * s),
                        *squircle_n,
                        spaint.as_ref(),
                        sborder.as_deref(),
                    );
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
                    let (sr, srads, ptr, hov) = (
                        scale_arr(*rect, s),
                        radii.map(|v| v * s),
                        [pointer[0] * s, pointer[1] * s],
                        f32::from(u8::from(*hovered)),
                    );
                    let (d_slice, d_sz) = data
                        .as_ref()
                        .map_or((&[][..], [0, 0]), |d| (d.values(), d.size()));
                    let img_guard = image.as_ref().map(|im| im.texels());
                    let (im_slice, im_sz) = img_guard
                        .as_ref()
                        .filter(|t| t.format() == crate::image::ImageFormat::Rgba8)
                        .map_or((&[][..], [0, 0]), |t| (t.data(), t.size()));
                    let baked_ramp = ramp.as_ref().filter(|st| !st.is_empty()).map(|st| {
                        core::array::from_fn::<[f32; 4], 256, _>(|i| {
                            Gradient::sample_stops(st, i as f32 / 255.0)
                        })
                    });
                    let res = crate::ShaderResources {
                        data: d_slice,
                        data_size: d_sz,
                        image: im_slice,
                        image_size: im_sz,
                        ramp: baked_ramp.as_ref().map_or(&[][..], |r| &r[..]),
                    };
                    if let Some((_, over)) = self
                        .shader_overrides
                        .iter()
                        .find(|(id, _)| *id == shader.id)
                    {
                        let _lock = HOT_SHADER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                        let _guard = HotShaderGuard::install(over.clone());
                        self.fb.composite_shader(
                            sr,
                            srads,
                            shader.extended,
                            invoke_hot_shader,
                            params,
                            *time,
                            s,
                            ptr,
                            hov,
                            res,
                        );
                    } else {
                        self.fb.composite_shader(
                            sr,
                            srads,
                            shader.extended,
                            shader.cpu,
                            params,
                            *time,
                            s,
                            ptr,
                            hov,
                            res,
                        );
                    }
                }
                PaintCmd::Image { rect, image, style } => {
                    let (t, ramp) = (image.texels(), image.ramp());
                    let ([w, h], [ox, oy]) = (t.size(), t.origin());
                    let tm = style.tone_map;
                    self.fb.composite_image_ex(
                        scale_arr(*rect, s),
                        [w, h],
                        &style.scaled(s),
                        |i, j| t.linear_mapped((i + ox) % w, (j + oy) % h, ramp, tm),
                    );
                }
                PaintCmd::Draw(draw) => {
                    if scaled_s {
                        let d = draw.transform(s, s, 0.0, 0.0);
                        self.render_draw(&d, clip);
                    } else {
                        self.render_draw(draw, clip);
                    }
                }
                PaintCmd::Draws { draws, offset } => {
                    let (tx, ty) = (offset[0] * s, offset[1] * s);
                    let xform = scaled_s || tx != 0.0 || ty != 0.0;
                    for draw in draws.iter() {
                        if xform {
                            let d = draw.transform(s, s, tx, ty);
                            self.render_draw(&d, clip);
                        } else {
                            self.render_draw(draw, clip);
                        }
                    }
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
                    let srect = [rect.x * s, rect.y * s, rect.w * s, rect.h * s];
                    let ssz = (*size_px * s).max(1.0);
                    let color_linear = color.to_linear_rgba().to_array();
                    self.render_text_run(
                        srect,
                        text.as_str(),
                        ssz,
                        color_linear,
                        font.as_deref(),
                        *weight,
                        axes,
                        features,
                        (*align).into(),
                        false,
                        *max_lines,
                        *wrap,
                        clip,
                    );
                }
            }
        }
        self.fb.set_clip_rect(None);
        self.fb.set_blend_mode(morf_gpu::BlendMode::SrcOver);
        self.fb.clear_clip_masks();
        clip_stack.clear();
        layer_ops.clear();
        self.replay_clips = clip_stack;
        self.replay_layers = layer_ops;
    }

    fn render_draw(&mut self, draw: &Draw, clip: Option<morf_geometry::Rect>) {
        let sub_clip = |r: morf_geometry::Rect| {
            clip.map_or_else(
                || (r.w > 0.0 && r.h > 0.0).then_some(r),
                |cur| intersect_geo_rects(cur, r),
            )
        };
        match draw {
            Draw::Text(t) => {
                if t.text.is_empty() || !t.size_px.is_finite() || t.size_px <= 0.0 {
                    return;
                }
                let eff_clip = match (clip, t.clip) {
                    (Some(a), Some(b)) => {
                        let Some(c) = intersect_geo_rects(a, b) else {
                            return;
                        };
                        Some(c)
                    }
                    (a, b) => a.or(b),
                };
                let face = t
                    .font
                    .as_ref()
                    .and_then(|f| f.downcast_ref::<morf_font::FontFace>());
                let align = match t.align {
                    morf_geometry::DrawTextAlign::Start => TextAlignMode::Start,
                    morf_geometry::DrawTextAlign::Center => TextAlignMode::Center,
                    morf_geometry::DrawTextAlign::End => TextAlignMode::End,
                };
                self.render_text_run(
                    [t.rect.x, t.rect.y, t.rect.w, t.rect.h],
                    t.text.as_str(),
                    t.size_px.max(1.0),
                    t.color,
                    face,
                    t.weight,
                    &t.axes,
                    &t.features,
                    align,
                    true,
                    None,
                    false,
                    eff_clip,
                );
            }
            Draw::Clip { rect, ops } if draws_contain_text(ops) => {
                if let Some(c) = sub_clip(*rect) {
                    for op in ops {
                        self.render_draw(op, Some(c));
                    }
                }
            }
            Draw::ClipRounded {
                rect,
                radii,
                squircle_n,
                ops,
            } if draws_contain_text(ops) => {
                if let Some(c) =
                    sub_clip(morf_gpu::mask_clip_rect([rect.x, rect.y, rect.w, rect.h]))
                {
                    self.fb.push_clip_mask(ClipMask::rounded(
                        [rect.x, rect.y, rect.w, rect.h],
                        *radii,
                        *squircle_n,
                    ));
                    for op in ops {
                        self.render_draw(op, Some(c));
                    }
                    self.fb.pop_clip_mask();
                }
            }
            Draw::ClipPath { path, rule, ops } if draws_contain_text(ops) => {
                let edges = morf_gpu::fill::path_edges(path);
                if let Some(eb) = morf_gpu::fill::edges_bounds(&edges)
                    && let Some(c) = sub_clip(morf_gpu::mask_clip_rect(eb))
                {
                    let size = [self.fb.width, self.fb.height];
                    self.fb
                        .push_clip_mask(ClipMask::path(&edges, *rule, size, Some(c)));
                    for op in ops {
                        self.render_draw(op, Some(c));
                    }
                    self.fb.pop_clip_mask();
                }
            }
            other => {
                self.fb
                    .composite_draw_list(std::slice::from_ref(other), clip);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_text_run(
        &mut self,
        srect: [f32; 4],
        text: &str,
        ssz: f32,
        color_linear: [f32; 4],
        font: Option<&morf_font::FontFace>,
        weight: u16,
        axes: &[([u8; 4], f32)],
        features: &[([u8; 4], bool)],
        align: TextAlignMode,
        point_anchor: bool,
        max_lines: Option<usize>,
        wrap: bool,
        clip: Option<morf_geometry::Rect>,
    ) {
        let packed = PackedAxes::pack(axes, weight);
        let axis_pairs = packed.as_slice();
        let axes_hash = packed.hash();
        let face_hash = font.map_or(0, morf_font::FontFace::content_hash);
        let metrics = LineMetrics::for_face(font, ssz);
        let clip_arr = clip.map(|c| [c.x, c.y, c.w, c.h]);
        for_each_text_line(
            text,
            srect,
            wrap,
            max_lines,
            &metrics,
            clip_arr,
            |line| {
                font.map_or_else(
                    || FallbackLineMetrics::measure_width(line, ssz),
                    |face| face.measure_text_width_with_features(line, ssz, axis_pairs, features),
                )
            },
            |_li, _n_lines, line, line_y, by| {
                let Some(face) = font else {
                    let lx = align_line_x(
                        srect[0],
                        srect[2],
                        align,
                        FallbackLineMetrics::measure_width(line, ssz),
                        point_anchor,
                    );
                    draw_fallback_text(
                        &mut self.fb,
                        Rect {
                            x: lx,
                            y: line_y,
                            w: srect[2],
                            h: metrics.line_h,
                        },
                        line,
                        ssz,
                        color_linear,
                        clip,
                    );
                    return;
                };
                let shaped = shape_cached(
                    &mut self.shaped_cache,
                    face,
                    face_hash,
                    line,
                    ssz,
                    axis_pairs,
                    features,
                );
                let lw = shaped.last().map_or(0.0, |(_, g)| g.x_offset + g.x_advance);
                let lx = align_line_x(srect[0], srect[2], align, lw, point_anchor);
                for (fi, sg) in shaped.iter() {
                    let gx = lx + sg.x_offset;
                    if let Some(c) = clip
                        && (gx + sg.x_advance + ssz < c.x || gx - ssz > c.x + c.w)
                    {
                        continue;
                    }
                    let (px_x, subpx_x) = quantize_subpixel_x(gx, ssz);
                    let (gface, ghash, _) =
                        resolve_glyph_face(face, face_hash, *fi, metrics.outline_px);
                    let raster = &mut self.raster_scratch;
                    let glyph = self.glyph_cache.get_or_rasterize(
                        RasterGlyphKey::new(
                            ghash,
                            sg.glyph_id,
                            metrics.outline_px,
                            axes_hash,
                            subpx_x,
                        ),
                        || {
                            let outline = outline_for_render(
                                gface,
                                sg.glyph_id,
                                metrics.hint_q6,
                                metrics.outline_px,
                                axis_pairs,
                            )
                            .ok()?;
                            let r = morf_font::rasterize_outline_subpixel(
                                &outline,
                                metrics.outline_px,
                                f32::from(subpx_x) * 0.25,
                                raster,
                            );
                            Some(CachedGlyph {
                                width: r.width,
                                height: r.height,
                                bearing_x: r.bearing_x,
                                bearing_y: r.bearing_y,
                                alpha: r.bitmap,
                            })
                        },
                    );
                    if let Some(g) = glyph
                        && g.width > 0
                        && g.height > 0
                    {
                        self.fb.composite_glyph_bitmap_clipped(
                            px_x + g.bearing_x,
                            by - g.bearing_y,
                            g.width as u32,
                            g.height as u32,
                            &g.alpha,
                            color_linear,
                            clip,
                        );
                    }
                }
            },
        );
    }
}

/// Iterates visible wrapped/split lines of `text` inside device-px `srect`, yielding
/// `(line_idx, n_lines, line_str, line_y, baseline_y)` using unified `morf_font::placement` math.
/// Shared by `SoftwareRenderer` (CPU) and `GpuSceneEncoder` (GPU) to prevent placement drift.
#[allow(clippy::too_many_arguments)]
pub fn for_each_text_line(
    text: &str,
    srect: [f32; 4],
    wrap: bool,
    max_lines: Option<usize>,
    metrics: &LineMetrics,
    clip: Option<[f32; 4]>,
    measure: impl Fn(&str) -> f32,
    mut emit: impl FnMut(usize, usize, &str, f32, i32),
) {
    let wrapped =
        (wrap || max_lines.is_some()).then(|| wrap_lines(text, srect[2], max_lines, measure));
    let n_lines = wrapped
        .as_ref()
        .map_or_else(|| text.split('\n').count().max(1), Vec::len);
    let top_y = morf_font::placement::text_block_top_y(srect[1], srect[3], n_lines, metrics);
    let mut visit = |li: usize, line: &str| {
        let line_y = top_y + li as f32 * metrics.line_h;
        if let Some(c) = clip
            && (line_y + metrics.line_h + metrics.ssz * 0.5 < c[1]
                || line_y - metrics.ssz * 0.5 > c[1] + c[3])
        {
            return;
        }
        let by =
            morf_font::placement::line_baseline(srect[1], srect[3], top_y, li, n_lines, metrics);
        emit(li, n_lines, line, line_y, by);
    };
    if let Some(lines) = wrapped.as_ref() {
        for (li, line) in lines.iter().enumerate() {
            visit(li, line.as_str());
        }
    } else {
        for (li, line) in text.split('\n').enumerate() {
            visit(li, line);
        }
    }
}

fn draws_contain_text(ops: &[Draw]) -> bool {
    ops.iter().any(|op| match op {
        Draw::Text(_) => true,
        Draw::Clip { ops, .. } | Draw::ClipRounded { ops, .. } | Draw::ClipPath { ops, .. } => {
            draws_contain_text(ops)
        }
        _ => false,
    })
}

#[inline]
fn intersect_geo_rects(
    a: morf_geometry::Rect,
    b: morf_geometry::Rect,
) -> Option<morf_geometry::Rect> {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (w, h) = (
        (a.x + a.w).min(b.x + b.w) - x0,
        (a.y + a.h).min(b.y + b.h) - y0,
    );
    (w > 0.0 && h > 0.0).then_some(morf_geometry::Rect { x: x0, y: y0, w, h })
}

/// Content hash of one command (the diff's equality: equal hashes are treated as identical commands).
/// Debug hot-reload CPU trampoline so `composite_shader` can run the `morf-shade` interpreter across parallel rows.
static HOT_SHADER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static HOT_SHADER_FN: std::sync::RwLock<Option<crate::ShaderCpuOverride>> =
    std::sync::RwLock::new(None);
struct HotShaderGuard;
impl HotShaderGuard {
    fn install(f: crate::ShaderCpuOverride) -> Self {
        if let Ok(mut g) = HOT_SHADER_FN.write() {
            *g = Some(f);
        }
        Self
    }
}
impl Drop for HotShaderGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = HOT_SHADER_FN.write() {
            *g = None;
        }
    }
}
fn invoke_hot_shader(input: &crate::ShaderInput<'_>, params: &[f32]) -> [f32; 4] {
    HOT_SHADER_FN
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|f| f.call(input, params)))
        .unwrap_or([0.0; 4])
}

/// Computes a non-zero hierarchical structural content+bounds hash for `cmds[start..start + len]`,
/// reusing any already-hashed nested [`GroupSpan`]s in `groups[first_child_group..]` in O(1) so
/// every command across the scene is hashed at most once.
pub(crate) fn hash_group_span(
    cmds: &[PaintCmd],
    groups: &[GroupSpan],
    first_child_group: usize,
    start: usize,
    len: usize,
    bounds: Rect,
) -> u64 {
    let mut hsh = Mix64::new();
    hsh.u64(len as u64);
    hsh.rect(bounds);
    let end = start.saturating_add(len).min(cmds.len());
    let mut i = start;
    let mut gi = first_child_group;
    while i < end {
        while gi < groups.len()
            && (groups[gi].len == 0 || groups[gi].hash == 0 || groups[gi].start < i)
        {
            gi += 1;
        }
        if let Some(g) = groups.get(gi)
            && g.start == i
            && g.start.saturating_add(g.len) <= end
        {
            hsh.u32(1);
            hsh.u64(g.len as u64);
            hsh.u64(g.hash);
            let g_end = g.start + g.len;
            i = g_end;
            gi += 1;
            while gi < groups.len() && groups[gi].start < g_end {
                gi += 1;
            }
        } else {
            hsh.u32(0);
            hsh.u64(hash_cmd(&cmds[i]));
            i += 1;
        }
    }
    let h = hsh.finish();
    if h == 0 { 1 } else { h }
}

pub(crate) fn hash_cmd(cmd: &PaintCmd) -> u64 {
    let mut hsh = Mix64::new();
    match cmd {
        PaintCmd::Quad {
            rect,
            radius,
            squircle_n,
            fill,
            stroke,
        } => {
            hsh.u32(1);
            hsh.rect(*rect);
            hsh.f32s(radius);
            hsh.f32(*squircle_n);
            match fill {
                None => hsh.u32(0),
                Some(p) => hsh.paint(p),
            }
            hsh.opt_border(stroke.as_ref());
        }
        PaintCmd::BackdropBlur {
            rect,
            radius,
            blur_px,
            tint,
        } => {
            hsh.u32(2);
            hsh.rect(*rect);
            hsh.f32s(radius);
            hsh.f32(*blur_px);
            hsh.color(*tint);
        }
        PaintCmd::BackdropEffect {
            rect,
            radius,
            effects,
            tint,
        } => {
            hsh.u32(17);
            hsh.rect(*rect);
            hsh.f32s(radius);
            hsh.effects(effects);
            hsh.color(*tint);
        }
        PaintCmd::TopSpecular {
            rect,
            radius,
            color,
        } => {
            hsh.u32(3);
            hsh.rect(*rect);
            hsh.f32s(radius);
            hsh.color(*color);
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
            hsh.u32(4);
            hsh.rect(*rect);
            hsh.f32s(radius);
            hsh.f32s(&[offset[0], offset[1], *blur, *spread]);
            hsh.color(*color);
            hsh.u32(u32::from(*inset));
        }
        PaintCmd::Weld {
            plates,
            k,
            fill,
            stroke,
        } => {
            hsh.u32(5);
            hsh.u32(plates.len() as u32);
            for (r, rad) in plates {
                hsh.rect(*r);
                hsh.f32(*rad);
            }
            hsh.f32(*k);
            hsh.color(*fill);
            hsh.opt_border(stroke.as_ref());
        }
        PaintCmd::Draw(d) => {
            hsh.u32(6);
            hsh.draw(d);
        }
        PaintCmd::Draws { draws, offset } => {
            return hash_draws_at(hash_draws_local(draws), *offset);
        }
        PaintCmd::Image { rect, image, style } => {
            hsh.u32(10);
            hsh.rect(*rect);
            hsh.image(image, style);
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
            hsh.u32(7);
            hsh.rect(*rect);
            hsh.bytes(text.as_bytes());
            hsh.f32(*size_px);
            hsh.color(*color);
            hsh.u64(font.as_ref().map_or(0, |f| f.content_hash()));
            hsh.u32(u32::from(*weight));
            hsh.u32(axes.len() as u32);
            for (t, v) in axes {
                hsh.bytes(t);
                hsh.f32(*v);
            }
            hsh.u32(features.len() as u32);
            for &(t, on) in features {
                hsh.bytes(&t);
                hsh.u32(u32::from(on));
            }
            hsh.u32(*align as u32);
            match max_lines {
                None => hsh.u32(0),
                Some(n) => {
                    hsh.u32(1);
                    hsh.u64(*n as u64);
                }
            }
            hsh.u32(u32::from(*wrap));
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
            hsh.u32(11);
            hsh.rect(*rect);
            hsh.f32s(radii);
            hsh.u64(shader.id);
            hsh.u32(params.len() as u32);
            hsh.f32s(params);
            hsh.f32s(&[*time, pointer[0], pointer[1]]);
            hsh.u32(u32::from(*hovered));
            hsh.u64(data.as_ref().map_or(0, |d| d.content_hash()));
            hsh.u64(image.as_ref().map_or(0, |im| im.content_hash()));
            hsh.stops(ramp.as_deref().unwrap_or(&[]));
        }
        PaintCmd::SetBlend(m) => {
            hsh.u32(12);
            hsh.u32(*m as u32);
        }
        PaintCmd::PushClip(r) => {
            hsh.u32(8);
            hsh.rect(*r);
        }
        PaintCmd::PushRoundedClip {
            rect,
            radius,
            squircle_n,
        } => {
            hsh.u32(15);
            hsh.rect(*rect);
            hsh.f32s(radius);
            hsh.f32(*squircle_n);
        }
        PaintCmd::PushPathClip { path, rule } => {
            hsh.u32(16);
            hsh.path(path);
            hsh.u32(*rule as u32);
        }
        PaintCmd::PopClip => hsh.u32(9),
        PaintCmd::PushLayer {
            bounds,
            opacity,
            blend,
            mask,
            effects,
        } => {
            hsh.u32(13);
            hsh.rect(*bounds);
            hsh.f32(*opacity);
            hsh.u32(*blend as u32);
            match mask {
                None => hsh.u32(0),
                Some(p) => {
                    hsh.u32(1);
                    hsh.paint(p);
                }
            }
            hsh.effects(effects);
        }
        PaintCmd::PopLayer => hsh.u32(14),
    }
    hsh.finish()
}

fn hash_records(recs: &[CmdRec], scale: f32, w: u32, h: u32, clear: [f32; 4]) -> u64 {
    let mut hsh = Mix64::new();
    hsh.f32(scale);
    hsh.u32(w);
    hsh.u32(h);
    hsh.f32s(&clear);
    hsh.u32(recs.len() as u32);
    for r in recs {
        hsh.u64(r.hash);
    }
    hsh.finish()
}

fn find_opaque_cover(cmds: &[PaintCmd], s: f32, target: Rect) -> Option<(usize, LinearRgba)> {
    let (mut depth, mut blend, mut best) = (0usize, morf_gpu::BlendMode::SrcOver, None);
    for (i, cmd) in cmds.iter().enumerate() {
        match cmd {
            PaintCmd::SetBlend(m) => blend = *m,
            PaintCmd::PushClip(_)
            | PaintCmd::PushRoundedClip { .. }
            | PaintCmd::PushPathClip { .. }
            | PaintCmd::PushLayer { .. } => depth += 1,
            PaintCmd::PopClip | PaintCmd::PopLayer => depth = depth.saturating_sub(1),
            PaintCmd::Quad {
                rect,
                radius,
                fill: Some(Paint::Solid(lin)),
                stroke: None,
                ..
            } if depth == 0
                && blend == morf_gpu::BlendMode::SrcOver
                && lin[3] >= 0.999_99
                && lin.iter().all(|v| v.is_finite())
                && radius.iter().all(|&r| r <= 0.0) =>
            {
                let (x, y, w, h) = (rect.x * s, rect.y * s, rect.w * s, rect.h * s);
                if x <= target.x
                    && y <= target.y
                    && x + w >= target.x + target.w
                    && y + h >= target.y + target.h
                {
                    best = Some((i + 1, LinearRgba::new(lin[0], lin[1], lin[2], lin[3])));
                }
            }
            _ => {}
        }
    }
    best
}

fn shape_cached(
    cache: &mut ShapedCache,
    face: &morf_font::FontFace,
    face_hash: u64,
    text: &str,
    size_px: f32,
    axes: &[(&str, f32)],
    features: &[([u8; 4], bool)],
) -> Arc<[(usize, morf_font::ShapedGlyph)]> {
    if text.len() > 256 {
        return face
            .shape_text_with_fallbacks_and_features(text, size_px, axes, features)
            .into();
    }
    let size = size_px.to_bits();
    let mut h = Mix64::new();
    h.u64(face_hash);
    h.u32(size);
    h.bytes(text.as_bytes());
    for &(t, v) in axes {
        h.bytes(t.as_bytes());
        h.f32(v);
    }
    h.u32(features.len() as u32);
    for &(t, on) in features {
        h.bytes(&t);
        h.u32(u32::from(on));
    }
    let hk = h.finish();
    if let Some(bucket) = cache.buckets.get_mut(&hk) {
        for e in bucket.iter_mut() {
            if e.face == face_hash
                && e.size == size
                && &*e.text == text
                && e.axes.len() == axes.len()
                && e.axes
                    .iter()
                    .zip(axes)
                    .all(|(&(t, v), &(at, av))| t.as_slice() == at.as_bytes() && v == av.to_bits())
                && e.features.as_ref() == features
            {
                cache.tick += 1;
                e.tick = cache.tick;
                return Arc::clone(&e.glyphs);
            }
        }
    }
    if cache.len >= 512
        && let Some((bk, bi)) = cache
            .buckets
            .iter()
            .flat_map(|(&k, v)| v.iter().enumerate().map(move |(i, e)| (e.tick, k, i)))
            .min_by_key(|&(t, _, _)| t)
            .map(|(_, k, i)| (k, i))
    {
        if let Some(v) = cache.buckets.get_mut(&bk) {
            v.swap_remove(bi);
            if v.is_empty() {
                cache.buckets.remove(&bk);
            }
        }
        cache.len -= 1;
    }
    let glyphs: Arc<[(usize, morf_font::ShapedGlyph)]> = face
        .shape_text_with_fallbacks_and_features(text, size_px, axes, features)
        .into();
    let key_axes: Box<[([u8; 4], u32)]> = axes
        .iter()
        .map(|&(t, v)| (t.as_bytes().try_into().unwrap_or([0; 4]), v.to_bits()))
        .collect();
    cache.tick += 1;
    cache.len += 1;
    cache.buckets.entry(hk).or_default().push(ShapedEntry {
        face: face_hash,
        text: text.into(),
        size,
        axes: key_axes,
        features: features.into(),
        tick: cache.tick,
        glyphs: Arc::clone(&glyphs),
    });
    glyphs
}

impl ResolvedScene {
    /// Deterministic content hash of every paint command in this scene.
    ///
    /// Hashes command payloads by value (never by heap pointer address) so identical commands in
    /// distinct allocations hash identically and different commands at recycled allocator
    /// addresses do not collide.
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        let mut hsh = Mix64::new();
        hsh.u64(self.commands.len() as u64);
        for cmd in &self.commands {
            hsh.u64(hash_cmd(cmd));
        }
        hsh.finish()
    }
}

#[cfg(feature = "surface-tree")]
impl ResolvedScene {
    fn of(commands: Vec<PaintCmd>) -> Self {
        Self {
            commands,
            ..Self::default()
        }
    }

    /// A copy of this scene without the commands in `ranges`.
    #[must_use]
    pub fn without(&self, ranges: &[std::ops::Range<usize>]) -> Self {
        let kept = self
            .commands
            .iter()
            .enumerate()
            .filter(|(i, _)| !ranges.iter().any(|r| r.contains(i)));
        Self::of(kept.map(|(_, c)| c.clone()).collect())
    }

    /// This scene followed by `other` painted over it as one scene.
    #[must_use]
    pub fn then(&self, other: &Self) -> Self {
        Self::of(
            self.commands
                .iter()
                .chain(&other.commands)
                .cloned()
                .collect(),
        )
    }

    /// Only the commands of `parts`, each under the clips, layers and blend mode it has in the full scene, and
    /// without the commands of `holes`. For drawing over transparency.
    #[must_use]
    pub fn only(&self, parts: &[std::ops::Range<usize>], holes: &[std::ops::Range<usize>]) -> Self {
        let mut out = Vec::new();
        for part in parts {
            let mut open: Vec<&PaintCmd> = Vec::new();
            let mut blend = None;
            for cmd in &self.commands[..part.start] {
                match cmd {
                    PaintCmd::PopClip | PaintCmd::PopLayer => drop(open.pop()),
                    PaintCmd::SetBlend(_) => blend = Some(cmd),
                    _ if is_push(cmd) => open.push(cmd),
                    _ => {}
                }
            }
            out.extend(open.iter().copied().cloned());
            out.extend(blend.cloned());
            let inner: Vec<_> = holes
                .iter()
                .filter(|h| *h != part && h.start >= part.start && h.end <= part.end)
                .collect();
            out.extend(
                part.clone()
                    .filter(|i| !inner.iter().any(|h| h.contains(i)))
                    .map(|i| self.commands[i].clone()),
            );
            out.extend(blend.map(|_| PaintCmd::SetBlend(morf_gpu::BlendMode::default())));
            out.extend(open.iter().rev().map(|c| match c {
                PaintCmd::PushLayer { .. } => PaintCmd::PopLayer,
                _ => PaintCmd::PopClip,
            }));
        }
        Self::of(out)
    }

    /// Conservative device-px bounds of what `only` draws at `scale`. `None` when it draws nothing.
    #[must_use]
    pub fn ink(&self, scale: f32) -> Option<Rect> {
        let mut clips: Vec<Option<Rect>> = Vec::new();
        let mut all: Option<Rect> = None;
        let meet = |a: Rect, b: Rect| {
            let (x, y) = (a.x.max(b.x), a.y.max(b.y));
            let (r, d) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
            Rect {
                x,
                y,
                w: (r - x).max(0.0),
                h: (d - y).max(0.0),
            }
        };
        let device = |r: &Rect| Rect {
            x: r.x * scale - 1.0,
            y: r.y * scale - 1.0,
            w: r.w * scale + 2.0,
            h: r.h * scale + 2.0,
        };
        for cmd in &self.commands {
            let outer = clips.last().copied().flatten();
            let ink = match cmd {
                PaintCmd::PushClip(rect) | PaintCmd::PushRoundedClip { rect, .. } => {
                    clips.push(Some(outer.map_or(device(rect), |o| meet(o, device(rect)))));
                    continue;
                }
                PaintCmd::PushPathClip { .. } => {
                    clips.push(outer);
                    continue;
                }
                PaintCmd::PopClip => {
                    clips.pop();
                    continue;
                }
                PaintCmd::PushLayer { effects, .. } if effects.is_empty() => continue,
                PaintCmd::PopLayer | PaintCmd::SetBlend(_) => continue,
                // Text over several lines stays in its box.
                PaintCmd::Text { rect, .. } => cmd_bounds(cmd, scale).unwrap_or(device(rect)),
                _ => match cmd_bounds(cmd, scale) {
                    Some(r) => r,
                    None => continue,
                },
            };
            let ink = outer.map_or(ink, |o| meet(o, ink));
            if ink.w > 0.0 && ink.h > 0.0 {
                all = Some(all.map_or(ink, |a| union_rect(a, ink)));
            }
        }
        all
    }
}

#[cfg(feature = "surface-tree")]
const fn is_push(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PushClip(_)
            | PaintCmd::PushRoundedClip { .. }
            | PaintCmd::PushPathClip { .. }
            | PaintCmd::PushLayer { .. }
    )
}

fn cmd_bounds(cmd: &PaintCmd, s: f32) -> Option<Rect> {
    let exp = |r: Rect, pad: f32| Rect {
        x: r.x * s - pad,
        y: r.y * s - pad,
        w: r.w * s + 2.0 * pad,
        h: r.h * s + 2.0 * pad,
    };
    match cmd {
        PaintCmd::Quad { rect, stroke, .. } => Some(exp(
            *rect,
            2.0 + stroke.as_ref().map_or(0.0, |b| (b.width * s).max(0.0)),
        )),
        PaintCmd::BackdropBlur { rect, blur_px, .. } => {
            Some(exp(*rect, morf_gpu::blur_reach_px(*blur_px * s) + 2.0))
        }
        PaintCmd::BackdropEffect { rect, effects, .. } => {
            Some(exp(*rect, effects.reach_px(s) + 2.0))
        }
        PaintCmd::TopSpecular { rect, .. } => Some(exp(*rect, 2.0)),
        PaintCmd::Shadow {
            rect,
            offset,
            blur,
            spread,
            inset,
            ..
        } => Some(if *inset {
            exp(*rect, 2.0)
        } else {
            exp(
                Rect {
                    x: rect.x + offset[0],
                    y: rect.y + offset[1],
                    w: rect.w,
                    h: rect.h,
                },
                (blur.max(0.0) * s * 2.2).ceil() + (spread * s).max(0.0) + 3.0,
            )
        }),
        PaintCmd::Weld {
            plates, k, stroke, ..
        } => {
            let pad =
                (*k * s).max(0.0) + stroke.as_ref().map_or(0.0, |b| (b.width * s).max(0.0)) + 2.0;
            let mut u = plates.first().map(|(r, _)| exp(*r, pad))?;
            for (r, _) in &plates[1..] {
                u = union_rect(u, exp(*r, pad));
            }
            Some(u)
        }
        PaintCmd::Draw(d) => Some(draw_bounds(d, s)),
        PaintCmd::Draws { draws, offset } => {
            Some(shift_bounds(draws_bounds_local(draws, s), *offset, s))
        }
        PaintCmd::Image { rect, .. } => Some(exp(*rect, 1.0)),
        PaintCmd::Shader { rect, .. } => Some(exp(*rect, 2.0)),
        PaintCmd::Text {
            rect,
            text,
            size_px,
            font,
            weight,
            axes,
            features,
            align,
            wrap,
            max_lines,
            ..
        } => {
            if *wrap || max_lines.is_some_and(|n| n > 1) || text.contains('\n') {
                return None;
            }
            let sz = size_px.max(0.0);
            let mut abuf = [([0u8; 4], 0.0f32); 5];
            let ax: &[([u8; 4], f32)] = if *weight != 400 && !axes.iter().any(|(t, _)| t == b"wght")
            {
                let n = axes.len().min(4);
                abuf[..n].copy_from_slice(&axes[..n]);
                abuf[n] = (*b"wght", f32::from(*weight));
                &abuf[..=n]
            } else {
                axes
            };
            let m = crate::dsl::measure_text_with_face_and_features(
                font.as_deref(),
                text.as_str(),
                sz,
                ax,
                features,
            );
            let srect = [rect.x * s, rect.y * s, rect.w * s, rect.h * s];
            let ssz = (sz * s).max(1.0);
            let b = text_ink_bounds(
                srect,
                (*align).into(),
                false,
                m.w * s,
                1,
                font.as_deref(),
                ssz,
            );
            Some(Rect {
                x: b[0],
                y: b[1],
                w: b[2],
                h: b[3],
            })
        }
        PaintCmd::PushLayer {
            bounds, effects, ..
        } => Some(exp(*bounds, effects.reach_px(s) + 2.0)),
        PaintCmd::SetBlend(_)
        | PaintCmd::PushClip(_)
        | PaintCmd::PushRoundedClip { .. }
        | PaintCmd::PushPathClip { .. }
        | PaintCmd::PopClip
        | PaintCmd::PopLayer => None,
    }
}

/// One command's diff record: content hash, device-px bounds at the diff scale, and what the diff must know.
#[derive(Debug, Clone, Copy)]
struct CmdRec {
    hash: u64,
    bounds: Option<Rect>,
    kind: RecKind,
}
#[derive(Debug, Clone, Copy, PartialEq)]
enum RecKind {
    Other,
    Text,
    /// `BackdropBlur`/`BackdropEffect` with device-px reach (`u32::MAX` = non-finite -> escalate to full).
    Blur(u32),
    Push(Rect),
    Pop,
    PushLayer(Rect),
    PopLayer,
    Blend(morf_gpu::BlendMode),
    /// A solid quad: style hash, device-px rect, `[edge, corner]` inward reach, and whether it has a stroke.
    Rect(u64, Rect, [f32; 2], bool),
}

/// Cached local-space diff data for one keyed drawing id (scale-independent `local_hash`, plus `local_bounds`
/// at `scale_bits`).
#[derive(Debug, Clone, Copy)]
struct CachedDrawn {
    local_hash: u64,
    scale_bits: u32,
    local_bounds: Rect,
    used: u64,
}
#[derive(Debug, Clone, Copy)]
enum SpanReuse {
    FromPrev { from: usize, balanced: bool },
    Ready(CmdRec),
}

#[derive(Debug, Clone, Copy)]
struct DrawnSpan {
    start: usize,
    len: usize,
    balanced: bool,
}

#[derive(Debug, Clone, Copy)]
struct CachedGroup {
    start: usize,
    len: usize,
    bounds_bits: [u32; 4],
    hash: u64,
    balanced: bool,
}

#[inline]
fn group_bounds_bits(r: Rect) -> [u32; 4] {
    [
        crate::dsl::f32_bits(r.x),
        crate::dsl::f32_bits(r.y),
        crate::dsl::f32_bits(r.w),
        crate::dsl::f32_bits(r.h),
    ]
}

/// The tile diff's state: last and current frame records and reused output buffers (no per-frame allocation).
#[derive(Debug, Default)]
struct DiffScratch {
    prev: Vec<CmdRec>,
    curr: Vec<CmdRec>,
    clips: Vec<Rect>,
    layers: Vec<Rect>,
    spans: Vec<[u32; 4]>,
    /// Each keyed drawing's first record, count, and clip/layer balance in `prev` / `curr`, plus scale.
    prev_drawn: Drawn,
    curr_drawn: Drawn,
    /// Previous and current frames' hashed [`GroupSpan`]s for zero-rehash reuse and group-aligned diffing.
    prev_groups: Vec<CachedGroup>,
    curr_groups: Vec<CachedGroup>,
    prev_group_map: crate::dsl::FastMap<u64, usize>,
    curr_group_anchors: crate::dsl::FastMap<u64, usize>,
    /// Reusable scratch list of `(bounds_px, reach_px)` blur regions for fixed-point tile dilation.
    blur_scratch: Vec<([u32; 4], u32)>,
    /// Per-drawing local hash and bounds cache for `PaintCmd::Draws` (survives moves and temporary hiding).
    drawn: crate::dsl::FastMap<u64, CachedDrawn>,
    /// This record's reused spans: first index in `curr`, count, and where the records come from.
    copies: Vec<(usize, usize, SpanReuse)>,
    /// Newly recorded keyed spans needing one-time clip/layer stack balance verification after `curr` is built.
    pending_balance: Vec<(u64, usize, usize)>,
    /// Sorted, non-overlapping, stack-balanced `(start, end)` ranges copied verbatim from `prev[start..end]`
    /// into `curr[start..end]`, enabling O(1) span skipping during `tile_damage`.
    unchanged_spans: Vec<(usize, usize)>,
    frame: u64,
    copied: usize,
    skipped_group_spans: usize,
    #[cfg(test)]
    skipped_records: usize,
    prev_meta: Option<(u64, u32, u32, u32, [u32; 4])>,
    curr_meta: Option<(u64, u32, u32, u32, [u32; 4])>,
    same_as_prev: bool,
    /// Scratch unique-hash anchor map for aligned unequal-length diffs (reused across frames).
    anchors: crate::dsl::FastMap<u64, u32>,
    p_clips: Vec<(Rect, u64)>,
    c_clips: Vec<(Rect, u64)>,
    p_layers: Vec<(Rect, u64)>,
    c_layers: Vec<(Rect, u64)>,
}
#[derive(Debug, Default)]
struct Drawn {
    at: crate::dsl::FastMap<u64, DrawnSpan>,
    scale: u32,
}

/// Returns true iff `recs` has balanced `Push`/`Pop` and `PushLayer`/`PopLayer` nesting (depth never drops
/// below 0 and ends at 0) and ends in neutral `SrcOver` blend mode, so skipping the entire span from a
/// neutral state leaves the caller's clip, layer, and blend state unchanged.
fn is_stack_balanced(recs: &[CmdRec]) -> bool {
    let (mut clip_depth, mut layer_depth, mut blend) =
        (0isize, 0isize, morf_gpu::BlendMode::SrcOver);
    for r in recs {
        match r.kind {
            RecKind::Push(_) => clip_depth += 1,
            RecKind::Pop => {
                clip_depth -= 1;
                if clip_depth < 0 {
                    return false;
                }
            }
            RecKind::PushLayer(_) => layer_depth += 1,
            RecKind::PopLayer => {
                layer_depth -= 1;
                if layer_depth < 0 {
                    return false;
                }
            }
            RecKind::Blend(m) => blend = m,
            _ => {}
        }
    }
    clip_depth == 0 && layer_depth == 0 && blend == morf_gpu::BlendMode::SrcOver
}

fn hash_draws_local(draws: &[Draw]) -> u64 {
    let mut hsh = Mix64::new();
    hsh.u32(18);
    hsh.draws(draws);
    hsh.finish()
}
#[inline]
fn hash_draws_at(local_hash: u64, offset: [f32; 2]) -> u64 {
    let mut hsh = Mix64::from_key(crate::dsl::CanvasKey::raw(local_hash));
    hsh.f32s(&offset);
    hsh.finish()
}
fn draw_bounds(d: &Draw, s: f32) -> Rect {
    let exp = |r: Rect, pad: f32| Rect {
        x: r.x * s - pad,
        y: r.y * s - pad,
        w: r.w * s + 2.0 * pad,
        h: r.h * s + 2.0 * pad,
    };
    match d {
        Draw::Hit { .. } => Rect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        },
        Draw::Clip { rect, .. } | Draw::ClipRounded { rect, .. } => exp(to_core(*rect), 1.0),
        Draw::ClipPath { path, .. } => exp(to_core(path.bounds()), 1.0),
        Draw::Text(t) => t.ink_bounds_scaled(s).map_or(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
            to_core,
        ),
        other => other.bounds().map_or(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
            |b| exp(to_core(b), 2.0),
        ),
    }
}
fn draws_bounds_local(draws: &[Draw], s: f32) -> Rect {
    let mut u: Option<Rect> = None;
    for d in draws {
        let b = draw_bounds(d, s);
        if b.w > 0.0 && b.h > 0.0 {
            u = Some(u.map_or(b, |a| union_rect(a, b)));
        }
    }
    u.unwrap_or(Rect {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    })
}
#[inline]
fn shift_bounds(b: Rect, offset: [f32; 2], s: f32) -> Rect {
    if b.w <= 0.0 || b.h <= 0.0 {
        b
    } else {
        Rect {
            x: b.x + offset[0] * s,
            y: b.y + offset[1] * s,
            w: b.w,
            h: b.h,
        }
    }
}

/// One command's diff record at scale `s`.
fn cmd_rec(c: &PaintCmd, s: f32) -> CmdRec {
    let snapped = |r: Rect| Rect {
        x: (r.x * s).floor(),
        y: (r.y * s).floor(),
        w: ((r.x + r.w) * s).ceil() - (r.x * s).floor(),
        h: ((r.y + r.h) * s).ceil() - (r.y * s).floor(),
    };
    let bounds = cmd_bounds(c, s);
    CmdRec {
        hash: hash_cmd(c),
        bounds,
        kind: match c {
            PaintCmd::Text { .. } => RecKind::Text,
            PaintCmd::BackdropBlur { blur_px, .. } => {
                let r = morf_gpu::blur_reach_px(*blur_px * s);
                let reach = if r.is_finite() && r >= 0.0 {
                    r.ceil().min(u32::MAX as f32) as u32
                } else {
                    u32::MAX
                };
                RecKind::Blur(reach)
            }
            PaintCmd::BackdropEffect { effects, .. } => {
                let r = effects.reach_px(s);
                let reach = if r.is_finite() && r >= 0.0 {
                    r.ceil().min(u32::MAX as f32) as u32
                } else {
                    u32::MAX
                };
                RecKind::Blur(reach)
            }
            PaintCmd::PopClip => RecKind::Pop,
            PaintCmd::PushClip(r) => RecKind::Push(Rect {
                x: r.x * s,
                y: r.y * s,
                w: r.w * s,
                h: r.h * s,
            }),
            PaintCmd::PushRoundedClip { rect: r, .. } => RecKind::Push(snapped(*r)),
            PaintCmd::PushPathClip { path, .. } => RecKind::Push(snapped(to_core(path.bounds()))),
            PaintCmd::PushLayer { .. } => RecKind::PushLayer(bounds.unwrap_or_default()),
            PaintCmd::PopLayer => RecKind::PopLayer,
            PaintCmd::SetBlend(m) => RecKind::Blend(*m),
            PaintCmd::Quad {
                rect: r,
                radius,
                squircle_n,
                fill: Some(p @ Paint::Solid(_)),
                stroke,
            } if stroke.as_ref().is_none_or(|b| {
                b.align == BorderAlign::Inside && matches!(b.paint, Paint::Solid(_))
            }) =>
            {
                let mut h = Mix64::new();
                h.paint(p);
                h.f32s(radius);
                h.f32(*squircle_n);
                h.opt_border(stroke.as_ref());
                let edge = 2.0 + stroke.as_ref().map_or(0.0, |b| (b.width * s).max(0.0));
                RecKind::Rect(
                    h.finish(),
                    Rect {
                        x: r.x * s,
                        y: r.y * s,
                        w: r.w * s,
                        h: r.h * s,
                    },
                    [
                        edge,
                        edge + radius.iter().fold(0.0f32, |m, v| m.max(*v)) * s,
                    ],
                    stroke.is_some(),
                )
            }
            _ => RecKind::Other,
        },
    }
}

impl DiffScratch {
    /// Records `scene` at scale `s` into `curr`; returns the scene hash. A keyed drawing cached at the same
    /// scale reuses its local hash and bounds (even if moved) rather than hashing its paths again.
    fn record(&mut self, scene: &ResolvedScene, s: f32, w: u32, h: u32, clear: [f32; 4]) -> u64 {
        let (cmds, sb, clear_bits) = (
            &scene.commands,
            s.to_bits(),
            clear.map(crate::dsl::f32_bits),
        );
        self.frame += 1;
        let frame = self.frame;
        if frame.is_multiple_of(600) {
            self.drawn.retain(|_, d| frame - d.used < 600);
        }
        let Self {
            prev,
            curr,
            prev_drawn,
            curr_drawn,
            prev_groups,
            curr_groups,
            prev_group_map,
            drawn,
            copies,
            pending_balance,
            unchanged_spans,
            copied,
            skipped_group_spans,
            prev_meta,
            curr_meta,
            same_as_prev,
            ..
        } = self;
        *same_as_prev = false;
        curr_drawn.scale = sb;
        curr_drawn.at.clear();
        curr_groups.clear();
        copies.clear();
        pending_balance.clear();
        unchanged_spans.clear();
        *copied = 0;
        *skipped_group_spans = 0;
        for k in &scene.keyed {
            if k.start
                .checked_add(k.len)
                .is_none_or(|end| end > cmds.len())
            {
                continue;
            }
            if k.len == 1
                && let PaintCmd::Draws { draws, offset } = &cmds[k.start]
            {
                let (local_hash, local_bounds) = if let Some(d) = drawn.get_mut(&k.drawing) {
                    d.used = frame;
                    if d.scale_bits == sb {
                        *copied += 1;
                    } else {
                        (d.scale_bits, d.local_bounds) = (sb, draws_bounds_local(draws, s));
                    }
                    (d.local_hash, d.local_bounds)
                } else {
                    let (lh, lb) = (hash_draws_local(draws), draws_bounds_local(draws, s));
                    drawn.insert(
                        k.drawing,
                        CachedDrawn {
                            local_hash: lh,
                            scale_bits: sb,
                            local_bounds: lb,
                            used: frame,
                        },
                    );
                    (lh, lb)
                };
                let rec = CmdRec {
                    hash: hash_draws_at(local_hash, *offset),
                    bounds: Some(shift_bounds(local_bounds, *offset, s)),
                    kind: RecKind::Other,
                };
                copies.push((k.start, 1, SpanReuse::Ready(rec)));
                continue;
            }
            if prev_drawn.scale == sb
                && let Some(&prev_span) = prev_drawn.at.get(&k.drawing)
                && prev_span.len == k.len
                && prev_span.start + prev_span.len <= prev.len()
            {
                *copied += prev_span.len;
                copies.push((
                    k.start,
                    prev_span.len,
                    SpanReuse::FromPrev {
                        from: prev_span.start,
                        balanced: prev_span.balanced,
                    },
                ));
                curr_drawn.at.insert(
                    k.drawing,
                    DrawnSpan {
                        start: k.start,
                        len: k.len,
                        balanced: prev_span.balanced,
                    },
                );
            } else {
                curr_drawn.at.insert(
                    k.drawing,
                    DrawnSpan {
                        start: k.start,
                        len: k.len,
                        balanced: false,
                    },
                );
                pending_balance.push((k.drawing, k.start, k.len));
            }
        }
        // Match structural `GroupSpan`s against previous frame's stack-balanced groups to skip
        // per-command `hash_cmd` + `cmd_bounds` even for unmemoized subtrees.
        if prev_drawn.scale == sb && !prev_groups.is_empty() {
            let mut matched_until = 0usize;
            for g in &scene.groups {
                if g.len < 4
                    || g.hash == 0
                    || g.start < matched_until
                    || g.start
                        .checked_add(g.len)
                        .is_none_or(|end| end > cmds.len())
                {
                    continue;
                }
                let gb = group_bounds_bits(g.bounds);
                let matched_prev = match prev_group_map.get(&g.hash).copied() {
                    Some(idx) if idx != usize::MAX => {
                        let pg = prev_groups[idx];
                        (pg.len == g.len
                            && pg.bounds_bits == gb
                            && pg.balanced
                            && pg.start + pg.len <= prev.len())
                        .then_some(pg.start)
                    }
                    Some(_) => {
                        let idx = prev_groups.partition_point(|pg| pg.start < g.start);
                        prev_groups[idx..]
                            .iter()
                            .take_while(|pg| pg.start == g.start)
                            .find(|pg| {
                                pg.hash == g.hash
                                    && pg.len == g.len
                                    && pg.bounds_bits == gb
                                    && pg.balanced
                                    && pg.start + pg.len <= prev.len()
                            })
                            .map(|pg| pg.start)
                    }
                    None => None,
                };
                if let Some(from) = matched_prev {
                    *skipped_group_spans += 1;
                    copies.push((
                        g.start,
                        g.len,
                        SpanReuse::FromPrev {
                            from,
                            balanced: true,
                        },
                    ));
                    matched_until = g.start + g.len;
                }
            }
        }
        if !copies
            .is_sorted_by(|a, b| (a.0, std::cmp::Reverse(a.1)) <= (b.0, std::cmp::Reverse(b.1)))
        {
            copies.sort_unstable_by_key(|c| (c.0, std::cmp::Reverse(c.1)));
        }
        // O(spans) fast path: entire command list is partitioned by unchanged `FromPrev` spans at identical offsets.
        if let Some((ph, psb, pw, phh, pclear)) = *prev_meta
            && (psb, pw, phh, pclear) == (sb, w, h, clear_bits)
            && prev.len() == cmds.len()
            && !copies.is_empty()
        {
            let mut covered = 0usize;
            let mut all_ident = true;
            for &(start, len, how) in copies.iter() {
                if start < covered {
                    continue;
                }
                if start != covered
                    || !matches!(how, SpanReuse::FromPrev { from, .. } if from == start)
                {
                    all_ident = false;
                    break;
                }
                covered = start + len;
            }
            if all_ident && covered == cmds.len() {
                *same_as_prev = true;
                *curr_meta = *prev_meta;
                return ph;
            }
        }
        curr.clear();
        let mut i = 0;
        for &(start, len, how) in copies.iter() {
            if start < i {
                continue;
            }
            curr.extend(cmds[i..start].iter().map(|c| cmd_rec(c, s)));
            match how {
                SpanReuse::Ready(rec) => curr.push(rec),
                SpanReuse::FromPrev { from, balanced } => {
                    curr.extend_from_slice(&prev[from..from + len]);
                    if balanced && from == start && len > 0 {
                        if let Some(last) = unchanged_spans.last_mut()
                            && last.1 == start
                        {
                            last.1 = start + len;
                        } else {
                            unchanged_spans.push((start, start + len));
                        }
                    }
                }
            }
            i = start + len;
        }
        curr.extend(cmds[i..].iter().map(|c| cmd_rec(c, s)));
        for (drawing, start, len) in pending_balance.drain(..) {
            if let Some(span) = curr_drawn.at.get_mut(&drawing)
                && span.start == start
                && span.len == len
            {
                span.balanced = is_stack_balanced(&curr[start..start + len]);
            }
        }
        for g in &scene.groups {
            if g.len >= 4
                && g.hash != 0
                && g.start
                    .checked_add(g.len)
                    .is_some_and(|end| end <= curr.len())
            {
                let balanced = is_stack_balanced(&curr[g.start..g.start + g.len]);
                curr_groups.push(CachedGroup {
                    start: g.start,
                    len: g.len,
                    bounds_bits: group_bounds_bits(g.bounds),
                    hash: g.hash,
                    balanced,
                });
            }
        }
        let hsh = hash_records(curr, s, w, h, clear);
        *curr_meta = Some((hsh, sb, w, h, clear_bits));
        hsh
    }
    /// The current records become the baseline.
    fn commit(&mut self) {
        if std::mem::take(&mut self.same_as_prev) {
            return;
        }
        std::mem::swap(&mut self.prev, &mut self.curr);
        std::mem::swap(&mut self.prev_drawn, &mut self.curr_drawn);
        std::mem::swap(&mut self.prev_groups, &mut self.curr_groups);
        self.prev_group_map.clear();
        for (i, g) in self.prev_groups.iter().enumerate() {
            if g.balanced && g.hash != 0 {
                self.prev_group_map
                    .entry(g.hash)
                    .and_modify(|slot| *slot = usize::MAX)
                    .or_insert(i);
            }
        }
        self.prev_meta = self.curr_meta;
    }
    /// Drops the baseline: the next diff damages everything.
    fn forget(&mut self) {
        self.prev.clear();
        self.prev_drawn.at.clear();
        self.prev_groups.clear();
        self.prev_group_map.clear();
        self.unchanged_spans.clear();
        self.prev_meta = None;
        self.same_as_prev = false;
    }

    /// Dilates dirty tiles iteratively to fixed point over all `BackdropBlur`/`BackdropEffect`
    /// commands in `curr` and `prev` using [`TileGrid::dilate_blurs_fixed_point`]. Returns `false`
    /// (escalating to full-frame damage) if any blur has non-finite bounds/reach or dilated dirty
    /// ratio reaches `0.75`.
    fn expand_blur_damage(&mut self, grid: &mut TileGrid, vw: u32, vh: u32) -> bool {
        self.blur_scratch.clear();
        for c in self.curr.iter().chain(&self.prev) {
            if let RecKind::Blur(reach) = c.kind {
                if reach == u32::MAX {
                    return false;
                }
                let Some(b) = c.bounds else {
                    return false;
                };
                if !(b.x.is_finite() && b.y.is_finite() && b.w.is_finite() && b.h.is_finite()) {
                    return false;
                }
                let px = to_px_rect(b, vw, vh);
                if px[2] > 0 && px[3] > 0 {
                    self.blur_scratch.push((px, reach));
                }
            }
        }
        if self.blur_scratch.is_empty() {
            return grid.dirty_ratio() < 0.75;
        }
        grid.dilate_blurs_fixed_point(&mut self.blur_scratch, 0.75)
    }

    /// Marks the tiles `prev` -> `curr` changed; returns the length of the unchanged prefix
    /// outside any clip, or `None` when the frame must be repainted in full.
    fn tile_damage_aligned(&mut self, grid: &mut TileGrid, vw: u32, vh: u32) -> Option<usize> {
        grid.clear();
        self.clips.clear();
        let vp = px_to_rect([0, 0, vw, vh]);
        let min_len = self.prev.len().min(self.curr.len());
        let (mut c_dep, mut l_dep, mut blend, mut prefix) =
            (0usize, 0usize, morf_gpu::BlendMode::SrcOver, 0usize);
        for i in 0..min_len {
            if self.prev[i].hash != self.curr[i].hash {
                break;
            }
            match self.curr[i].kind {
                RecKind::Push(_) => c_dep += 1,
                RecKind::Pop => c_dep = c_dep.saturating_sub(1),
                RecKind::PushLayer(_) => l_dep += 1,
                RecKind::PopLayer => l_dep = l_dep.saturating_sub(1),
                RecKind::Blend(m) => blend = m,
                _ => {}
            }
            if c_dep == 0 && l_dep == 0 && blend == morf_gpu::BlendMode::SrcOver {
                prefix = i + 1;
            }
        }
        let (mut rc_dep, mut rl_dep, mut suffix) = (0i32, 0i32, 0usize);
        let max_suf = min_len - prefix;
        for k in 0..max_suf {
            let (a, b) = (
                &self.prev[self.prev.len() - 1 - k],
                &self.curr[self.curr.len() - 1 - k],
            );
            if a.hash != b.hash {
                break;
            }
            match b.kind {
                RecKind::Pop => rc_dep += 1,
                RecKind::Push(_) => {
                    rc_dep -= 1;
                    if rc_dep < 0 {
                        break;
                    }
                }
                RecKind::PopLayer => rl_dep += 1,
                RecKind::PushLayer(_) => {
                    rl_dep -= 1;
                    if rl_dep < 0 {
                        break;
                    }
                }
                _ => {}
            }
            if rc_dep == 0 && rl_dep == 0 {
                suffix = k + 1;
            }
        }
        let (prev_end, curr_end) = (self.prev.len() - suffix, self.curr.len() - suffix);
        let p_slice = &self.prev[prefix..prev_end];
        let c_slice = &self.curr[prefix..curr_end];
        self.anchors.clear();
        for (ci, c) in c_slice.iter().enumerate() {
            self.anchors
                .entry(c.hash)
                .and_modify(|slot| *slot = u32::MAX)
                .or_insert(ci as u32);
        }
        self.curr_group_anchors.clear();
        for (idx, cg) in self.curr_groups.iter().enumerate() {
            if cg.balanced
                && cg.hash != 0
                && cg.start >= prefix
                && cg.start.saturating_add(cg.len) <= curr_end
            {
                self.curr_group_anchors
                    .entry(cg.hash)
                    .and_modify(|slot| *slot = usize::MAX)
                    .or_insert(idx);
            }
        }
        self.p_clips.clear();
        self.c_clips.clear();
        self.p_layers.clear();
        self.c_layers.clear();
        let p_clips = &mut self.p_clips;
        let c_clips = &mut self.c_clips;
        let p_layers = &mut self.p_layers;
        let c_layers = &mut self.c_layers;
        let (mut p_blend, mut c_blend) =
            (morf_gpu::BlendMode::SrcOver, morf_gpu::BlendMode::SrcOver);
        let step_stacks = |c: &CmdRec,
                           clips: &mut Vec<(Rect, u64)>,
                           layers: &mut Vec<(Rect, u64)>,
                           blend: &mut morf_gpu::BlendMode| {
            match c.kind {
                RecKind::Push(sr) => {
                    let next = clips.last().map_or(sr, |&(p, _)| intersect_core(p, sr));
                    clips.push((next, c.hash));
                }
                RecKind::Pop => {
                    clips.pop();
                }
                RecKind::PushLayer(lr) => {
                    let next = layers.last().map_or(lr, |&(p, _)| union_rect(p, lr));
                    layers.push((next, c.hash));
                }
                RecKind::PopLayer => {
                    layers.pop();
                }
                RecKind::Blend(m) => *blend = m,
                _ => {}
            }
        };
        let consume_unmatched = |c: &CmdRec,
                                 clips: &mut Vec<(Rect, u64)>,
                                 layers: &mut Vec<(Rect, u64)>,
                                 grid: &mut TileGrid|
         -> Option<()> {
            match c.kind {
                RecKind::Push(sr) => {
                    let next = clips.last().map_or(sr, |&(p, _)| intersect_core(p, sr));
                    clips.push((next, c.hash));
                }
                RecKind::Pop => {
                    clips.pop();
                }
                RecKind::PushLayer(lr) => {
                    let clip = clips.last().map_or(vp, |&(p, _)| p);
                    let r = intersect_core(lr, clip);
                    if r.w > 0.0 && r.h > 0.0 {
                        let px = to_px_rect(r, vw, vh);
                        if px[2] > 0 && px[3] > 0 {
                            grid.mark_rect(px);
                        }
                    }
                    let next = layers.last().map_or(lr, |&(p, _)| union_rect(p, lr));
                    layers.push((next, c.hash));
                }
                RecKind::PopLayer => {
                    layers.pop();
                }
                _ => {
                    let clip = clips.last().map_or(vp, |&(p, _)| p);
                    let r = if !layers.is_empty() {
                        intersect_core(layers[0].0, clip)
                    } else {
                        intersect_core(
                            c.bounds.or_else(|| {
                                (!clips.is_empty() && c.kind == RecKind::Text).then_some(clip)
                            })?,
                            clip,
                        )
                    };
                    if r.w > 0.0 && r.h > 0.0 {
                        let px = to_px_rect(r, vw, vh);
                        if px[2] > 0 && px[3] > 0 {
                            grid.mark_rect(px);
                        }
                    }
                }
            }
            Some(())
        };
        let (mut pi, mut ci) = (0usize, 0usize);
        let mut pg_cursor = self.prev_groups.partition_point(|g| g.start < prefix);
        while pi < p_slice.len() || ci < c_slice.len() {
            while pg_cursor < self.prev_groups.len()
                && self.prev_groups[pg_cursor].start < prefix + pi
            {
                pg_cursor += 1;
            }
            // O(1) balanced GroupSpan skip when both cursors sit at identical matched groups.
            if p_clips == c_clips
                && p_layers == c_layers
                && p_blend == morf_gpu::BlendMode::SrcOver
                && c_blend == morf_gpu::BlendMode::SrcOver
                && let Some(&pg) = self.prev_groups.get(pg_cursor)
                && pg.balanced
                && pg.hash != 0
                && pg.start == prefix + pi
                && pi + pg.len <= p_slice.len()
                && let Some(&cg_idx) = self.curr_group_anchors.get(&pg.hash)
                && cg_idx != usize::MAX
            {
                let cg = self.curr_groups[cg_idx];
                if cg.start == prefix + ci
                    && cg.len == pg.len
                    && cg.bounds_bits == pg.bounds_bits
                    && ci + cg.len <= c_slice.len()
                {
                    pi += pg.len;
                    ci += cg.len;
                    pg_cursor += 1;
                    continue;
                }
            }
            if pi < p_slice.len()
                && ci < c_slice.len()
                && p_slice[pi].hash == c_slice[ci].hash
                && p_clips == c_clips
                && p_layers == c_layers
                && p_blend == c_blend
            {
                step_stacks(&p_slice[pi], p_clips, p_layers, &mut p_blend);
                step_stacks(&c_slice[ci], c_clips, c_layers, &mut c_blend);
                pi += 1;
                ci += 1;
                continue;
            }
            let mut best: Option<(usize, usize)> = None;
            let mut best_cost = usize::MAX;
            const MAX_ANCHOR_SCAN: usize = 256;
            let scan_end = p_slice.len().min(pi.saturating_add(MAX_ANCHOR_SCAN));
            let mut p = pi;
            while p < scan_end && (p - pi) < best_cost {
                if let Some(&ca_u32) = self.anchors.get(&p_slice[p].hash)
                    && ca_u32 != u32::MAX
                {
                    let ca = ca_u32 as usize;
                    if ca >= ci && (p > pi || ca > ci) {
                        let cost = (p - pi) + (ca - ci);
                        if cost < best_cost {
                            best_cost = cost;
                            best = Some((p, ca));
                        }
                    }
                }
                p += 1;
            }
            // Group-aligned anchor synchronization: bridges >256-command insertions/deletions
            // without linear tail blowup by scanning O(groups) instead of O(commands).
            const MAX_GROUP_ANCHOR_SCAN: usize = 256;
            let g_end = self
                .prev_groups
                .len()
                .min(pg_cursor.saturating_add(MAX_GROUP_ANCHOR_SCAN));
            for pg in &self.prev_groups[pg_cursor..g_end] {
                if !pg.balanced
                    || pg.hash == 0
                    || pg.start < prefix + pi
                    || pg.start.saturating_add(pg.len) > prev_end
                {
                    continue;
                }
                let pa = pg.start - prefix;
                if pa - pi >= best_cost {
                    break;
                }
                if let Some(&cg_idx) = self.curr_group_anchors.get(&pg.hash)
                    && cg_idx != usize::MAX
                {
                    let cg = self.curr_groups[cg_idx];
                    if cg.len == pg.len
                        && cg.bounds_bits == pg.bounds_bits
                        && cg.start >= prefix + ci
                    {
                        let ca = cg.start - prefix;
                        if pa > pi || ca > ci {
                            let cost = (pa - pi) + (ca - ci);
                            if cost < best_cost {
                                best_cost = cost;
                                best = Some((pa, ca));
                            }
                        }
                    }
                }
            }
            if let Some((pa, ca)) = best {
                while pi < pa {
                    consume_unmatched(&p_slice[pi], p_clips, p_layers, grid)?;
                    pi += 1;
                }
                while ci < ca {
                    consume_unmatched(&c_slice[ci], c_clips, c_layers, grid)?;
                    ci += 1;
                }
            } else if pi < p_slice.len()
                && ci < c_slice.len()
                && p_slice[pi].hash == c_slice[ci].hash
            {
                consume_unmatched(&p_slice[pi], p_clips, p_layers, grid)?;
                consume_unmatched(&c_slice[ci], c_clips, c_layers, grid)?;
                pi += 1;
                ci += 1;
            } else {
                while pi < p_slice.len() {
                    consume_unmatched(&p_slice[pi], p_clips, p_layers, grid)?;
                    pi += 1;
                }
                while ci < c_slice.len() {
                    consume_unmatched(&c_slice[ci], c_clips, c_layers, grid)?;
                    ci += 1;
                }
            }
        }
        if p_blend != c_blend {
            return None;
        }
        self.expand_blur_damage(grid, vw, vh).then_some(prefix)
    }

    fn tile_damage(&mut self, grid: &mut TileGrid, vw: u32, vh: u32) -> Option<usize> {
        if self.prev.is_empty() || self.curr.is_empty() {
            return None;
        }
        if self.prev.len() != self.curr.len() {
            return self.tile_damage_aligned(grid, vw, vh);
        }
        grid.clear();
        self.clips.clear();
        self.layers.clear();
        let vp = px_to_rect([0, 0, vw, vh]);
        let (mut first_diff, mut safe_prefix, mut blend) =
            (None, 0usize, morf_gpu::BlendMode::SrcOver);
        let mut mark = |r: Rect| {
            if r.w > 0.0 && r.h > 0.0 {
                let px = to_px_rect(r, vw, vh);
                if px[2] > 0 && px[3] > 0 {
                    grid.mark_rect(px);
                }
            }
        };
        #[cfg(test)]
        {
            self.skipped_records = 0;
        }
        let mut shifted = false;
        let mut span_idx = 0usize;
        let mut i = 0usize;
        let n = self.curr.len();
        while i < n {
            // O(1) span skip for stack-balanced `FromPrev` ranges copied verbatim at identical offsets.
            while self
                .unchanged_spans
                .get(span_idx)
                .is_some_and(|&(s_start, _)| s_start < i)
            {
                span_idx += 1;
            }
            if let Some(&(s_start, s_end)) = self.unchanged_spans.get(span_idx)
                && i == s_start
                && blend == morf_gpu::BlendMode::SrcOver
            {
                if first_diff.is_none() && self.clips.is_empty() && self.layers.is_empty() {
                    safe_prefix = i;
                }
                #[cfg(test)]
                {
                    self.skipped_records += s_end - s_start;
                }
                i = s_end;
                span_idx += 1;
                continue;
            }
            let a = &self.prev[i];
            let b = &self.curr[i];
            if first_diff.is_none() {
                if self.clips.is_empty()
                    && self.layers.is_empty()
                    && blend == morf_gpu::BlendMode::SrcOver
                {
                    safe_prefix = i;
                }
                if a.hash != b.hash {
                    first_diff = Some(i);
                }
            }
            if a.hash != b.hash {
                let clip = self.clips.last().copied().unwrap_or(vp);
                if !self.layers.is_empty() {
                    mark(intersect_core(self.layers[0], clip));
                } else if let (RecKind::Rect(ka, ra, [e, c], stroked), RecKind::Rect(kb, rb, _, _)) =
                    (a.kind, b.kind)
                    && ka == kb
                    && (!stroked || (ra.x == rb.x && ra.y == rb.y))
                {
                    let corners = |r: Rect| {
                        [
                            (r.x, r.y),
                            (r.x + r.w - c, r.y),
                            (r.x, r.y + r.h - c),
                            (r.x + r.w - c, r.y + r.h - c),
                        ]
                        .map(|(x, y)| Rect { x, y, w: c, h: c })
                    };
                    let moved = corners(ra)
                        .into_iter()
                        .zip(corners(rb))
                        .filter(|(p, q)| p != q)
                        .flat_map(|(p, q)| [p, q]);
                    for d in rect_minus(ra, rb).chain(rect_minus(rb, ra)).chain(moved) {
                        mark(intersect_core(
                            Rect {
                                x: d.x - e,
                                y: d.y - e,
                                w: d.w + 2.0 * e,
                                h: d.h + 2.0 * e,
                            },
                            clip,
                        ));
                    }
                } else if let (RecKind::Push(ra), RecKind::Push(rb)) = (a.kind, b.kind) {
                    mark(intersect_core(ra, clip));
                    mark(intersect_core(rb, clip));
                } else {
                    for c in [a, b] {
                        let Some(bnds) = c.bounds.or_else(|| {
                            (!self.clips.is_empty() && c.kind == RecKind::Text).then_some(clip)
                        }) else {
                            shifted = true;
                            break;
                        };
                        mark(intersect_core(bnds, clip));
                    }
                    if shifted {
                        break;
                    }
                }
            }
            match b.kind {
                RecKind::Push(sr) => self.clips.push(
                    self.clips
                        .last()
                        .copied()
                        .map_or(sr, |c| intersect_core(c, sr)),
                ),
                RecKind::Pop => {
                    self.clips.pop();
                }
                RecKind::PushLayer(lr) => self.layers.push(
                    self.layers
                        .last()
                        .copied()
                        .map_or(lr, |p| union_rect(p, lr)),
                ),
                RecKind::PopLayer => {
                    self.layers.pop();
                }
                RecKind::Blend(m) => blend = m,
                _ => {}
            }
            i += 1;
        }
        if shifted || grid.dirty_ratio() >= 0.75 {
            return self.tile_damage_aligned(grid, vw, vh);
        }
        self.expand_blur_damage(grid, vw, vh).then_some(safe_prefix)
    }
}

#[inline]
fn norm_scale(s: f32) -> f32 {
    if s.is_finite() && s > 0.0 { s } else { 1.0 }
}
#[inline]
fn scale_arr(r: Rect, s: f32) -> [f32; 4] {
    [r.x * s, r.y * s, r.w * s, r.h * s]
}
#[inline]
fn px_to_rect(px: [u32; 4]) -> Rect {
    Rect {
        x: px[0] as f32,
        y: px[1] as f32,
        w: px[2] as f32,
        h: px[3] as f32,
    }
}
#[inline]
fn to_geo(r: Rect) -> morf_geometry::Rect {
    morf_geometry::Rect {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}
#[inline]
fn to_px_rect(r: Rect, vw: u32, vh: u32) -> [u32; 4] {
    let (x0, y0, x1, y1) = (
        (r.x.floor().max(0.0) as u32).min(vw),
        (r.y.floor().max(0.0) as u32).min(vh),
        ((r.x + r.w).ceil().max(0.0) as u32).min(vw),
        ((r.y + r.h).ceil().max(0.0) as u32).min(vh),
    );
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}
/// `a` minus `b`, as up to four rects (above, below, left, right of `b`'s rows); empty ones are dropped.
fn rect_minus(a: Rect, b: Rect) -> impl Iterator<Item = Rect> {
    let (ax1, ay1, bx1, by1) = (a.x + a.w, a.y + a.h, b.x + b.w, b.y + b.h);
    let (my0, my1) = (a.y.max(b.y), ay1.min(by1));
    [
        Rect {
            x: a.x,
            y: a.y,
            w: a.w,
            h: b.y - a.y,
        },
        Rect {
            x: a.x,
            y: by1,
            w: a.w,
            h: ay1 - by1,
        },
        Rect {
            x: a.x,
            y: my0,
            w: b.x - a.x,
            h: my1 - my0,
        },
        Rect {
            x: bx1,
            y: my0,
            w: ax1 - bx1,
            h: my1 - my0,
        },
    ]
    .into_iter()
    .map(move |r| intersect_core(r, a))
    .filter(|r| r.w > 0.0 && r.h > 0.0)
}
#[inline]
pub(crate) fn to_core(r: morf_geometry::Rect) -> Rect {
    Rect {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}
#[inline]
pub(crate) fn intersect_core(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    Rect {
        x: x0,
        y: y0,
        w: ((a.x + a.w).min(b.x + b.w) - x0).max(0.0),
        h: ((a.y + a.h).min(b.y + b.h) - y0).max(0.0),
    }
}
#[inline]
fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y
}
#[inline]
fn union_rect(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x: x0,
        y: y0,
        w: (a.x + a.w).max(b.x + b.w) - x0,
        h: (a.y + a.h).max(b.y + b.h) - y0,
    }
}
#[inline]
fn intersect_rect(a: morf_geometry::Rect, b: morf_geometry::Rect) -> morf_geometry::Rect {
    to_geo(intersect_core(to_core(a), to_core(b)))
}

fn draw_fallback_text(
    fb: &mut LinearFramebuffer,
    rect: Rect,
    text: &str,
    size_px: f32,
    color_linear: [f32; 4],
    clip: Option<morf_geometry::Rect>,
) {
    let fm = FallbackLineMetrics::for_line(rect.y, size_px);
    let mut buf = vec![0u8; (fm.gw * fm.gh) as usize];
    if let Some(c) = clip
        && ((fm.dst_y + fm.gh as i32) as f32 <= c.y || (fm.dst_y as f32) >= c.y + c.h)
    {
        return;
    }
    for (i, ch) in text.chars().enumerate() {
        let gx = rect.x + i as f32 * fm.adv;
        if let Some(c) = clip
            && (gx + fm.adv < c.x || gx > c.x + c.w)
        {
            continue;
        }
        let bits = fallback_glyph_bits(ch);
        if bits == 0 {
            continue;
        }
        for py in 0..fm.gh {
            let row = (py * 7) / fm.gh;
            for px in 0..fm.gw {
                buf[(py * fm.gw + px) as usize] =
                    if (bits >> ((6 - row) * 5 + (4 - (px * 5) / fm.gw))) & 1 != 0 {
                        255
                    } else {
                        0
                    };
            }
        }
        fb.composite_glyph_bitmap_clipped(
            gx.round() as i32,
            fm.dst_y,
            fm.gw,
            fm.gh,
            &buf,
            color_linear,
            clip,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf_geometry::vector::{Path, PathCmd};

    /// The diff misses a changed command only if its hash collides: equally long inputs that differ in any one
    /// word, and byte strings that differ only in length (a trailing zero), must hash differently.
    #[test]
    fn a_changed_command_always_changes_its_hash() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..2_000 {
            let mut path = Path::new();
            path.move_to(morf_geometry::Point { x: 1.0, y: 2.0 });
            let n = 1 + next() % 40;
            for _ in 0..n {
                path.line_to(morf_geometry::Point {
                    x: (next() % 1000) as f32 * 0.5,
                    y: (next() % 1000) as f32 * 0.25,
                });
            }
            let draw = |p: Path| PaintCmd::Draw(Draw::fill(p, Paint::Solid([0.2, 0.4, 0.6, 1.0])));
            let mut moved = path.clone();
            let k = 1 + (next() % n) as usize;
            if let PathCmd::LineTo(p) = &mut moved.cmds[k] {
                if next() % 2 == 0 {
                    p.x += 0.5;
                } else {
                    p.y += 0.25;
                }
            }
            assert_ne!(
                hash_cmd(&draw(path)),
                hash_cmd(&draw(moved)),
                "round {round}: point {k} moved"
            );
            let text: Vec<u8> = (0..next() % 24).map(|_| (next() % 255 + 1) as u8).collect();
            let (mut a, mut b) = (Mix64::new(), Mix64::new());
            a.bytes(&text);
            b.bytes(&[text.as_slice(), &[0]].concat());
            assert_ne!(
                a.finish(),
                b.finish(),
                "round {round}: {} bytes and a trailing zero",
                text.len()
            );
        }
    }

    #[test]
    fn unchanged_from_prev_span_skips_in_o1_with_identical_damage() {
        let solid = |x: f32, y: f32, r: f32| PaintCmd::Quad {
            rect: Rect {
                x,
                y,
                w: 40.0,
                h: 40.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([r, 0.2, 0.3, 1.0])),
            stroke: None,
        };
        let make_scene = |dyn_red: f32, keyed: Vec<KeyedSpan>| ResolvedScene {
            commands: vec![
                // Span A (indices 0..4): balanced clip + 2 rects
                PaintCmd::PushClip(Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 200.0,
                    h: 200.0,
                }),
                solid(10.0, 10.0, 0.1),
                solid(60.0, 10.0, 0.2),
                PaintCmd::PopClip,
                // Span B (index 4): dynamic rect
                solid(300.0, 300.0, dyn_red),
                // Span C (indices 5..7): 2 static rects after the diff
                solid(10.0, 120.0, 0.4),
                solid(60.0, 120.0, 0.5),
            ],
            node_count: 7,
            keyed,
            groups: Vec::new(),
        };
        let id_a = KeyedSpan::fresh_drawing();
        let id_c = KeyedSpan::fresh_drawing();
        let keyed_spans = vec![
            KeyedSpan {
                drawing: id_a,
                start: 0,
                len: 4,
            },
            KeyedSpan {
                drawing: id_c,
                start: 5,
                len: 2,
            },
        ];

        let clear = [0.0, 0.0, 0.0, 1.0];
        let (mut fast, mut plain) = (DiffScratch::default(), DiffScratch::default());
        let (mut grid_fast, mut grid_plain) = (TileGrid::new(512, 512), TileGrid::new(512, 512));

        // Frame 1: establish baseline
        fast.record(&make_scene(0.1, keyed_spans.clone()), 1.0, 512, 512, clear);
        fast.commit();
        plain.record(&make_scene(0.1, Vec::new()), 1.0, 512, 512, clear);
        plain.commit();

        // Frame 2: only command 4 changes; spans A (4 cmds) and C (2 cmds) are unchanged FromPrev
        let h_fast = fast.record(&make_scene(0.9, keyed_spans), 1.0, 512, 512, clear);
        let h_plain = plain.record(&make_scene(0.9, Vec::new()), 1.0, 512, 512, clear);
        assert_eq!(h_fast, h_plain);
        assert_eq!(fast.unchanged_spans, vec![(0, 4), (5, 7)]);

        let p_fast = fast.tile_damage(&mut grid_fast, 512, 512);
        let p_plain = plain.tile_damage(&mut grid_plain, 512, 512);
        assert_eq!(p_fast, p_plain);
        assert_eq!(grid_fast, grid_plain);
        assert_eq!(fast.skipped_records, 6);
    }

    #[test]
    fn unbalanced_keyed_span_is_not_skipped_in_tile_damage() {
        let solid = |x: f32, r: f32| PaintCmd::Quad {
            rect: Rect {
                x,
                y: 10.0,
                w: 30.0,
                h: 30.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([r, 0.2, 0.3, 1.0])),
            stroke: None,
        };
        let id_unbal = KeyedSpan::fresh_drawing();
        let make_scene = |dyn_red: f32| ResolvedScene {
            commands: vec![
                // Unbalanced keyed span: pushes a clip without popping it inside the span.
                PaintCmd::PushClip(Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 100.0,
                    h: 100.0,
                }),
                solid(10.0, 0.1),
                // Dynamic command inside that clip, followed by PopClip.
                solid(50.0, dyn_red),
                PaintCmd::PopClip,
            ],
            node_count: 4,
            keyed: vec![KeyedSpan {
                drawing: id_unbal,
                start: 0,
                len: 2,
            }],
            groups: Vec::new(),
        };
        let clear = [0.0, 0.0, 0.0, 1.0];
        let mut diff = DiffScratch::default();
        let mut grid = TileGrid::new(256, 256);
        diff.record(&make_scene(0.1), 1.0, 256, 256, clear);
        diff.commit();
        diff.record(&make_scene(0.9), 1.0, 256, 256, clear);
        assert!(diff.unchanged_spans.is_empty());
        let prefix = diff.tile_damage(&mut grid, 256, 256);
        assert_eq!(prefix, Some(0));
        assert_eq!(diff.skipped_records, 0);
    }

    #[test]
    fn p5_live_resize_20_steps_reuses_capacity_and_trims_oversized() {
        let make_scene = |w: u32, h: u32, r: f32| ResolvedScene {
            commands: vec![PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: w as f32,
                    h: h as f32,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([r, 0.35, 0.65, 1.0])),
                stroke: None,
            }],
            node_count: 1,
            keyed: Vec::new(),
            groups: Vec::new(),
        };

        // 20 live resize steps within a bounded envelope (peak 1200×800 -> 15.36 MiB fb, 3.84 MiB pixmap).
        // Step 0 jumps to peak so steps 1..20 exercise shrink/grow/return reuse inside the envelope.
        let steps: [(u32, u32); 20] = [
            (1200, 800),
            (1120, 740),
            (960, 640),
            (800, 520),
            (640, 420),
            (480, 320),
            (400, 300),
            (520, 360),
            (680, 460),
            (840, 560),
            (1000, 680),
            (1160, 780),
            (1200, 800),
            (900, 600),
            (720, 480),
            (560, 380),
            (760, 500),
            (980, 660),
            (1100, 720),
            (800, 500),
        ];

        let mut ren = SoftwareRenderer::new(steps[0].0, steps[0].1);
        let mut pm = Pixmap::new(0, 0);

        pm.resize_in_place(steps[0].0, steps[0].1);
        ren.render_scene(&make_scene(steps[0].0, steps[0].1, 0.25), &mut pm);
        let peak_pm_ptr = pm.data().as_ptr();
        let peak_pm_cap = pm.capacity_bytes();
        let peak_fb_ptr = ren.fb.pixels.as_ptr();
        let peak_fb_cap = ren.cpu_buffer_capacity_bytes();
        assert!(peak_pm_cap >= (1200 * 800 * 4));
        assert!(peak_fb_cap >= (1200 * 800 * 16));

        let mut pm_reallocs = 0usize;
        let mut fb_reallocs = 0usize;
        for (idx, &(w, h)) in steps.iter().enumerate().skip(1) {
            ren.resize(w, h);
            pm.resize_in_place(w, h);
            let scene = make_scene(w, h, 0.2 + (idx as f32) * 0.03);
            ren.render_scene(&scene, &mut pm);
            assert_eq!((pm.width(), pm.height()), (w, h));
            assert_eq!(pm.data().len(), (w as usize) * (h as usize) * 4);
            if pm.data().as_ptr() != peak_pm_ptr || pm.capacity_bytes() != peak_pm_cap {
                pm_reallocs += 1;
            }
            if ren.fb.pixels.as_ptr() != peak_fb_ptr
                || ren.cpu_buffer_capacity_bytes() != peak_fb_cap
            {
                fb_reallocs += 1;
            }
        }
        assert_eq!(
            pm_reallocs, 0,
            "Pixmap must reuse capacity with zero reallocations across all 19 post-peak steps"
        );
        assert_eq!(
            fb_reallocs, 0,
            "LinearFramebuffer must reuse capacity with zero reallocations across all 19 post-peak steps"
        );

        // Verify pixel output on the final step matches a fresh oracle identically.
        let (fw, fh) = *steps.last().expect("steps non-empty");
        let final_scene = make_scene(fw, fh, 0.2 + ((steps.len() - 1) as f32) * 0.03);
        let mut oracle_pm = Pixmap::new(fw, fh);
        let mut oracle_ren = SoftwareRenderer::new(fw, fh);
        oracle_ren.render_scene(&final_scene, &mut oracle_pm);
        assert_eq!(
            pm.data(),
            oracle_pm.data(),
            "reused CPU framebuffer output must match fresh oracle pixel-for-pixel"
        );

        // Upper-cap trim check: grow past MAX_RETAINED_BYTES (2400×1400 -> 53.76 MiB fb), then
        // shrink to 640×400 (4.10 MiB, <0.5× cap) and verify oversized capacity is trimmed back.
        ren.resize(2400, 1400);
        pm.resize_in_place(2400, 1400);
        ren.render_scene(&make_scene(2400, 1400, 0.4), &mut pm);
        assert!(
            ren.cpu_buffer_capacity_bytes() > LinearFramebuffer::MAX_RETAINED_BYTES,
            "oversized render must exceed 32 MiB cap"
        );
        ren.resize(640, 400);
        pm.resize_in_place(640, 400);
        ren.render_scene(&make_scene(640, 400, 0.6), &mut pm);
        assert!(
            ren.cpu_buffer_capacity_bytes() < 16 * 1024 * 1024,
            "shrinking from >32 MiB to <0.5× needed must trim retained LinearFramebuffer capacity (got {} bytes)",
            ren.cpu_buffer_capacity_bytes()
        );
        assert_eq!((pm.width(), pm.height()), (640, 400));
    }
}
