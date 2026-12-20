//! Typed `objc2-metal` backend (`MetalFfiExecutor` and macOS `MetalDevice`).

#[cfg(all(target_os = "macos", feature = "scene3d"))]
use crate::scene3d;
use crate::{POST_MSL_SRC, QUAD_MSL_SRC, STROKE_MSL_SRC};
#[cfg(target_os = "macos")]
use crate::{compute, effects};
#[cfg(target_os = "macos")]
use morf_hal_core::atlas::{AtlasFormat, AtlasTextureId};
use morf_hal_core::atlas::{AtlasTextureDesc, AtlasUploadDesc};
#[cfg(target_os = "macos")]
use morf_hal_core::compute::{
    ComputeBufferDesc, ComputeBufferId, ComputeCapability, ComputeOp, ComputePipelineDesc,
    ComputePipelineId,
};
#[cfg(target_os = "macos")]
use morf_hal_core::effects::{GpuFrameEffects, GpuLayer};
#[cfg(target_os = "macos")]
use morf_hal_core::ffi::{
    DispatchStats, GpuShader, NativeSurface, PresentAges, PresentConfig, dispatch_stream,
    f16_to_f32,
};
use morf_hal_core::ffi::{
    DrawCall, FfiError, FfiExecutor, PipelineId, RenderPassDesc, ScissorRect, SurfaceId,
    copy_staging, stage_atlas_rows, validate_pass_dims,
};
#[cfg(target_os = "macos")]
use morf_hal_core::ffi::{LayerOrigin, validate_stroke_window};
#[cfg(all(target_os = "macos", feature = "scene3d"))]
use morf_hal_core::scene3d::{
    MeshBufferDesc, MeshBufferId, Scene3dBufferUpload, Scene3dCapability, Scene3dExecutor,
    Scene3dPass, Scene3dPipelineDesc, Scene3dPipelineId, Scene3dReceipt, Scene3dTargetDesc,
    Scene3dTargetId,
};
#[cfg(target_os = "macos")]
use morf_hal_core::{
    AdapterFilter, AdapterInfo, CommandStream, DeviceType, FallbackReason, GpuCommand,
    HardwareSelection,
};
use morf_hal_core::{BackdropBarrier, BlendMode, StrokeDraw};

use core::ffi::{CStr, c_void};
use core::sync::atomic::{AtomicU64, Ordering};
use std::path::PathBuf;
#[cfg(any(target_os = "macos", test))]
use std::sync::Arc;
use std::sync::Mutex;

/// macOS `<dlfcn.h>` `RTLD_NOW` flag (`0x2`).
pub const DARWIN_RTLD_NOW: core::ffi::c_int = 0x2;
/// macOS `<dlfcn.h>` `RTLD_LOCAL` flag (`0x4`); omitting it on macOS defaults to `RTLD_GLOBAL`.
pub const DARWIN_RTLD_LOCAL: core::ffi::c_int = 0x4;
/// Combined `dlopen` flags for macOS framework loads (`RTLD_NOW | RTLD_LOCAL`).
pub const DARWIN_DLOPEN_FLAGS: core::ffi::c_int = DARWIN_RTLD_NOW | DARWIN_RTLD_LOCAL;

/// Presentation mode for `CAMetalLayer`: asynchronous 3-frame pipelining at steady state, or
/// synchronous `CoreAnimation` transaction presentation (`presentsWithTransaction = YES`) during live resize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalPresentMode {
    /// Steady-state asynchronous presentation (`[cb presentDrawable:drawable]; [cb commit];`).
    Async,
    /// Synchronous resize presentation (`[cb commit]; [cb waitUntilScheduled]; [drawable present];`).
    Transaction,
}

/// Resolves whether the current frame should present synchronously with `CoreAnimation` transactions.
#[inline]
#[must_use]
pub const fn resolve_present_mode(
    extent_changed: bool,
    live_resize: bool,
    view_in_live_resize: bool,
) -> MetalPresentMode {
    if extent_changed || live_resize || view_in_live_resize {
        MetalPresentMode::Transaction
    } else {
        MetalPresentMode::Async
    }
}

pub use morf_hal_core::SharedDeviceRegistry;

pub type Id = *mut c_void;
pub type Sel = *mut c_void;
pub const MTL_PRIMITIVE_TYPE_TRIANGLE: usize = 3;
/// Number of frames kept in flight simultaneously (1:1 with `TripleRingBuffer`).
pub const FRAMES_IN_FLIGHT: usize = 3;
/// Per-slot atlas staging capacity in bytes (disjoint slice per [`FRAMES_IN_FLIGHT`] slot).
pub const ATLAS_STAGING_BYTES: usize = 20 << 20;
const RING_ALIGN: usize = 256;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MTLScissorRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MTLOrigin {
    pub x: usize,
    pub y: usize,
    pub z: usize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MTLSize {
    pub width: usize,
    pub height: usize,
    pub depth: usize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MTLRegion {
    pub origin: MTLOrigin,
    pub size: MTLSize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MTLViewport {
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
    pub znear: f64,
    pub zfar: f64,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MTLClearColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}

static CACHE_DIR_OVERRIDE: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);
static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static NEXT_THREAD_TAG: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static THREAD_TAG: u64 = NEXT_THREAD_TAG.fetch_add(1, Ordering::Relaxed);
}

/// Generates a process-, thread-, and sequence-unique sibling temp file path `<name>.tmp.<pid>.<tid>.<seq>`
/// so concurrent plugin instances saving `MTLBinaryArchive` in one host process never race on atomic rename.
#[must_use]
pub fn unique_cache_tmp_path(path: &std::path::Path) -> PathBuf {
    let pid = std::process::id();
    let tid = THREAD_TAG.with(|&id| id);
    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = path
        .file_name()
        .map(std::ffi::OsString::from)
        .unwrap_or_else(|| std::ffi::OsString::from("metal-pso"));
    name.push(format!(".tmp.{pid}.{tid}.{seq}"));
    path.with_file_name(name)
}

/// Overrides the on-disk directory used for `MTLBinaryArchive` persistence without mutating process env vars.
/// `Some(Some(dir))` uses `dir`, `Some(None)` disables disk persistence, and `None` restores default lookup.
pub fn set_pipeline_cache_dir(dir: Option<Option<PathBuf>>) {
    if let Ok(mut slot) = CACHE_DIR_OVERRIDE.lock() {
        *slot = dir;
    }
}

/// FNV-1a 64-bit fingerprint over the built-in MSL shader sources so edits invalidate stale binary archives.
#[must_use]
pub const fn builtin_shader_fingerprint() -> u64 {
    const fn mix(mut h: u64, bytes: &[u8]) -> u64 {
        let mut i = 0;
        while i < bytes.len() {
            h ^= bytes[i] as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
            i += 1;
        }
        h ^ 0xff
    }
    let h = mix(0xcbf2_9ce4_8422_2325, QUAD_MSL_SRC.as_bytes());
    let h = mix(h, POST_MSL_SRC.as_bytes());
    mix(h, STROKE_MSL_SRC.as_bytes())
}

/// Resolves the on-disk `MTLBinaryArchive` path keyed by GPU `registry_id` and `shader_fingerprint`.
/// `MORF_PIPELINE_CACHE_DIR=""` disables disk persistence; setting it overrides the cache directory.
#[must_use]
pub fn pipeline_cache_path(registry_id: u64, shader_fingerprint: u64) -> Option<PathBuf> {
    let dir = if let Ok(slot) = CACHE_DIR_OVERRIDE.lock()
        && let Some(over) = slot.as_ref()
    {
        over.clone()?
    } else {
        match std::env::var_os("MORF_PIPELINE_CACHE_DIR") {
            Some(v) if v.is_empty() => return None,
            Some(v) => PathBuf::from(v),
            None => std::env::var_os("XDG_CACHE_HOME")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("morf"))
                .or_else(|| {
                    std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|v| {
                        #[cfg(target_os = "macos")]
                        {
                            PathBuf::from(v).join("Library").join("Caches").join("morf")
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            PathBuf::from(v).join(".cache").join("morf")
                        }
                    })
                })
                .unwrap_or_else(|| std::env::temp_dir().join("morf-metal-cache")),
        }
    };
    Some(dir.join(format!(
        "metal-pso-{registry_id:016x}-{shader_fingerprint:016x}.mtlarc"
    )))
}

/// Computes `(ring_capacity, total_staging_capacity)` reserving `FRAMES_IN_FLIGHT` disjoint atlas slices.
#[inline]
#[must_use]
pub const fn staging_layout(ring_len: usize) -> Option<(usize, usize)> {
    let ring = if ring_len < 64 * 1024 {
        64 * 1024
    } else {
        ring_len
    };
    let Some(ring_cap) = ring.checked_next_multiple_of(RING_ALIGN) else {
        return None;
    };
    let Some(atlas_total) = ATLAS_STAGING_BYTES.checked_mul(FRAMES_IN_FLIGHT) else {
        return None;
    };
    let Some(total) = ring_cap.checked_add(atlas_total) else {
        return None;
    };
    Some((ring_cap, total))
}

/// Byte range `[start, end)` of `slot`'s disjoint atlas staging slice inside the shared staging buffer.
#[inline]
#[must_use]
pub const fn atlas_staging_range(ring_capacity: usize, slot: usize) -> (usize, usize) {
    let start = ring_capacity + (slot % FRAMES_IN_FLIGHT) * ATLAS_STAGING_BYTES;
    (start, start + ATLAS_STAGING_BYTES)
}

/// Packs Metal `quad.metal` specialization flags: bit 0 = `LDR`, bit 1 = `HAS_CLIP`.
#[inline]
#[must_use]
pub const fn quad_spec_flags(ldr: bool, has_clip: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1)
}

/// Packs Metal `stroke.metal` specialization flags: bit 0 = `LDR`, bit 1 = `HAS_CLIP`, bit 2 = `STROKE_GRAD`.
#[inline]
#[must_use]
pub const fn stroke_spec_flags(ldr: bool, has_clip: bool, has_stroke_grad: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1) | ((has_stroke_grad as u32) << 2)
}

/// Conservative default frame specialization bits (`HAS_CLIP | STROKE_GRAD`) when `set_frame_spec` was not called.
pub const DEFAULT_FRAME_SPEC: u32 = 6;

/// Consumes a one-shot per-frame specialization override, defaulting conservatively to [`DEFAULT_FRAME_SPEC`].
#[inline]
#[must_use]
pub fn consume_frame_spec(slot: &mut Option<u32>) -> u32 {
    slot.take().unwrap_or(DEFAULT_FRAME_SPEC)
}

/// Computes union-stroke scratch extent `[width, height]` from `[x0, y0, x1, y1]` without underflow.
#[inline]
#[must_use]
pub const fn stroke_window_extent(window: [u32; 4]) -> [u32; 2] {
    [
        window[2].saturating_sub(window[0]),
        window[3].saturating_sub(window[1]),
    ]
}

/// Which shader resource slots an active Metal render pipeline declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalBindProfile {
    /// Built-in `quad.metal`: VS buf 0/2; FS buf 0/1/2/3, tex 0/1/3/5, samp 0.
    Quad,
    /// Custom `morf-shade` fill shader: adds FS tex 2/4 (`BACKDROP`/`SHADER_DATA`).
    CustomShader,
    /// Built-in `stroke.metal`: VS buf 0/1/2/3; FS buf 1/2/3, tex 2 (plus tex 1 and samp 0 iff `STROKE_GRAD`).
    Stroke {
        /// Whether the bound pipeline was specialized with `STROKE_GRAD = true`.
        grad: bool,
    },
}

impl MetalBindProfile {
    #[must_use]
    pub const fn is_stroke(self) -> bool {
        matches!(self, Self::Stroke { .. })
    }

    #[must_use]
    pub const fn fragment_texture_slots(self) -> &'static [usize] {
        match self {
            Self::Quad => &[0, 1, 3, 5],
            Self::CustomShader => &[0, 1, 2, 3, 4, 5],
            Self::Stroke { grad: true } => &[1, 2],
            Self::Stroke { grad: false } => &[2],
        }
    }

    #[must_use]
    pub const fn uses_fragment_sampler(self) -> bool {
        !matches!(self, Self::Stroke { grad: false })
    }
}

/// Per-encoder binding cache that suppresses redundant `setScissorRect`, pipeline,
/// buffer, push-constant, texture, and sampler calls within one `MTLRenderCommandEncoder`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MetalEncoderCache {
    pipe: Option<usize>,
    scissor: Option<[usize; 4]>,
    vbuf: [Option<(usize, usize)>; 4],
    fbuf: [Option<(usize, usize)>; 4],
    vbytes: Option<(usize, [u32; 8])>,
    fbytes: Option<(usize, [u32; 8])>,
    ftex: [Option<usize>; 6],
    fsamp: Option<usize>,
}

impl MetalEncoderCache {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pipe: None,
            scissor: None,
            vbuf: [None; 4],
            fbuf: [None; 4],
            vbytes: None,
            fbytes: None,
            ftex: [None; 6],
            fsamp: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn needs_pipe(&mut self, id: usize) -> bool {
        if self.pipe == Some(id) {
            false
        } else {
            self.pipe = Some(id);
            true
        }
    }

    pub fn needs_scissor(&mut self, r: [usize; 4]) -> bool {
        if self.scissor == Some(r) {
            false
        } else {
            self.scissor = Some(r);
            true
        }
    }

    pub fn needs_vbuf(&mut self, idx: usize, ptr: usize, off: usize) -> bool {
        let val = Some((ptr, off));
        if self.vbuf[idx] == val {
            false
        } else {
            self.vbuf[idx] = val;
            true
        }
    }

    pub fn needs_fbuf(&mut self, idx: usize, ptr: usize, off: usize) -> bool {
        let val = Some((ptr, off));
        if self.fbuf[idx] == val {
            false
        } else {
            self.fbuf[idx] = val;
            true
        }
    }

    pub fn needs_vbytes(&mut self, words: &[u32]) -> bool {
        if words.len() > 8 {
            return true;
        }
        let mut key = [0u32; 8];
        key[..words.len()].copy_from_slice(words);
        let val = Some((words.len(), key));
        if self.vbytes == val {
            false
        } else {
            self.vbytes = val;
            true
        }
    }

    pub fn needs_fbytes(&mut self, words: &[u32]) -> bool {
        if words.len() > 8 {
            return true;
        }
        let mut key = [0u32; 8];
        key[..words.len()].copy_from_slice(words);
        let val = Some((words.len(), key));
        if self.fbytes == val {
            false
        } else {
            self.fbytes = val;
            true
        }
    }

    pub fn needs_ftex(&mut self, idx: usize, ptr: usize) -> bool {
        let val = Some(ptr);
        if self.ftex[idx] == val {
            false
        } else {
            self.ftex[idx] = val;
            true
        }
    }

    pub fn needs_fsamp(&mut self, ptr: usize) -> bool {
        let val = Some(ptr);
        if self.fsamp == val {
            false
        } else {
            self.fsamp = val;
            true
        }
    }
}

/// Clamps partial-damage tiles to `viewport`, dropping empty rects; returns the count written to `out`.
pub fn clamp_damage_tiles(
    tiles: &[[u32; 4]],
    viewport: [u32; 2],
    out: &mut [[u32; 4]; 16],
) -> usize {
    let mut n = 0usize;
    for &[x, y, rw, rh] in tiles {
        let w = rw.min(viewport[0].saturating_sub(x));
        let h = rh.min(viewport[1].saturating_sub(y));
        if w == 0 || h == 0 {
            continue;
        }
        out[n] = [x, y, w, h];
        n += 1;
        if n == out.len() {
            break;
        }
    }
    n
}

/// Computes `post.metal` mode-3 UV scale `a.xy` mapping `out_ext` onto `viewport` inside a `target_cap` texture.
#[inline]
#[must_use]
pub fn present_uv_scale(viewport: [u32; 2], target_cap: [u32; 2], out_ext: [u32; 2]) -> [f32; 2] {
    [
        (viewport[0] as f32 / target_cap[0].max(1) as f32) / out_ext[0].max(1) as f32,
        (viewport[1] as f32 / target_cap[1].max(1) as f32) / out_ext[1].max(1) as f32,
    ]
}

/// Maps rotating `CAMetalDrawable.texture` pointer identities to stable `PresentAges` image indices (`0..4`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DrawableTracker {
    texes: [usize; 4],
    next_evict: usize,
}

impl DrawableTracker {
    pub const fn reset(&mut self) {
        self.texes = [0; 4];
        self.next_evict = 0;
    }
    /// Returns `(image_index, evicted)` for `tex_addr`; `evicted` signals that the caller must invalidate ages.
    pub fn slot_for(&mut self, tex_addr: usize) -> (usize, bool) {
        if let Some(idx) = self.texes.iter().position(|&t| t == tex_addr) {
            return (idx, false);
        }
        if let Some(idx) = self.texes.iter().position(|&t| t == 0) {
            self.texes[idx] = tex_addr;
            return (idx, false);
        }
        let idx = self.next_evict % self.texes.len();
        self.next_evict = (idx + 1) % self.texes.len();
        self.texes[idx] = tex_addr;
        (idx, true)
    }
}

#[inline]
pub fn sel_register(name: &CStr) -> Sel {
    #[cfg(target_os = "macos")]
    {
        let sel = objc2::runtime::Sel::register(name);
        // SAFETY: `objc2::runtime::Sel` is `#[repr(transparent)]` around `NonNull<c_void>` (an ObjC `SEL`).
        unsafe { core::mem::transmute::<objc2::runtime::Sel, Sel>(sel) }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = name;
        core::ptr::null_mut()
    }
}

#[cfg(target_os = "macos")]
unsafe fn raw_proto<'a, P: ?Sized>(
    id: Id,
) -> Result<&'a objc2::runtime::ProtocolObject<P>, FfiError> {
    let ptr = core::ptr::NonNull::new(id.cast::<objc2::runtime::ProtocolObject<P>>())
        .ok_or(FfiError::Backend("null Metal receiver"))?;
    // SAFETY: caller upholds `id` is a live Objective-C object conforming to protocol `P`.
    Ok(unsafe { ptr.as_ref() })
}

/// Optional live-device resources for `MetalFfiExecutor` (target, atlas staging slice, glyph/stroke pipelines).
#[derive(Debug, Clone, Copy)]
pub struct MetalContext {
    pub target: Id,
    pub target_extent: [u32; 2],
    pub staging_buf: Id,
    pub records_buf: Id,
    pub ssbo: [(usize, usize); 2],
    pub atlas_staging_offset: usize,
    pub atlas_staging_end: usize,
    pub sampler: Id,
    pub dummy_tex: Id,
    pub tex_slots: [Id; 6],
    pub blur_scratch: Id,
    pub stroke_direct: Id,
    pub stroke_cov: Id,
}

/// Public raw-handle Metal executor implementing [`FfiExecutor`].
///
/// Live macOS rendering via [`MetalDevice`] uses the fully typed internal `MetalTypedExecutor`;
/// this type preserves the cross-platform `FfiExecutor` contract for parity tests and external callers.
#[derive(Debug)]
pub struct MetalFfiExecutor<'a> {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    encoder: Id,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    command_buffer: Id,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    drawable: Id,
    pipelines: &'a [Id],
    blend_pipes: &'a [(Option<u32>, BlendMode, Id, Id)],
    staging_ptr: *mut u8,
    staging_capacity: usize,
    atlases: &'a [(Id, AtlasTextureDesc)],
    ctx: Option<MetalContext>,
    atlas_cursor: usize,
    glyph_bake: Option<(Id, Id, u32, u32, bool)>,
    pass_extent: [u32; 2],
    scissor: MTLScissorRect,
    active_pipe: Id,
    multiply_pass2: Id,
    in_pass: bool,
    bound: bool,
}

impl<'a> MetalFfiExecutor<'a> {
    /// # Safety
    /// All `Id`s must be live Metal objects (or null, which errors), and `staging_ptr` must map
    /// `staging_capacity` writable bytes for the executor's lifetime.
    #[must_use]
    pub unsafe fn new(
        encoder: Id,
        command_buffer: Id,
        drawable: Id,
        pipelines: &'a [Id],
        staging_ptr: *mut u8,
        staging_capacity: usize,
        atlases: &'a [(Id, AtlasTextureDesc)],
    ) -> Self {
        Self {
            encoder,
            command_buffer,
            drawable,
            pipelines,
            blend_pipes: &[],
            staging_ptr,
            staging_capacity,
            atlases,
            ctx: None,
            atlas_cursor: 0,
            glyph_bake: None,
            pass_extent: [0; 2],
            scissor: MTLScissorRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            active_pipe: core::ptr::null_mut(),
            multiply_pass2: core::ptr::null_mut(),
            in_pass: false,
            bound: false,
        }
    }

    pub fn set_blend_pipes(&mut self, blend_pipes: &'a [(Option<u32>, BlendMode, Id, Id)]) {
        self.blend_pipes = blend_pipes;
    }

    /// Queues a pre-pass GPU R16F glyph-atlas bake `(atlas_tex, bake_pipe, first_prim, count, clear)` before the main pass.
    /// # Safety
    /// `atlas_tex` and `bake_pipe` must be live Metal objects outliving the command buffer.
    pub unsafe fn set_glyph_bake(&mut self, bake: (Id, Id, u32, u32, bool)) {
        self.glyph_bake = Some(bake);
    }

    /// Attaches live `MetalDevice` resources.
    /// # Safety
    /// Every `Id` in `ctx` must outlive the executor.
    pub unsafe fn set_context(&mut self, ctx: MetalContext) {
        self.atlas_cursor = ctx.atlas_staging_offset;
        self.ctx = Some(ctx);
    }
}

impl FfiExecutor for MetalFfiExecutor<'_> {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        validate_pass_dims(desc)?;
        if self.in_pass {
            return Err(FfiError::NestedRenderPass);
        }
        self.pass_extent = [desc.width, desc.height];
        self.scissor = MTLScissorRect {
            x: 0,
            y: 0,
            width: desc.width as usize,
            height: desc.height as usize,
        };
        self.in_pass = true;
        self.bound = false;
        self.multiply_pass2 = core::ptr::null_mut();
        Ok(())
    }

    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
        let pso = *self
            .pipelines
            .get(pipeline.0 as usize)
            .ok_or(FfiError::UnknownPipeline(pipeline))?;
        self.active_pipe = pso;
        self.multiply_pass2 = core::ptr::null_mut();
        self.bound = true;
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::{MTLRenderCommandEncoder, MTLRenderPipelineState};
            // SAFETY: caller upholds `self.encoder` and `pso` are live Metal objects.
            let enc = unsafe { raw_proto::<dyn MTLRenderCommandEncoder>(self.encoder)? };
            // SAFETY: as above.
            let state = unsafe { raw_proto::<dyn MTLRenderPipelineState>(pso)? };
            enc.setRenderPipelineState(state);
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = pso;
            Err(FfiError::Backend("Metal requires macOS"))
        }
    }

    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
        let [pw, ph] = self.pass_extent;
        if rect.width == 0
            || rect.height == 0
            || (pw > 0 && rect.x.checked_add(rect.width).is_none_or(|r| r > pw))
            || (ph > 0 && rect.y.checked_add(rect.height).is_none_or(|b| b > ph))
        {
            return Err(FfiError::ScissorOutOfBounds {
                rect,
                pass_w: if pw > 0 { pw } else { u32::MAX },
                pass_h: if ph > 0 { ph } else { u32::MAX },
            });
        }
        let r = MTLScissorRect {
            x: rect.x as usize,
            y: rect.y as usize,
            width: rect.width as usize,
            height: rect.height as usize,
        };
        self.scissor = r;
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::{MTLRenderCommandEncoder, MTLScissorRect as MetalScissorRect};
            // SAFETY: caller upholds `self.encoder` is a live `MTLRenderCommandEncoder`.
            let enc = unsafe { raw_proto::<dyn MTLRenderCommandEncoder>(self.encoder)? };
            enc.setScissorRect(MetalScissorRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            });
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(FfiError::Backend("Metal requires macOS"))
        }
    }

    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
        if self.ctx.is_some() && !self.staging_ptr.is_null() {
            let end = offset
                .checked_add(bytes.len())
                .ok_or(FfiError::UploadOutOfBounds {
                    offset,
                    len: bytes.len(),
                    capacity: self.staging_capacity,
                })?;
            if end <= self.staging_capacity
                && core::ptr::eq(bytes.as_ptr(), self.staging_ptr.wrapping_add(offset))
            {
                return Ok(0);
            }
        }
        copy_staging(self.staging_ptr, self.staging_capacity, offset, bytes).map(|()| bytes.len())
    }

    fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
        if self.in_pass {
            return Err(FfiError::UploadInsideRenderPass);
        }
        let &(tex, desc) = self
            .atlases
            .iter()
            .find(|(_, d)| d.id == up.texture)
            .ok_or(FfiError::UnknownAtlas(up.texture))?;
        let row_bytes = up.validate(&desc)?;
        let r = up.rect;
        if let Some(ctx) = self.ctx
            && !ctx.staging_buf.is_null()
            && !self.staging_ptr.is_null()
            && ctx.atlas_staging_end > ctx.atlas_staging_offset
        {
            let offset = self.atlas_cursor.next_multiple_of(16);
            let staged = stage_atlas_rows(
                self.staging_ptr,
                ctx.atlas_staging_end,
                offset,
                row_bytes,
                &up,
                &desc,
            )?;
            self.atlas_cursor = offset + staged;
            #[cfg(target_os = "macos")]
            {
                use objc2_metal::{
                    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder,
                    MTLOrigin as MetalOrigin, MTLSize as MetalSize, MTLTexture,
                };
                // SAFETY: caller upholds `self.command_buffer`, `ctx.staging_buf`, and `tex` are live.
                let cb = unsafe { raw_proto::<dyn MTLCommandBuffer>(self.command_buffer)? };
                // SAFETY: as above.
                let src = unsafe { raw_proto::<dyn MTLBuffer>(ctx.staging_buf)? };
                // SAFETY: as above.
                let dst = unsafe { raw_proto::<dyn MTLTexture>(tex)? };
                let blit = cb
                    .blitCommandEncoder()
                    .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))?;
                let sz = MetalSize {
                    width: r.width as usize,
                    height: r.height as usize,
                    depth: 1,
                };
                let orig = MetalOrigin {
                    x: r.x as usize,
                    y: r.y as usize,
                    z: 0,
                };
                // SAFETY: staged range and texture region were validated by `up.validate` and `stage_atlas_rows`.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        src, offset, row_bytes, staged, sz, dst, 0, 0, orig,
                    );
                }
                blit.endEncoding();
                return Ok(());
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Err(FfiError::Backend("Metal requires macOS"));
            }
        }
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::{
                MTLOrigin as MetalOrigin, MTLRegion as MetalRegion, MTLSize as MetalSize,
                MTLTexture,
            };
            // SAFETY: caller upholds `tex` is a live `MTLTexture`.
            let dst = unsafe { raw_proto::<dyn MTLTexture>(tex)? };
            let region = MetalRegion {
                origin: MetalOrigin {
                    x: r.x as usize,
                    y: r.y as usize,
                    z: 0,
                },
                size: MetalSize {
                    width: r.width as usize,
                    height: r.height as usize,
                    depth: 1,
                },
            };
            // SAFETY: `up.bytes` has at least `r.height * up.bytes_per_row` readable bytes.
            unsafe {
                dst.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                    region,
                    0,
                    core::ptr::NonNull::from(up.bytes).cast(),
                    up.bytes_per_row as usize,
                );
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (tex, r);
            Err(FfiError::Backend("Metal requires macOS"))
        }
    }

    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("DrawInstanced"));
        }
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::{MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPipelineState};
            // SAFETY: caller upholds `self.encoder` is a live `MTLRenderCommandEncoder`.
            let enc = unsafe { raw_proto::<dyn MTLRenderCommandEncoder>(self.encoder)? };
            if !self.multiply_pass2.is_null() {
                // SAFETY: `self.multiply_pass2` and `self.active_pipe` are live PSOs.
                let p2 = unsafe { raw_proto::<dyn MTLRenderPipelineState>(self.multiply_pass2)? };
                // SAFETY: as above.
                let p1 = unsafe { raw_proto::<dyn MTLRenderPipelineState>(self.active_pipe)? };
                for k in 0..draw.instance_count {
                    let first = draw.first_instance + k;
                    // SAFETY: draw parameters are caller-validated.
                    unsafe {
                        enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                            MTLPrimitiveType::Triangle,
                            draw.first_vertex as usize,
                            draw.vertex_count as usize,
                            1,
                            first as usize,
                        );
                    }
                    enc.setRenderPipelineState(p2);
                    // SAFETY: draw parameters are caller-validated.
                    unsafe {
                        enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                            MTLPrimitiveType::Triangle,
                            draw.first_vertex as usize,
                            draw.vertex_count as usize,
                            1,
                            first as usize,
                        );
                    }
                    enc.setRenderPipelineState(p1);
                }
                return Ok(());
            }
            // SAFETY: draw parameters are caller-validated.
            unsafe {
                enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                    MTLPrimitiveType::Triangle,
                    draw.first_vertex as usize,
                    draw.vertex_count as usize,
                    draw.instance_count as usize,
                    draw.first_instance as usize,
                );
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = draw;
            Err(FfiError::Backend("Metal requires macOS"))
        }
    }

    fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("DrawStroke"));
        }
        if !self.bound {
            return Err(FfiError::NoPipelineBound);
        }
        let _ = (
            stroke,
            self.ctx.ok_or(FfiError::Backend(
                "Metal draw_stroke requires MetalDevice context",
            ))?,
        );
        Err(FfiError::Backend("Metal draw_stroke requires MetalDevice"))
    }

    fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("BackdropBlur"));
        }
        if !self.bound {
            return Err(FfiError::NoPipelineBound);
        }
        let _ = (
            barrier,
            self.ctx.ok_or(FfiError::Backend(
                "Metal backdrop blur requires MetalDevice context",
            ))?,
        );
        Err(FfiError::Backend(
            "Metal backdrop blur requires MetalDevice",
        ))
    }

    fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("PushLayer"));
        }
        let _ = (
            layer_id,
            self.ctx.ok_or(FfiError::Backend(
                "Metal PushLayer requires MetalDevice context",
            ))?,
        );
        Err(FfiError::Backend("Metal PushLayer requires MetalDevice"))
    }

    fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("PopLayer"));
        }
        Err(FfiError::Backend("Metal PopLayer requires MetalDevice"))
    }

    fn bind_shader(&mut self, slot: Option<u32>, blend: BlendMode) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("BindShader"));
        }
        let (pso, pass2) = if let Some(&(_, _, p1, p2)) = self
            .blend_pipes
            .iter()
            .find(|e| e.0 == slot && e.1 == blend)
        {
            (p1, p2)
        } else if blend == BlendMode::SrcOver {
            let idx = slot.map_or(0usize, |s| s as usize + 1);
            (
                *self
                    .pipelines
                    .get(idx)
                    .ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?,
                core::ptr::null_mut(),
            )
        } else {
            return Err(FfiError::Backend("shader/blend pipeline missing"));
        };
        self.active_pipe = pso;
        self.multiply_pass2 = pass2;
        self.bound = true;
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::{MTLRenderCommandEncoder, MTLRenderPipelineState};
            // SAFETY: caller upholds `self.encoder` and `pso` are live Metal objects.
            let enc = unsafe { raw_proto::<dyn MTLRenderCommandEncoder>(self.encoder)? };
            // SAFETY: as above.
            let state = unsafe { raw_proto::<dyn MTLRenderPipelineState>(pso)? };
            enc.setRenderPipelineState(state);
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (pso, pass2);
            Err(FfiError::Backend("Metal requires macOS"))
        }
    }

    fn end_render_pass(&mut self) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::NoActiveRenderPass);
        }
        self.in_pass = false;
        self.bound = false;
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::{MTLCommandEncoder, MTLRenderCommandEncoder};
            // SAFETY: caller upholds `self.encoder` is a live `MTLRenderCommandEncoder`.
            let enc = unsafe { raw_proto::<dyn MTLRenderCommandEncoder>(self.encoder)? };
            enc.endEncoding();
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(FfiError::Backend("Metal requires macOS"))
        }
    }

    fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> {
        if self.in_pass {
            return Err(FfiError::PresentInsideRenderPass);
        }
        if self.ctx.is_some() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::{MTLCommandBuffer, MTLDrawable};
            // SAFETY: caller upholds `self.command_buffer` and `self.drawable` are live Metal objects.
            let cb = unsafe { raw_proto::<dyn MTLCommandBuffer>(self.command_buffer)? };
            // SAFETY: as above.
            let drawable = unsafe { raw_proto::<dyn MTLDrawable>(self.drawable)? };
            cb.presentDrawable(drawable);
            cb.commit();
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(FfiError::Backend("Metal requires macOS"))
        }
    }

    fn finish(&mut self) -> Result<(), FfiError> {
        if self.in_pass {
            Err(FfiError::UnclosedRenderPass)
        } else {
            Ok(())
        }
    }
}

// =================================================================================================
// Live Metal Device (macOS only; full Vulkan parity: 3-frame pipelining, per-slot atlas staging,
// GPU-baked R16F glyph atlas, pipeline specialization, persistent MTLBinaryArchive, lazy PSOs,
// L-shape multi-rect damage culling, Private textures for Apple Silicon & Intel discrete GPUs).
// =================================================================================================

#[cfg(target_os = "macos")]
#[cfg(feature = "metal-ffi")]
pub(crate) mod device {
    use super::*;
    use core::ptr::{NonNull, null_mut};

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol, ProtocolObject};
    use objc2::{Message, msg_send, sel};
    use objc2_core_foundation::CGSize as CoreCGSize;
    use objc2_foundation::{NSArray, NSError, NSString, NSURL};
    use objc2_metal::{
        MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLBlendFactor, MTLBlendOperation,
        MTLBlitCommandEncoder, MTLBuffer, MTLClearColor as MetalClearColor, MTLColorWriteMask,
        MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
        MTLCreateSystemDefaultDevice, MTLCullMode, MTLDataType, MTLDevice, MTLDrawable,
        MTLFunction, MTLFunctionConstantValues, MTLGPUFamily, MTLLibrary, MTLLoadAction,
        MTLOrigin as MetalOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder,
        MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
        MTLResourceOptions, MTLSamplerAddressMode, MTLSamplerDescriptor, MTLSamplerMinMagFilter,
        MTLSamplerState, MTLScissorRect as MetalScissorRect, MTLSize as MetalSize, MTLStorageMode,
        MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
        MTLViewport as MetalViewport,
    };
    use objc2_quartz_core::{CALayer, CAMetalDrawable, CAMetalLayer};

    const HDR_HOLD: u64 = 30;

    type MtlTex = Retained<ProtocolObject<dyn MTLTexture>>;
    type MtlBuf = Retained<ProtocolObject<dyn MTLBuffer>>;
    type MtlLib = Retained<ProtocolObject<dyn MTLLibrary>>;
    type MtlFn = Retained<ProtocolObject<dyn MTLFunction>>;
    type MtlPso = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
    type MtlSampler = Retained<ProtocolObject<dyn MTLSamplerState>>;
    type MtlArchive = Retained<ProtocolObject<dyn MTLBinaryArchive>>;
    type MtlCmdBuf = Retained<ProtocolObject<dyn MTLCommandBuffer>>;
    type MtlRenderEnc = Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>;
    type BlendPipeEntry = (Option<u32>, BlendMode, MtlPso, Option<MtlPso>);
    type BlendedPipeKey = (u64, MTLPixelFormat, BlendMode, bool, bool, MtlPso);
    type GlyphBakeArgs<'a> = (
        &'a ProtocolObject<dyn MTLTexture>,
        &'a ProtocolObject<dyn MTLRenderPipelineState>,
        u32,
        u32,
        bool,
    );

    fn file_url(path: &std::path::Path) -> Option<Retained<NSURL>> {
        let s = path.to_str()?;
        let ns = NSString::from_str(s);
        Some(NSURL::fileURLWithPath(&ns))
    }

    pub(crate) fn log_ns_error(context: &str, err: &NSError) {
        let desc = err.localizedDescription();
        eprintln!("[morf-hal-metal] {context}: {desc}");
    }

    pub(crate) fn compile_lib(
        device: &ProtocolObject<dyn MTLDevice>,
        src: &str,
    ) -> Result<Retained<ProtocolObject<dyn MTLLibrary>>, FfiError> {
        let ns = NSString::from_str(src);
        device
            .newLibraryWithSource_options_error(&ns, None)
            .map_err(|err| {
                log_ns_error("newLibraryWithSource:options:error: failed", &err);
                FfiError::Backend("Metal MSL compilation failed")
            })
    }

    fn lib_fn_spec(
        lib: &ProtocolObject<dyn MTLLibrary>,
        name: &str,
        consts: &[bool],
    ) -> Result<Retained<ProtocolObject<dyn MTLFunction>>, FfiError> {
        let ns = NSString::from_str(name);
        if !consts.is_empty() {
            let cv = MTLFunctionConstantValues::new();
            for (idx, &val) in consts.iter().enumerate() {
                let b: u8 = u8::from(val);
                // SAFETY: `b` is a valid 1-byte `MTLDataType::Bool` value copied immediately by Metal.
                unsafe {
                    cv.setConstantValue_type_atIndex(
                        NonNull::from(&b).cast(),
                        MTLDataType::Bool,
                        idx,
                    );
                }
            }
            lib.newFunctionWithName_constantValues_error(&ns, &cv)
                .map_err(|err| {
                    log_ns_error("newFunctionWithName:constantValues:error: failed", &err);
                    FfiError::Backend("Metal shader entry point missing")
                })
        } else {
            lib.newFunctionWithName(&ns)
                .ok_or(FfiError::Backend("Metal shader entry point missing"))
        }
    }

    #[derive(Clone, Copy)]
    struct MetalBlendAtt {
        enabled: bool,
        src_rgb: MTLBlendFactor,
        dst_rgb: MTLBlendFactor,
        op_rgb: MTLBlendOperation,
        src_a: MTLBlendFactor,
        dst_a: MTLBlendFactor,
        op_a: MTLBlendOperation,
        write_mask: MTLColorWriteMask,
    }

    /// Full Metal blend attachment descriptor matching all `BlendMode` variants.
    fn metal_blend_att(blend: BlendMode, uncovered: bool) -> MetalBlendAtt {
        use BlendMode as B;
        use MTLBlendFactor as F;
        use MTLBlendOperation as O;
        if uncovered {
            return MetalBlendAtt {
                enabled: true,
                src_rgb: F::OneMinusDestinationAlpha,
                dst_rgb: F::One,
                op_rgb: O::Add,
                src_a: F::OneMinusDestinationAlpha,
                dst_a: F::One,
                op_a: O::Add,
                write_mask: MTLColorWriteMask::All,
            };
        }
        let (enabled, src_rgb, dst_rgb, op_rgb, src_a, dst_a, op_a, write_mask) = match blend {
            B::SrcOver | B::Overlay => (
                true,
                F::One,
                F::OneMinusSourceAlpha,
                O::Add,
                F::One,
                F::OneMinusSourceAlpha,
                O::Add,
                MTLColorWriteMask::All,
            ),
            B::Opaque => (
                false,
                F::One,
                F::Zero,
                O::Add,
                F::One,
                F::Zero,
                O::Add,
                MTLColorWriteMask::All,
            ),
            B::Add => (
                true,
                F::One,
                F::One,
                O::Add,
                F::One,
                F::One,
                O::Add,
                MTLColorWriteMask::All,
            ),
            B::Sub => (
                true,
                F::One,
                F::One,
                O::ReverseSubtract,
                F::Zero,
                F::One,
                O::Add,
                MTLColorWriteMask::All,
            ),
            B::Multiply => (
                true,
                F::DestinationColor,
                F::OneMinusSourceAlpha,
                O::Add,
                F::Zero,
                F::One,
                O::Add,
                MTLColorWriteMask::All,
            ),
            B::Screen => (
                true,
                F::One,
                F::OneMinusSourceColor,
                O::Add,
                F::One,
                F::OneMinusSourceAlpha,
                O::Add,
                MTLColorWriteMask::All,
            ),
            // Mask modes write only bit 0 (`MTLColorWriteMask::Alpha`, bitmask `0x1`).
            B::MaskAdd => (
                true,
                F::One,
                F::OneMinusSourceAlpha,
                O::Add,
                F::One,
                F::OneMinusSourceAlpha,
                O::Add,
                MTLColorWriteMask::Alpha,
            ),
            B::MaskRemove => (
                true,
                F::One,
                F::One,
                O::ReverseSubtract,
                F::One,
                F::One,
                O::ReverseSubtract,
                MTLColorWriteMask::Alpha,
            ),
            B::MaskMult => (
                true,
                F::Zero,
                F::SourceAlpha,
                O::Add,
                F::Zero,
                F::SourceAlpha,
                O::Add,
                MTLColorWriteMask::All,
            ),
        };
        MetalBlendAtt {
            enabled,
            src_rgb,
            dst_rgb,
            op_rgb,
            src_a,
            dst_a,
            op_a,
            write_mask,
        }
    }

    fn make_pso_att(
        device: &ProtocolObject<dyn MTLDevice>,
        archive: Option<&ProtocolObject<dyn MTLBinaryArchive>>,
        dirty: &mut bool,
        vs: &ProtocolObject<dyn MTLFunction>,
        fs: &ProtocolObject<dyn MTLFunction>,
        fmt: MTLPixelFormat,
        att: MetalBlendAtt,
    ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
        let desc = MTLRenderPipelineDescriptor::new();
        desc.setVertexFunction(Some(vs));
        desc.setFragmentFunction(Some(fs));
        // SAFETY: color attachment index 0 is always valid on `MTLRenderPipelineDescriptor`.
        let att0 = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
        att0.setPixelFormat(fmt);
        att0.setWriteMask(att.write_mask);
        if att.enabled {
            att0.setBlendingEnabled(true);
            att0.setSourceRGBBlendFactor(att.src_rgb);
            att0.setDestinationRGBBlendFactor(att.dst_rgb);
            att0.setRgbBlendOperation(att.op_rgb);
            att0.setSourceAlphaBlendFactor(att.src_a);
            att0.setDestinationAlphaBlendFactor(att.dst_a);
            att0.setAlphaBlendOperation(att.op_a);
        }
        if let Some(arch) = archive {
            let arr = NSArray::from_slice(&[arch]);
            desc.setBinaryArchives(Some(&arr));
        }
        let pso = device
            .newRenderPipelineStateWithDescriptor_error(&desc)
            .map_err(|err| {
                log_ns_error("newRenderPipelineStateWithDescriptor:error: failed", &err);
                FfiError::Backend("Metal pipeline creation failed")
            })?;
        if let Some(arch) = archive
            && arch
                .addRenderPipelineFunctionsWithDescriptor_error(&desc)
                .is_ok()
        {
            *dirty = true;
        }
        Ok(pso)
    }

    fn make_pso(
        device: &ProtocolObject<dyn MTLDevice>,
        archive: Option<&ProtocolObject<dyn MTLBinaryArchive>>,
        dirty: &mut bool,
        vs: &ProtocolObject<dyn MTLFunction>,
        fs: &ProtocolObject<dyn MTLFunction>,
        fmt: MTLPixelFormat,
        blend: Option<(MTLBlendFactor, MTLBlendFactor, MTLBlendOperation)>,
    ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
        let att = match blend {
            Some((s, d, o)) => MetalBlendAtt {
                enabled: true,
                src_rgb: s,
                dst_rgb: d,
                op_rgb: o,
                src_a: s,
                dst_a: d,
                op_a: o,
                write_mask: MTLColorWriteMask::All,
            },
            None => MetalBlendAtt {
                enabled: false,
                src_rgb: MTLBlendFactor::One,
                dst_rgb: MTLBlendFactor::Zero,
                op_rgb: MTLBlendOperation::Add,
                src_a: MTLBlendFactor::One,
                dst_a: MTLBlendFactor::Zero,
                op_a: MTLBlendOperation::Add,
                write_mask: MTLColorWriteMask::All,
            },
        };
        make_pso_att(device, archive, dirty, vs, fs, fmt, att)
    }

    /// Allocates a `MTLStorageModePrivate` 2D texture with explicit `MTLTextureUsage` flags.
    pub(crate) fn make_tex_with_usage(
        device: &ProtocolObject<dyn MTLDevice>,
        w: u32,
        h: u32,
        fmt: MTLPixelFormat,
        usage: MTLTextureUsage,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, FfiError> {
        // SAFETY: `w` and `h` are valid 2D texture dimensions for `MTLTextureDescriptor`.
        let desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                fmt, w as usize, h as usize, false,
            )
        };
        desc.setUsage(usage);
        desc.setStorageMode(MTLStorageMode::Private);
        device
            .newTextureWithDescriptor(&desc)
            .ok_or(FfiError::Backend("Metal texture allocation failed"))
    }

    /// Allocates a `MTLStorageModePrivate` 2D texture (valid on both Apple Silicon and Intel discrete GPUs).
    pub(crate) fn make_tex(
        device: &ProtocolObject<dyn MTLDevice>,
        w: u32,
        h: u32,
        fmt: MTLPixelFormat,
        render_target: bool,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, FfiError> {
        let usage = if render_target {
            MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget
        } else {
            MTLTextureUsage::ShaderRead
        };
        make_tex_with_usage(device, w, h, fmt, usage)
    }

    fn clear_tex_in_cb(
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        tex: &ProtocolObject<dyn MTLTexture>,
    ) -> Result<(), FfiError> {
        let rpd = MTLRenderPassDescriptor::renderPassDescriptor();
        // SAFETY: color attachment index 0 is always valid on `MTLRenderPassDescriptor`.
        let att0 = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
        att0.setTexture(Some(tex));
        att0.setLoadAction(MTLLoadAction::Clear);
        att0.setStoreAction(MTLStoreAction::Store);
        att0.setClearColor(MetalClearColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 0.0,
        });
        let enc = cb
            .renderCommandEncoderWithDescriptor(&rpd)
            .ok_or(FfiError::Backend("Metal clear render encoder failed"))?;
        enc.endEncoding();
        Ok(())
    }

    fn clear_tex_sync(
        queue: &ProtocolObject<dyn MTLCommandQueue>,
        tex: &ProtocolObject<dyn MTLTexture>,
    ) -> Result<(), FfiError> {
        let cb = queue
            .commandBuffer()
            .ok_or(FfiError::Backend("Metal commandBuffer failed"))?;
        clear_tex_in_cb(&cb, tex)?;
        cb.commit();
        cb.waitUntilCompleted();
        if cb.status() == MTLCommandBufferStatus::Error {
            return Err(FfiError::Backend(
                "Metal clear texture command buffer failed",
            ));
        }
        Ok(())
    }

    fn view_in_live_resize(view: &AnyObject) -> bool {
        // SAFETY: `view` is a live `NSView`; `respondsToSelector:` and `inLiveResize` are standard AppKit methods.
        unsafe {
            let responds: bool = msg_send![view, respondsToSelector: sel!(inLiveResize)];
            responds && msg_send![view, inLiveResize]
        }
    }

    fn sync_layer_scale(view: &AnyObject, layer: &CALayer) {
        // SAFETY: `view` is a live `NSView`; `window` returns an optional `NSWindow` whose `backingScaleFactor` is `f64`.
        let win: Option<Retained<AnyObject>> = unsafe { msg_send![view, window] };
        if let Some(win) = win {
            // SAFETY: `win` is a live `NSWindow` returned by `[view window]`.
            let scale: f64 = unsafe { msg_send![&*win, backingScaleFactor] };
            if scale.is_finite() && scale > 0.0 {
                layer.setContentsScale(scale);
            }
        }
    }

    fn open_binary_archive(
        device: &ProtocolObject<dyn MTLDevice>,
        path: Option<&std::path::Path>,
    ) -> (
        Option<Retained<ProtocolObject<dyn MTLBinaryArchive>>>,
        usize,
    ) {
        let Some(p) = path else { return (None, 0) };
        if AnyClass::get(c"MTLBinaryArchiveDescriptor").is_none() {
            return (None, 0);
        }
        let desc = MTLBinaryArchiveDescriptor::new();
        let mut loaded = 0usize;
        let mut arch = None;
        if let Ok(meta) = std::fs::metadata(p)
            && meta.len() > 0
            && meta.len() <= (64 << 20)
            && let Some(url) = file_url(p)
        {
            desc.setUrl(Some(&url));
            if let Ok(a) = device.newBinaryArchiveWithDescriptor_error(&desc) {
                loaded = meta.len() as usize;
                arch = Some(a);
            }
        }
        if arch.is_none() {
            desc.setUrl(None);
            arch = device.newBinaryArchiveWithDescriptor_error(&desc).ok();
        }
        (arch, loaded)
    }

    const fn atlas_fmt(f: AtlasFormat) -> MTLPixelFormat {
        match f {
            AtlasFormat::R8Unorm => MTLPixelFormat::R8Unorm,
            AtlasFormat::Rgba8Unorm => MTLPixelFormat::RGBA8Unorm,
            AtlasFormat::R32Float => MTLPixelFormat::R32Float,
            AtlasFormat::Rgba16Float => MTLPixelFormat::RGBA16Float,
            AtlasFormat::Rgba32Float => MTLPixelFormat::RGBA32Float,
        }
    }

    struct MetalTypedContext<'a> {
        target: Retained<ProtocolObject<dyn MTLTexture>>,
        target_extent: [u32; 2],
        staging_buf: &'a ProtocolObject<dyn MTLBuffer>,
        records_buf: Option<&'a ProtocolObject<dyn MTLBuffer>>,
        ssbo: [(usize, usize); 2],
        atlas_staging_offset: usize,
        atlas_staging_end: usize,
        sampler: &'a ProtocolObject<dyn MTLSamplerState>,
        dummy_tex: &'a ProtocolObject<dyn MTLTexture>,
        tex_slots: [&'a ProtocolObject<dyn MTLTexture>; 6],
        blur_scratch: Option<&'a ProtocolObject<dyn MTLTexture>>,
        blur_extent: [u32; 2],
        stroke_direct: Option<&'a ProtocolObject<dyn MTLRenderPipelineState>>,
        stroke_cov: Option<&'a ProtocolObject<dyn MTLRenderPipelineState>>,
        has_stroke_grad: bool,
    }

    struct PendingMetalPass {
        tex: Retained<ProtocolObject<dyn MTLTexture>>,
        extent: [u32; 2],
        clear: Option<[f32; 4]>,
        load_existing: bool,
    }

    struct MetalTypedExecutor<'a> {
        encoder: Option<MtlRenderEnc>,
        pending_pass: Option<PendingMetalPass>,
        enc_cache: MetalEncoderCache,
        command_buffer: &'a ProtocolObject<dyn MTLCommandBuffer>,
        pipelines: &'a [MtlPso],
        blend_pipes: &'a [BlendPipeEntry],
        staging_ptr: *mut u8,
        staging_capacity: usize,
        atlases: &'a [(MtlTex, AtlasTextureDesc)],
        ctx: MetalTypedContext<'a>,
        atlas_cursor: usize,
        glyph_bake: Option<GlyphBakeArgs<'a>>,
        pass_extent: [u32; 2],
        origin: LayerOrigin,
        scissor: MetalScissorRect,
        active_pipe: Option<MtlPso>,
        active_profile: MetalBindProfile,
        cur_pipe: Option<MtlPso>,
        multiply_pass2: Option<MtlPso>,
        in_pass: bool,
        bound: bool,
        active_target: Option<MtlTex>,
        mfx: Option<effects::MetalFx<'a>>,
        layers: Vec<(usize, GpuLayer, effects::MetalSavedTarget)>,
    }

    impl<'a> MetalTypedExecutor<'a> {
        fn new(
            command_buffer: &'a ProtocolObject<dyn MTLCommandBuffer>,
            pipelines: &'a [MtlPso],
            blend_pipes: &'a [BlendPipeEntry],
            staging_ptr: *mut u8,
            staging_capacity: usize,
            atlases: &'a [(MtlTex, AtlasTextureDesc)],
            ctx: MetalTypedContext<'a>,
        ) -> Self {
            let atlas_cursor = ctx.atlas_staging_offset;
            Self {
                encoder: None,
                pending_pass: None,
                enc_cache: MetalEncoderCache::new(),
                command_buffer,
                pipelines,
                blend_pipes,
                staging_ptr,
                staging_capacity,
                atlases,
                ctx,
                atlas_cursor,
                glyph_bake: None,
                pass_extent: [0; 2],
                origin: LayerOrigin::ZERO,
                scissor: MetalScissorRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                active_pipe: None,
                active_profile: MetalBindProfile::Quad,
                cur_pipe: None,
                multiply_pass2: None,
                in_pass: false,
                bound: false,
                active_target: None,
                mfx: None,
                layers: Vec::new(),
            }
        }

        #[inline]
        fn root_extent(&self) -> [u32; 2] {
            self.layers
                .first()
                .map_or(self.pass_extent, |l| l.2.pass_extent)
        }

        fn quad_push(&self) -> [u32; 4] {
            let [w, h] = self.pass_extent;
            [
                (w as f32).to_bits(),
                (h as f32).to_bits(),
                (self.origin.x as f32).to_bits(),
                (self.origin.y as f32).to_bits(),
            ]
        }

        fn open_encoder_now(
            cb: &ProtocolObject<dyn MTLCommandBuffer>,
            pass: PendingMetalPass,
        ) -> Result<MtlRenderEnc, FfiError> {
            let rpd = MTLRenderPassDescriptor::renderPassDescriptor();
            // SAFETY: color attachment index 0 is always valid on `MTLRenderPassDescriptor`.
            let att0 = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
            att0.setTexture(Some(&pass.tex));
            let load_action = if pass.clear.is_some() {
                MTLLoadAction::Clear
            } else if pass.load_existing {
                MTLLoadAction::Load
            } else {
                MTLLoadAction::DontCare
            };
            att0.setLoadAction(load_action);
            att0.setStoreAction(MTLStoreAction::Store);
            if let Some(c) = pass.clear {
                att0.setClearColor(MetalClearColor {
                    red: f64::from(c[0]),
                    green: f64::from(c[1]),
                    blue: f64::from(c[2]),
                    alpha: f64::from(c[3]),
                });
            }
            let enc = cb
                .renderCommandEncoderWithDescriptor(&rpd)
                .ok_or(FfiError::Backend(
                    "Metal renderCommandEncoderWithDescriptor failed",
                ))?;
            enc.setViewport(MetalViewport {
                originX: 0.0,
                originY: 0.0,
                width: f64::from(pass.extent[0]),
                height: f64::from(pass.extent[1]),
                znear: 0.0,
                zfar: 1.0,
            });
            enc.setCullMode(MTLCullMode::None);
            Ok(enc)
        }

        fn ensure_encoder(&mut self) -> Result<(), FfiError> {
            if self.encoder.is_some() {
                return Ok(());
            }
            let pass = self
                .pending_pass
                .take()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            self.encoder = Some(Self::open_encoder_now(self.command_buffer, pass)?);
            self.enc_cache.reset();
            Ok(())
        }

        fn end_current_encoder(&mut self) -> Result<(), FfiError> {
            if let Some(enc) = self.encoder.take() {
                enc.endEncoding();
            } else if let Some(pass) = self.pending_pass.take()
                && pass.clear.is_some()
            {
                // Preserve required clears even when no draw calls followed.
                let enc = Self::open_encoder_now(self.command_buffer, pass)?;
                enc.endEncoding();
            }
            self.enc_cache.reset();
            Ok(())
        }

        fn open_target_pass(
            &mut self,
            tex: Retained<ProtocolObject<dyn MTLTexture>>,
            extent: [u32; 2],
            clear: Option<[f32; 4]>,
            load_existing: bool,
        ) -> Result<(), FfiError> {
            // Defer encoder creation until the first draw so empty Load/DontCare passes
            // never trigger `endEncoding` without draw validation warnings.
            self.active_target = Some(tex.clone());
            self.pending_pass = Some(PendingMetalPass {
                tex,
                extent,
                clear,
                load_existing,
            });
            self.enc_cache.reset();
            Ok(())
        }

        fn bind_resources<const N: usize>(
            &mut self,
            pipe: &ProtocolObject<dyn MTLRenderPipelineState>,
            profile: MetalBindProfile,
            push: [u32; N],
            backdrop_override: Option<&ProtocolObject<dyn MTLTexture>>,
        ) -> Result<(), FfiError> {
            self.ensure_encoder()?;
            let enc = self
                .encoder
                .as_deref()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            let sc = [
                self.scissor.x,
                self.scissor.y,
                self.scissor.width,
                self.scissor.height,
            ];
            if self.enc_cache.needs_scissor(sc) {
                enc.setScissorRect(self.scissor);
            }
            let pipe_ptr = core::ptr::from_ref(pipe).cast::<()>() as usize;
            if self.enc_cache.needs_pipe(pipe_ptr) {
                enc.setRenderPipelineState(pipe);
            }
            let staging_ptr = core::ptr::from_ref(self.ctx.staging_buf).cast::<()>() as usize;
            let (p_off, _) = self.ctx.ssbo[0];
            let (s_off, _) = self.ctx.ssbo[1];
            // SAFETY: `staging_buf` outlives the command buffer and offsets are validated.
            unsafe {
                if self.enc_cache.needs_vbuf(0, staging_ptr, p_off) {
                    enc.setVertexBuffer_offset_atIndex(Some(self.ctx.staging_buf), p_off, 0);
                }
                if profile.is_stroke() && self.enc_cache.needs_vbuf(1, staging_ptr, s_off) {
                    enc.setVertexBuffer_offset_atIndex(Some(self.ctx.staging_buf), s_off, 1);
                }
                if !profile.is_stroke() && self.enc_cache.needs_fbuf(0, staging_ptr, p_off) {
                    enc.setFragmentBuffer_offset_atIndex(Some(self.ctx.staging_buf), p_off, 0);
                }
                if self.enc_cache.needs_fbuf(1, staging_ptr, s_off) {
                    enc.setFragmentBuffer_offset_atIndex(Some(self.ctx.staging_buf), s_off, 1);
                }
            }
            // SAFETY: encoder immediately copies all four quad or eight stroke push words.
            unsafe {
                if self.enc_cache.needs_vbytes(&push) {
                    enc.setVertexBytes_length_atIndex(
                        NonNull::from(&push).cast(),
                        core::mem::size_of_val(&push),
                        2,
                    );
                }
                if self.enc_cache.needs_fbytes(&push) {
                    enc.setFragmentBytes_length_atIndex(
                        NonNull::from(&push).cast(),
                        core::mem::size_of_val(&push),
                        2,
                    );
                }
            }
            if let Some(records_buf) = self.ctx.records_buf {
                let rec_ptr = core::ptr::from_ref(records_buf).cast::<()>() as usize;
                // SAFETY: `records_buf` outlives the command buffer.
                unsafe {
                    if profile.is_stroke() && self.enc_cache.needs_vbuf(3, rec_ptr, 0) {
                        enc.setVertexBuffer_offset_atIndex(Some(records_buf), 0, 3);
                    }
                    if self.enc_cache.needs_fbuf(3, rec_ptr, 0) {
                        enc.setFragmentBuffer_offset_atIndex(Some(records_buf), 0, 3);
                    }
                }
            }
            for &i in profile.fragment_texture_slots() {
                let slot_tex = if i == 2 {
                    backdrop_override.unwrap_or(self.ctx.tex_slots[i])
                } else {
                    self.ctx.tex_slots[i]
                };
                // Avoid Metal validation R/W hazards whenever a sampled slot aliases the active render target
                // (e.g. `glyph_atlas` during glyph bake or `blur_scratch` during union stroke Pass 1).
                let t = if self
                    .active_target
                    .as_deref()
                    .is_some_and(|tgt| core::ptr::eq(slot_tex, tgt))
                {
                    self.ctx.dummy_tex
                } else {
                    slot_tex
                };
                let t_ptr = core::ptr::from_ref(t).cast::<()>() as usize;
                if self.enc_cache.needs_ftex(i, t_ptr) {
                    // SAFETY: `t` outlives the command buffer.
                    unsafe {
                        enc.setFragmentTexture_atIndex(Some(t), i);
                    }
                }
            }
            if profile.uses_fragment_sampler() {
                let samp_ptr = core::ptr::from_ref(self.ctx.sampler).cast::<()>() as usize;
                if self.enc_cache.needs_fsamp(samp_ptr) {
                    // SAFETY: `sampler` outlives the command buffer.
                    unsafe {
                        enc.setFragmentSamplerState_atIndex(Some(self.ctx.sampler), 0);
                    }
                }
            }
            Ok(())
        }

        fn reopen_parent_pass(
            &mut self,
            parent: effects::MetalSavedTarget,
        ) -> Result<(), FfiError> {
            self.ctx.target = parent.tex.clone();
            self.ctx.target_extent = parent.pass_extent;
            self.pass_extent = parent.pass_extent;
            self.origin = LayerOrigin::new(parent.origin[0], parent.origin[1]);
            self.scissor = parent.scissor;
            self.open_target_pass(parent.tex, parent.pass_extent, None, true)?;
            let first = self
                .pipelines
                .first()
                .ok_or(FfiError::UnknownPipeline(PipelineId(0)))?
                .clone();
            self.active_pipe = Some(first);
            self.active_profile = MetalBindProfile::Quad;
            self.cur_pipe = None;
            self.multiply_pass2 = None;
            Ok(())
        }
    }

    impl FfiExecutor for MetalTypedExecutor<'_> {
        fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
            validate_pass_dims(desc)?;
            if self.in_pass {
                return Err(FfiError::NestedRenderPass);
            }
            if let Some((atlas_tex, bake_pipe, first, count, clear)) = self.glyph_bake.take()
                && (count > 0 || clear)
            {
                let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
                self.open_target_pass(
                    atlas_tex.retain(),
                    [side, side],
                    clear.then_some([0.0; 4]),
                    !clear,
                )?;
                self.scissor = MetalScissorRect {
                    x: 0,
                    y: 0,
                    width: side as usize,
                    height: side as usize,
                };
                if count > 0 {
                    self.bind_resources(
                        bake_pipe,
                        MetalBindProfile::Quad,
                        [
                            (side as f32).to_bits(),
                            (side as f32).to_bits(),
                            (-1.0f32).to_bits(),
                            0,
                        ],
                        None,
                    )?;
                    let enc = self
                        .encoder
                        .as_deref()
                        .ok_or(FfiError::Backend("null Metal render encoder"))?;
                    // SAFETY: `count` glyph quad instances starting at `first` were uploaded into staging.
                    unsafe {
                        enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                            MTLPrimitiveType::Triangle,
                            0,
                            6,
                            count as usize,
                            first as usize,
                        );
                    }
                }
                self.end_current_encoder()?;
            }
            self.pass_extent = [desc.width, desc.height];
            self.scissor = MetalScissorRect {
                x: 0,
                y: 0,
                width: desc.width as usize,
                height: desc.height as usize,
            };
            let target = self.ctx.target.clone();
            self.open_target_pass(target, [desc.width, desc.height], desc.clear_color, true)?;
            self.in_pass = true;
            self.bound = false;
            self.cur_pipe = None;
            self.multiply_pass2 = None;
            self.origin = LayerOrigin::ZERO;
            Ok(())
        }

        fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
            let pso = self
                .pipelines
                .get(pipeline.0 as usize)
                .ok_or(FfiError::UnknownPipeline(pipeline))?
                .clone();
            self.active_pipe = Some(pso);
            self.active_profile = if pipeline.0 == 0 {
                MetalBindProfile::Quad
            } else {
                MetalBindProfile::CustomShader
            };
            self.cur_pipe = None;
            self.multiply_pass2 = None;
            self.bound = true;
            Ok(())
        }

        fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
            let [pw, ph] = self.pass_extent;
            if rect.width == 0
                || rect.height == 0
                || (pw > 0 && rect.x.checked_add(rect.width).is_none_or(|r| r > pw))
                || (ph > 0 && rect.y.checked_add(rect.height).is_none_or(|b| b > ph))
            {
                return Err(FfiError::ScissorOutOfBounds {
                    rect,
                    pass_w: if pw > 0 { pw } else { u32::MAX },
                    pass_h: if ph > 0 { ph } else { u32::MAX },
                });
            }
            let r = MetalScissorRect {
                x: rect.x as usize,
                y: rect.y as usize,
                width: rect.width as usize,
                height: rect.height as usize,
            };
            self.scissor = r;
            if let Some(enc) = self.encoder.as_deref()
                && self.enc_cache.needs_scissor([r.x, r.y, r.width, r.height])
            {
                enc.setScissorRect(r);
            }
            Ok(())
        }

        fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
            if !self.staging_ptr.is_null() {
                let end = offset
                    .checked_add(bytes.len())
                    .ok_or(FfiError::UploadOutOfBounds {
                        offset,
                        len: bytes.len(),
                        capacity: self.staging_capacity,
                    })?;
                if end <= self.staging_capacity
                    && core::ptr::eq(bytes.as_ptr(), self.staging_ptr.wrapping_add(offset))
                {
                    return Ok(0);
                }
            }
            copy_staging(self.staging_ptr, self.staging_capacity, offset, bytes)
                .map(|()| bytes.len())
        }

        fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
            if self.in_pass {
                return Err(FfiError::UploadInsideRenderPass);
            }
            let (tex, desc) = self
                .atlases
                .iter()
                .find(|(_, d)| d.id == up.texture)
                .ok_or(FfiError::UnknownAtlas(up.texture))?;
            let row_bytes = up.validate(desc)?;
            let r = up.rect;
            if !self.staging_ptr.is_null()
                && self.ctx.atlas_staging_end > self.ctx.atlas_staging_offset
            {
                let offset = self.atlas_cursor.next_multiple_of(16);
                let staged = stage_atlas_rows(
                    self.staging_ptr,
                    self.ctx.atlas_staging_end,
                    offset,
                    row_bytes,
                    &up,
                    desc,
                )?;
                self.atlas_cursor = offset + staged;
                let blit = self
                    .command_buffer
                    .blitCommandEncoder()
                    .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))?;
                let sz = MetalSize {
                    width: r.width as usize,
                    height: r.height as usize,
                    depth: 1,
                };
                let orig = MetalOrigin {
                    x: r.x as usize,
                    y: r.y as usize,
                    z: 0,
                };
                // SAFETY: staged range and texture region were validated by `up.validate` and `stage_atlas_rows`.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        self.ctx.staging_buf,
                        offset,
                        row_bytes,
                        staged,
                        sz,
                        tex,
                        0,
                        0,
                        orig,
                    );
                }
                blit.endEncoding();
                return Ok(());
            }
            let region = objc2_metal::MTLRegion {
                origin: MetalOrigin {
                    x: r.x as usize,
                    y: r.y as usize,
                    z: 0,
                },
                size: MetalSize {
                    width: r.width as usize,
                    height: r.height as usize,
                    depth: 1,
                },
            };
            // SAFETY: `up.bytes` has at least `r.height * up.bytes_per_row` readable bytes.
            unsafe {
                tex.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                    region,
                    0,
                    NonNull::from(up.bytes).cast(),
                    up.bytes_per_row as usize,
                );
            }
            Ok(())
        }

        fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
            if !self.in_pass {
                return Err(FfiError::CommandOutsideRenderPass("DrawInstanced"));
            }
            let active = self
                .active_pipe
                .as_ref()
                .ok_or(FfiError::NoPipelineBound)?
                .clone();
            if draw.vertex_count == 0 || draw.instance_count == 0 {
                return Ok(());
            }
            let needs_rebind = self.encoder.is_none()
                || self
                    .cur_pipe
                    .as_deref()
                    .is_none_or(|cur| !core::ptr::eq(cur, &*active));
            if needs_rebind {
                let push = self.quad_push();
                self.bind_resources(&active, self.active_profile, push, None)?;
                self.cur_pipe = Some(active.clone());
            } else if let Some(enc) = self.encoder.as_deref() {
                let sc = [
                    self.scissor.x,
                    self.scissor.y,
                    self.scissor.width,
                    self.scissor.height,
                ];
                if self.enc_cache.needs_scissor(sc) {
                    enc.setScissorRect(self.scissor);
                }
            }
            let enc = self
                .encoder
                .as_deref()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            if let Some(pass2) = self.multiply_pass2.as_deref() {
                for k in 0..draw.instance_count {
                    let first = draw.first_instance + k;
                    // SAFETY: instanced vertex parameters match uploaded primitive buffer.
                    unsafe {
                        enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                            MTLPrimitiveType::Triangle,
                            draw.first_vertex as usize,
                            draw.vertex_count as usize,
                            1,
                            first as usize,
                        );
                    }
                    enc.setRenderPipelineState(pass2);
                    // SAFETY: instanced vertex parameters match uploaded primitive buffer.
                    unsafe {
                        enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                            MTLPrimitiveType::Triangle,
                            draw.first_vertex as usize,
                            draw.vertex_count as usize,
                            1,
                            first as usize,
                        );
                    }
                    enc.setRenderPipelineState(&active);
                }
                return Ok(());
            }
            // SAFETY: instanced vertex parameters match uploaded primitive buffer.
            unsafe {
                enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                    MTLPrimitiveType::Triangle,
                    draw.first_vertex as usize,
                    draw.vertex_count as usize,
                    draw.instance_count as usize,
                    draw.first_instance as usize,
                );
            }
            Ok(())
        }

        fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
            if !self.in_pass {
                return Err(FfiError::CommandOutsideRenderPass("DrawStroke"));
            }
            if !self.bound {
                return Err(FfiError::NoPipelineBound);
            }
            let stroke_direct = self
                .ctx
                .stroke_direct
                .ok_or(FfiError::Backend("Metal stroke pipeline missing"))?;
            let [pw, ph] = self.pass_extent;
            if !stroke.union {
                if stroke.segs == 0 {
                    return Ok(());
                }
                let push = [
                    (pw as f32).to_bits(),
                    (ph as f32).to_bits(),
                    stroke.target,
                    if stroke.batch { 3 } else { 0 },
                    self.origin.x,
                    self.origin.y,
                    0,
                    0,
                ];
                self.bind_resources(
                    stroke_direct,
                    MetalBindProfile::Stroke {
                        grad: self.ctx.has_stroke_grad,
                    },
                    push,
                    None,
                )?;
                self.cur_pipe = Some(stroke_direct.retain());
                let enc = self
                    .encoder
                    .as_deref()
                    .ok_or(FfiError::Backend("null Metal render encoder"))?;
                // SAFETY: `stroke.segs` quad instances were staged in the stroke buffer.
                unsafe {
                    enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                        MTLPrimitiveType::Triangle,
                        0,
                        6,
                        stroke.segs as usize,
                        0,
                    );
                }
                return Ok(());
            }
            let scratch_extent = if self.ctx.blur_scratch.is_some() {
                self.ctx.blur_extent
            } else {
                [0; 2]
            };
            let win = validate_stroke_window(stroke.window, self.root_extent(), scratch_extent)?;
            let Some(blur_scratch) = self.ctx.blur_scratch else {
                return Err(FfiError::InvalidDimensions {
                    width: win.width,
                    height: win.height,
                });
            };
            if stroke.segs == 0 {
                return Ok(());
            }
            let stroke_cov = self
                .ctx
                .stroke_cov
                .ok_or(FfiError::Backend("Metal stroke coverage pipeline missing"))?;
            let (ww, wh) = (win.width, win.height);
            let saved_scissor = self.scissor;
            self.end_current_encoder()?;
            // Pass 1: MAX-blend coverage into scratch (cleared to 0).
            self.open_target_pass(blur_scratch.retain(), [ww, wh], Some([0.0; 4]), false)?;
            self.scissor = MetalScissorRect {
                x: 0,
                y: 0,
                width: ww as usize,
                height: wh as usize,
            };
            self.bind_resources(
                stroke_cov,
                MetalBindProfile::Stroke { grad: false },
                [
                    (ww as f32).to_bits(),
                    (wh as f32).to_bits(),
                    stroke.prim,
                    1,
                    0,
                    0,
                    win.origin.x,
                    win.origin.y,
                ],
                None,
            )?;
            let enc = self
                .encoder
                .as_deref()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            // SAFETY: `stroke.segs` quad instances were staged in the stroke buffer.
            unsafe {
                enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                    MTLPrimitiveType::Triangle,
                    0,
                    6,
                    stroke.segs as usize,
                    0,
                );
            }
            self.end_current_encoder()?;
            // Pass 2: composite scratch coverage into target (load existing).
            self.scissor = saved_scissor;
            let target = self.ctx.target.clone();
            self.open_target_pass(target, [pw, ph], None, true)?;
            self.bind_resources(
                stroke_direct,
                MetalBindProfile::Stroke {
                    grad: self.ctx.has_stroke_grad,
                },
                [
                    (pw as f32).to_bits(),
                    (ph as f32).to_bits(),
                    stroke.prim,
                    2,
                    self.origin.x,
                    self.origin.y,
                    win.origin.x,
                    win.origin.y,
                ],
                Some(blur_scratch),
            )?;
            self.cur_pipe = Some(stroke_direct.retain());
            let enc = self
                .encoder
                .as_deref()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            // SAFETY: `blur_scratch` was bound directly at texture slot 2 and outlives the command buffer.
            unsafe {
                enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                    MTLPrimitiveType::Triangle,
                    0,
                    6,
                    1,
                    0,
                );
            }
            Ok(())
        }

        fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
            if !self.in_pass {
                return Err(FfiError::CommandOutsideRenderPass("BackdropBlur"));
            }
            if !self.bound {
                return Err(FfiError::NoPipelineBound);
            }
            let parent = effects::MetalSavedTarget {
                tex: self.ctx.target.clone(),
                pass_extent: self.pass_extent,
                origin: self.origin.as_array(),
                scissor: self.scissor,
            };
            self.end_current_encoder()?;
            let mfx = self
                .mfx
                .as_mut()
                .ok_or(FfiError::Backend("backdrop effect without MetalFx"))?;
            let bd = *mfx
                .fx
                .backdrops
                .iter()
                .find(|b| b.prim == barrier.prim)
                .ok_or(FfiError::Backend("missing GpuBackdrop for barrier"))?;
            mfx.backdrop_effect(bd, &parent)?;
            self.reopen_parent_pass(parent)
        }

        fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
            if !self.in_pass {
                return Err(FfiError::CommandOutsideRenderPass("PushLayer"));
            }
            let parent = effects::MetalSavedTarget {
                tex: self.ctx.target.clone(),
                pass_extent: self.pass_extent,
                origin: self.origin.as_array(),
                scissor: self.scissor,
            };
            self.end_current_encoder()?;
            let mfx = self
                .mfx
                .as_mut()
                .ok_or(FfiError::Backend("PushLayer without MetalFx"))?;
            let layer = *mfx
                .fx
                .layers
                .get(layer_id as usize)
                .ok_or(FfiError::Backend("layer index out of range"))?;
            let (pool_idx, tex, extent) = mfx.push_layer(layer)?;
            self.layers.push((pool_idx, layer, parent));
            self.ctx.target = tex.clone();
            self.ctx.target_extent = extent;
            self.pass_extent = extent;
            self.origin = LayerOrigin::new(layer.rect[0], layer.rect[1]);
            self.scissor = MetalScissorRect {
                x: 0,
                y: 0,
                width: extent[0] as usize,
                height: extent[1] as usize,
            };
            self.open_target_pass(tex, extent, Some([0.0; 4]), false)?;
            let first = self
                .pipelines
                .first()
                .ok_or(FfiError::UnknownPipeline(PipelineId(0)))?
                .clone();
            self.active_pipe = Some(first);
            self.active_profile = MetalBindProfile::Quad;
            self.cur_pipe = None;
            self.multiply_pass2 = None;
            self.bound = true;
            Ok(())
        }

        fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
            if !self.in_pass {
                return Err(FfiError::CommandOutsideRenderPass("PopLayer"));
            }
            let (pool_idx, layer, parent) = self
                .layers
                .pop()
                .ok_or(FfiError::Backend("PopLayer without matching PushLayer"))?;
            self.end_current_encoder()?;
            let mfx = self
                .mfx
                .as_mut()
                .ok_or(FfiError::Backend("PopLayer without MetalFx"))?;
            mfx.pop_layer(pool_idx, layer, &parent)?;
            self.reopen_parent_pass(parent)
        }

        fn bind_shader(&mut self, slot: Option<u32>, blend: BlendMode) -> Result<(), FfiError> {
            if !self.in_pass {
                return Err(FfiError::CommandOutsideRenderPass("BindShader"));
            }
            let (pso, pass2) = if let Some((_, _, p1, p2)) = self
                .blend_pipes
                .iter()
                .find(|e| e.0 == slot && e.1 == blend)
            {
                (p1.clone(), p2.clone())
            } else if blend == BlendMode::SrcOver {
                let idx = slot.map_or(0usize, |s| s as usize + 1);
                (
                    self.pipelines
                        .get(idx)
                        .ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?
                        .clone(),
                    None,
                )
            } else {
                return Err(FfiError::Backend("shader/blend pipeline missing"));
            };
            self.active_pipe = Some(pso);
            self.active_profile = if slot.is_none() {
                MetalBindProfile::Quad
            } else {
                MetalBindProfile::CustomShader
            };
            self.cur_pipe = None;
            self.multiply_pass2 = pass2;
            self.bound = true;
            Ok(())
        }

        fn end_render_pass(&mut self) -> Result<(), FfiError> {
            if !self.in_pass {
                return Err(FfiError::NoActiveRenderPass);
            }
            self.in_pass = false;
            self.bound = false;
            self.active_target = None;
            self.end_current_encoder()
        }

        fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> {
            if self.in_pass {
                return Err(FfiError::PresentInsideRenderPass);
            }
            Ok(())
        }

        fn finish(&mut self) -> Result<(), FfiError> {
            if self.in_pass {
                Err(FfiError::UnclosedRenderPass)
            } else {
                Ok(())
            }
        }
    }

    // Keep the layer alive through submission, including early errors and an
    // occluded nextDrawable. There may never be a subsequent steady frame.
    struct ResizeTransaction(Retained<CAMetalLayer>);

    impl ResizeTransaction {
        fn begin(layer: &Retained<CAMetalLayer>) -> Option<Self> {
            if !layer.respondsToSelector(sel!(setPresentsWithTransaction:)) {
                return None;
            }
            layer.setPresentsWithTransaction(true);
            Some(Self(layer.clone()))
        }
    }

    impl Drop for ResizeTransaction {
        fn drop(&mut self) {
            self.0.setPresentsWithTransaction(false);
        }
    }

    #[test]
    fn resize_transaction_ends_even_without_another_frame() {
        autoreleasepool(|_| {
            let layer = CAMetalLayer::layer();
            assert!(!layer.presentsWithTransaction());
            {
                let _scope = ResizeTransaction::begin(&layer).expect("transaction API");
                assert!(layer.presentsWithTransaction());
            }
            assert!(!layer.presentsWithTransaction());
        });
    }

    #[derive(Debug)]
    struct MetalSurface {
        ns_view: NonNull<AnyObject>,
        layer: Retained<CAMetalLayer>,
        format: MTLPixelFormat,
        extent: [u32; 2],
        transparent: bool,
        last_present_mode: MetalPresentMode,
        tracker: DrawableTracker,
    }

    #[derive(Debug, Default)]
    struct MetalPost {
        extent: [u32; 2],
        cap: [u32; 2],
        bloom: [Option<Retained<ProtocolObject<dyn MTLTexture>>>; 3],
        output: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
        presented: bool,
    }

    #[derive(Debug, Default)]
    struct MetalSlot {
        cb: Option<MtlCmdBuf>,
        frame: u64,
    }

    /// Process-local shared Metal device + command queue owned by [`SHARED_METAL`] while at least
    /// one [`MetalDevice`] instance is alive in this DLL/bundle.
    #[derive(Debug)]
    struct SharedMetalContext {
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
        adapter_name: String,
        driver_version: String,
        low_power: bool,
        unified: bool,
        vram: u64,
        registry_id: u64,
    }

    impl SharedMetalContext {
        fn create() -> Result<Self, FfiError> {
            autoreleasepool(|_| {
                let device = MTLCreateSystemDefaultDevice()
                    .ok_or(FfiError::NoHardwareAdapter(FallbackReason::NoAdaptersFound))?;
                let raw_name = device.name().to_string();
                let adapter_name = if raw_name.is_empty() {
                    String::from("Metal GPU")
                } else {
                    raw_name
                };
                let low_power = device.isLowPower();
                let unified =
                    device.respondsToSelector(sel!(hasUnifiedMemory)) && device.hasUnifiedMemory();
                let family_label = if device.respondsToSelector(sel!(supportsFamily:)) {
                    const FAMILIES: &[(MTLGPUFamily, &str)] = &[
                        (MTLGPUFamily::Apple9, "Apple9"),
                        (MTLGPUFamily::Apple8, "Apple8"),
                        (MTLGPUFamily::Apple7, "Apple7"),
                        (MTLGPUFamily::Apple6, "Apple6"),
                        (MTLGPUFamily::Apple5, "Apple5"),
                        (MTLGPUFamily::Mac2, "Mac2"),
                    ];
                    FAMILIES
                        .iter()
                        .find(|&&(fam, _)| device.supportsFamily(fam))
                        .map_or("Metal", |&(_, label)| label)
                } else {
                    "Metal"
                };
                let driver_version = if family_label == "Metal" {
                    String::from("Metal")
                } else if unified {
                    format!("Metal {family_label} (Unified)")
                } else if low_power {
                    format!("Metal {family_label} (Integrated)")
                } else {
                    format!("Metal {family_label} (Discrete)")
                };
                let vram = device.recommendedMaxWorkingSetSize().max(256 << 20);
                let registry_id = device.registryID();
                let queue = device
                    .newCommandQueue()
                    .ok_or(FfiError::Backend("Metal newCommandQueue failed"))?;
                Ok(Self {
                    device,
                    queue,
                    adapter_name,
                    driver_version,
                    low_power,
                    unified,
                    vram,
                    registry_id,
                })
            })
        }

        fn adapter_info(&self) -> AdapterInfo {
            let dev_type = if self.unified || self.low_power {
                DeviceType::IntegratedGpu
            } else {
                DeviceType::DiscreteGpu
            };
            AdapterInfo {
                name: self.adapter_name.clone(),
                driver_name: self.driver_version.clone(),
                device_type: dev_type,
                vendor_id: 0x106B,
                device_id: self.registry_id as u32,
                vram_bytes: self.vram,
            }
        }
    }

    static SHARED_METAL: SharedDeviceRegistry<SharedMetalContext> = SharedDeviceRegistry::new();

    /// Full native Metal device owned by `GpuPresenter` on macOS.
    /// Shares the underlying per-DLL `MTLDevice` and `MTLCommandQueue` safely across open editor instances.
    #[derive(Debug)]
    pub struct MetalDevice {
        shared: Arc<SharedMetalContext>,
        sampler: MtlSampler,
        dummy_tex: MtlTex,
        binary_archive: Option<MtlArchive>,
        pipeline_cache_path: Option<PathBuf>,
        pipeline_cache_loaded_bytes: usize,
        pipeline_cache_dirty: bool,
        quad_lib: Option<MtlLib>,
        post_lib: Option<MtlLib>,
        stroke_lib: Option<MtlLib>,
        quad_vs: Option<MtlFn>,
        post_vs: Option<MtlFn>,
        post_fs: Option<MtlFn>,
        stroke_vs: Option<MtlFn>,
        quad_pipes: Vec<(MTLPixelFormat, u32, MtlPso)>,
        stroke_pipes: Vec<(MTLPixelFormat, u32, MtlPso)>,
        stroke_cov_pipe: Option<MtlPso>,
        glyph_bake_pipe: Option<MtlPso>,
        post_pipes: [Option<MtlPso>; 3],
        present_pipes: Vec<(MTLPixelFormat, MtlPso)>,
        shaders: Vec<(u64, MtlLib, MtlFn)>,
        effect_shaders: Vec<(u64, MtlLib, MtlPso)>,
        blended_pipes: Vec<BlendedPipeKey>,
        frame_pipes: Vec<MtlPso>,
        frame_blend_pipes: Vec<BlendPipeEntry>,
        frame_effect_pipes: Vec<MtlPso>,
        slots: [MetalSlot; FRAMES_IN_FLIGHT],
        fx_pools: [effects::MetalFxPool; FRAMES_IN_FLIGHT],
        active_slot: usize,
        done: u64,
        graveyard: Vec<(u64, MtlTex)>,
        staging_buf: Option<MtlBuf>,
        staging_ptr: *mut u8,
        ring_capacity: usize,
        staging_capacity: usize,
        records_buf: Option<MtlBuf>,
        records_capacity: usize,
        records_used: usize,
        atlases: Vec<(MtlTex, AtlasTextureDesc)>,
        glyph_atlas: Option<MtlTex>,
        compute: compute::MetalComputeState,
        #[cfg(feature = "scene3d")]
        scene3d: scene3d::MetalScene3dState,
        target: Option<([u32; 2], MTLPixelFormat, MtlTex)>,
        target_cap: [u32; 2],
        grown_from: Option<([u32; 2], MtlTex)>,
        fresh_target: bool,
        blur: ([u32; 2], Option<MtlTex>),
        post: MetalPost,
        surface: Option<MetalSurface>,
        live_resize: bool,
        config: Option<PresentConfig>,
        ages: PresentAges,
        opaque: bool,
        hdr_until: u64,
        frames: u64,
        direct: bool,
        glyph_bake: Option<(u32, u32, bool)>,
        frame_spec: Option<u32>,
        damage_tiles: [[u32; 4]; 16],
        damage_tiles_len: usize,
        last_gpu_frame: u64,
        last_gpu_ns: Option<u64>,
        device_lost: bool,
        tier_label: &'static str,
    }

    impl MetalDevice {
        pub fn new(filter: &AdapterFilter) -> Result<Self, FfiError> {
            autoreleasepool(|_| Self::init_inner(filter))
        }

        fn init_inner(filter: &AdapterFilter) -> Result<Self, FfiError> {
            let shared = SHARED_METAL.acquire(SharedMetalContext::create)?;
            let info = shared.adapter_info();
            if let HardwareSelection::FallbackToCpu { reason, .. } = filter.select_hardware(&[info])
            {
                return Err(FfiError::NoHardwareAdapter(reason));
            }
            let device = &*shared.device;
            let queue = &*shared.queue;
            let sd = MTLSamplerDescriptor::new();
            sd.setMinFilter(MTLSamplerMinMagFilter::Linear);
            sd.setMagFilter(MTLSamplerMinMagFilter::Linear);
            sd.setSAddressMode(MTLSamplerAddressMode::ClampToEdge);
            sd.setTAddressMode(MTLSamplerAddressMode::ClampToEdge);
            let sampler = device
                .newSamplerStateWithDescriptor(&sd)
                .ok_or(FfiError::Backend("Metal sampler creation failed"))?;
            let dummy_tex = make_tex(device, 1, 1, MTLPixelFormat::RGBA16Float, true)?;
            clear_tex_sync(queue, &dummy_tex)?;
            let cache_path = pipeline_cache_path(shared.registry_id, builtin_shader_fingerprint());
            let (binary_archive, pipeline_cache_loaded_bytes) =
                open_binary_archive(device, cache_path.as_deref());
            let tier_label = if shared.unified {
                "Metal (Apple Silicon Unified)"
            } else if shared.low_power {
                "Metal (Integrated GPU)"
            } else {
                "Metal (Discrete GPU)"
            };
            let compute = compute::MetalComputeState::new(device);
            #[cfg(feature = "scene3d")]
            let scene3d = scene3d::MetalScene3dState::new(device)?;
            // Zero eager MTLLibrary / PSO compilation during device creation (lazy on first frame).
            Ok(Self {
                shared,
                sampler,
                dummy_tex,
                binary_archive,
                pipeline_cache_path: cache_path,
                pipeline_cache_loaded_bytes,
                pipeline_cache_dirty: false,
                quad_lib: None,
                post_lib: None,
                stroke_lib: None,
                quad_vs: None,
                post_vs: None,
                post_fs: None,
                stroke_vs: None,
                quad_pipes: Vec::new(),
                stroke_pipes: Vec::new(),
                stroke_cov_pipe: None,
                glyph_bake_pipe: None,
                post_pipes: [None, None, None],
                present_pipes: Vec::new(),
                shaders: Vec::new(),
                effect_shaders: Vec::new(),
                blended_pipes: Vec::new(),
                frame_pipes: Vec::new(),
                frame_blend_pipes: Vec::new(),
                frame_effect_pipes: Vec::new(),
                slots: core::array::from_fn(|_| MetalSlot::default()),
                fx_pools: core::array::from_fn(|_| effects::MetalFxPool::default()),
                active_slot: 0,
                done: 0,
                graveyard: Vec::new(),
                staging_buf: None,
                staging_ptr: null_mut(),
                ring_capacity: 0,
                staging_capacity: 0,
                records_buf: None,
                records_capacity: 0,
                records_used: 0,
                atlases: Vec::new(),
                glyph_atlas: None,
                compute,
                #[cfg(feature = "scene3d")]
                scene3d,
                target: None,
                target_cap: [0; 2],
                grown_from: None,
                fresh_target: true,
                blur: ([0; 2], None),
                post: MetalPost::default(),
                surface: None,
                live_resize: false,
                config: None,
                ages: PresentAges::default(),
                opaque: false,
                hdr_until: 0,
                frames: 0,
                direct: false,
                glyph_bake: None,
                frame_spec: None,
                damage_tiles: [[0; 4]; 16],
                damage_tiles_len: 0,
                last_gpu_frame: 0,
                last_gpu_ns: None,
                device_lost: false,
                tier_label,
            })
        }

        /// Marks whether the host view is in a live interactive resize (`presentsWithTransaction = YES`).
        pub fn set_live_resize(&mut self, resizing: bool) {
            self.live_resize = resizing;
        }

        #[must_use]
        pub const fn tier_label(&self) -> &'static str {
            self.tier_label
        }
        #[must_use]
        pub fn adapter_name(&self) -> &str {
            &self.shared.adapter_name
        }
        #[must_use]
        pub fn adapter_driver_version(&self) -> &str {
            &self.shared.driver_version
        }
        #[must_use]
        pub fn adapter_memory_mb(&self) -> (u64, u64) {
            let mb = self.shared.vram / (1024 * 1024);
            if self.shared.unified {
                (0, mb)
            } else {
                (mb, 0)
            }
        }
        #[must_use]
        pub fn local_budget_remaining(&self) -> Option<u64> {
            let device = &self.shared.device;
            let limit = device.recommendedMaxWorkingSetSize();
            (limit > 0).then(|| limit.saturating_sub(device.currentAllocatedSize() as u64))
        }
        #[must_use]
        pub fn adapter_pci_ids(&self) -> (u32, u32) {
            (0x106B, self.shared.registry_id as u32)
        }
        #[must_use]
        pub fn swapchain_mode_name(&self) -> &'static str {
            match self.surface.as_ref() {
                Some(s) if s.last_present_mode == MetalPresentMode::Transaction => {
                    "CAMetalLayer/Transaction"
                }
                Some(_) => "CAMetalLayer/Async",
                None => "Metal/Offscreen",
            }
        }
        #[must_use]
        pub const fn compute_capability(&self) -> ComputeCapability {
            self.compute.capability()
        }
        #[must_use]
        pub const fn supports_compute(&self) -> bool {
            self.compute.capability().supported
        }
        #[must_use]
        pub fn has_pending_compute(&self) -> bool {
            self.compute.has_pending()
        }
        #[must_use]
        pub const fn last_gpu_ns(&self) -> Option<u64> {
            self.last_gpu_ns
        }
        #[must_use]
        pub const fn direct(&self) -> bool {
            self.direct
        }
        #[must_use]
        pub const fn is_device_lost(&self) -> bool {
            self.device_lost
        }
        #[must_use]
        pub const fn pipeline_cache_loaded_bytes(&self) -> usize {
            self.pipeline_cache_loaded_bytes
        }
        #[must_use]
        pub fn in_flight_slots(&self) -> usize {
            self.slots.iter().filter(|s| s.cb.is_some()).count()
        }
        #[must_use]
        pub fn atlas_staging_slice(&self, slot: usize) -> (usize, usize) {
            atlas_staging_range(self.ring_capacity, slot)
        }
        #[must_use]
        pub fn compiled_pipeline_count(&self) -> usize {
            self.quad_pipes.len()
                + self.stroke_pipes.len()
                + usize::from(self.stroke_cov_pipe.is_some())
                + usize::from(self.glyph_bake_pipe.is_some())
                + self.post_pipes.iter().filter(|p| p.is_some()).count()
                + self.present_pipes.len()
                + self.blended_pipes.len()
                + self.effect_shaders.len()
        }
        pub fn set_glyph_bake(&mut self, bake: Option<(u32, u32, bool)>) {
            self.glyph_bake = bake;
        }
        pub fn set_frame_spec(&mut self, has_clip: bool, has_stroke_grad: bool) {
            self.frame_spec = Some((u32::from(has_clip) << 1) | (u32::from(has_stroke_grad) << 2));
        }
        pub fn set_damage_tiles(&mut self, tiles: &[[u32; 4]]) {
            let n = tiles.len().min(self.damage_tiles.len());
            self.damage_tiles[..n].copy_from_slice(&tiles[..n]);
            self.damage_tiles_len = n;
        }
        pub fn set_present_config(&mut self, config: Option<PresentConfig>) {
            if self.config != config {
                self.ages.invalidate();
                self.config = config;
            }
        }
        #[must_use]
        pub const fn keeps_target(&self, _viewport: [u32; 2]) -> bool {
            self.target.is_some()
        }

        fn ldr_format(&self) -> Option<MTLPixelFormat> {
            Some(
                self.surface
                    .as_ref()
                    .map_or(MTLPixelFormat::RGBA8Unorm_sRGB, |s| s.format),
            )
        }
        fn needs_hdr(&self, hdr_peak: f32, effects: bool) -> bool {
            let cfg = self
                .config
                .or_else(|| self.surface.is_some().then(PresentConfig::default));
            hdr_peak > 1.0
                || effects
                || cfg.is_none_or(|c| {
                    !c.direct
                        || (c.exposure - 1.0).abs() > 1e-4
                        || (c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold)
                })
        }
        fn frame_format(&self, hdr: bool, changed: bool) -> MTLPixelFormat {
            if !changed && let Some((_, fmt, _)) = self.target {
                return fmt;
            }
            match self.ldr_format() {
                Some(f) if !hdr && self.opaque && self.frames >= self.hdr_until => f,
                _ => MTLPixelFormat::RGBA16Float,
            }
        }
        #[must_use]
        pub fn switches_target(
            &self,
            hdr_peak: f32,
            effects: bool,
            damage: Option<[u32; 4]>,
        ) -> bool {
            let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
            damage.is_some()
                && self.target.as_ref().is_some_and(|(_, fmt, _)| {
                    *fmt != self.frame_format(self.needs_hdr(hdr_peak, effects), changed)
                })
        }

        fn retire(&mut self, tex: Retained<ProtocolObject<dyn MTLTexture>>) {
            if self.frames > self.done {
                self.graveyard.push((self.frames, tex));
            }
        }
        fn drain_graveyard(&mut self) {
            while let Some(i) = self
                .graveyard
                .iter()
                .position(|(last, _)| *last <= self.done)
            {
                let _ = self.graveyard.swap_remove(i);
            }
        }

        fn wait_slot(&mut self, k: usize) -> Result<(), FfiError> {
            let slot = core::mem::take(&mut self.slots[k]);
            let Some(cb) = slot.cb else { return Ok(()) };
            cb.waitUntilCompleted();
            let status = cb.status();
            if cb.respondsToSelector(sel!(GPUStartTime)) && cb.respondsToSelector(sel!(GPUEndTime))
            {
                let t0 = cb.GPUStartTime();
                let t1 = cb.GPUEndTime();
                if t1 > t0 && slot.frame > self.last_gpu_frame {
                    self.last_gpu_ns = Some(((t1 - t0) * 1e9) as u64);
                    self.last_gpu_frame = slot.frame;
                }
            }
            drop(cb);
            self.done = self.done.max(slot.frame);
            self.drain_graveyard();
            if status == MTLCommandBufferStatus::Error {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
                return Err(FfiError::Backend("Metal command buffer execution error"));
            }
            Ok(())
        }

        #[cfg(feature = "scene3d")]
        fn wait_scene3d(&mut self) -> Result<(), FfiError> {
            if let Err(e) = self.scene3d.wait_pending() {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
                return Err(e);
            }
            Ok(())
        }

        pub fn finish(&mut self) -> Result<(), FfiError> {
            let mut first_err = None;
            for k in 0..FRAMES_IN_FLIGHT {
                if let Err(e) = self.wait_slot(k)
                    && first_err.is_none()
                {
                    first_err = Some(e);
                }
            }
            #[cfg(feature = "scene3d")]
            if let Err(e) = self.wait_scene3d()
                && first_err.is_none()
            {
                first_err = Some(e);
            }
            match first_err {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }

        fn ensure_staging(&mut self, len: usize) -> Result<(), FfiError> {
            if len <= self.ring_capacity && self.staging_buf.is_some() {
                return Ok(());
            }
            self.finish()?;
            self.staging_buf = None;
            self.staging_ptr = null_mut();
            self.ring_capacity = 0;
            self.staging_capacity = 0;
            let (ring_cap, total_cap) = staging_layout(len).ok_or(FfiError::AtlasStagingFull {
                required: usize::MAX,
                capacity: 0,
            })?;
            let buf = self
                .shared
                .device
                .newBufferWithLength_options(total_cap, MTLResourceOptions::StorageModeShared)
                .ok_or(FfiError::Backend("Metal staging buffer allocation failed"))?;
            let ptr = buf.contents().as_ptr().cast::<u8>();
            self.staging_buf = Some(buf);
            self.staging_ptr = ptr;
            self.ring_capacity = ring_cap;
            self.staging_capacity = total_cap;
            Ok(())
        }

        fn ensure_records(&mut self, needed: usize) -> Result<(), FfiError> {
            let need = needed.max(256);
            if need <= self.records_capacity && self.records_buf.is_some() {
                return Ok(());
            }
            self.finish()?;
            let cap = need.max(192 * 1024).next_power_of_two();
            let buf = self
                .shared
                .device
                .newBufferWithLength_options(cap, MTLResourceOptions::StorageModePrivate)
                .ok_or(FfiError::Backend(
                    "Metal persistent records buffer allocation failed",
                ))?;
            if let Some(old_buf) = self.records_buf.as_deref()
                && self.records_used > 0
            {
                let cb = self
                    .shared
                    .queue
                    .commandBuffer()
                    .ok_or(FfiError::Backend("Metal commandBuffer failed"))?;
                let blit = cb
                    .blitCommandEncoder()
                    .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))?;
                // SAFETY: `self.records_used <= self.records_capacity <= cap`; both buffers outlive `cb`.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                        old_buf,
                        0,
                        &buf,
                        0,
                        self.records_used,
                    );
                }
                blit.endEncoding();
                cb.commit();
                cb.waitUntilCompleted();
                if cb.status() == MTLCommandBufferStatus::Error {
                    self.device_lost = true;
                    SHARED_METAL.invalidate(&self.shared);
                    return Err(FfiError::Backend("Metal records buffer grow copy failed"));
                }
            }
            self.records_buf = Some(buf);
            self.records_capacity = cap;
            Ok(())
        }

        /// Waits for `slot`'s previous GPU frame so the CPU can safely write into `TripleRingBuffer` slot `slot`.
        pub fn ring_slot_mut(&mut self, len: usize, slot: usize) -> Result<&mut [u8], FfiError> {
            self.ensure_staging(len)?;
            let k = slot % FRAMES_IN_FLIGHT;
            self.active_slot = k;
            self.wait_slot(k)?;
            // SAFETY: `staging_ptr` maps `ring_capacity >= len` writable bytes in shared storage; slot `k` is idle.
            Ok(unsafe { core::slice::from_raw_parts_mut(self.staging_ptr, len) })
        }

        /// Conservative staging access when the caller does not supply a `TripleRingBuffer` slot index:
        /// waits for all in-flight GPU slots so caller slot counters cannot race with `self.frames % 3`.
        pub fn ring_mut(&mut self, len: usize) -> Result<&mut [u8], FfiError> {
            self.ensure_staging(len)?;
            self.finish()?;
            // SAFETY: `staging_ptr` maps `ring_capacity >= len` writable bytes in shared storage; all GPU slots are idle.
            Ok(unsafe { core::slice::from_raw_parts_mut(self.staging_ptr, len) })
        }

        pub fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                let usage = if desc.storage && desc.format.supports_storage_image() {
                    MTLTextureUsage::ShaderRead
                        | MTLTextureUsage::ShaderWrite
                        | MTLTextureUsage::RenderTarget
                } else {
                    MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget
                };
                let tex = make_tex_with_usage(
                    &self.shared.device,
                    desc.width,
                    desc.height,
                    atlas_fmt(desc.format),
                    usage,
                )?;
                clear_tex_sync(&self.shared.queue, &tex)?;
                if let Some(pos) = self.atlases.iter().position(|(_, d)| d.id == desc.id) {
                    let (old, _) = self.atlases.swap_remove(pos);
                    self.retire(old);
                }
                self.atlases.push((tex, desc));
                Ok(())
            })
        }

        pub fn register_compute_pipeline(
            &mut self,
            desc: ComputePipelineDesc,
        ) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                if self.compute.has_pipeline(desc.id) {
                    self.finish()?;
                }
                self.compute.register_pipeline(&self.shared.device, desc)
            })
        }

        pub fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
            if !self.compute.has_pipeline(id) {
                return Ok(());
            }
            self.finish()?;
            autoreleasepool(|_| {
                self.compute.destroy_pipeline(id);
            });
            Ok(())
        }

        pub fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                if self.compute.has_buffer(desc.id) {
                    self.finish()?;
                }
                self.compute.create_buffer(&self.shared.device, desc)
            })
        }

        pub fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
            if !self.compute.has_buffer(id) {
                return Ok(());
            }
            self.finish()?;
            autoreleasepool(|_| {
                self.compute.destroy_buffer(id);
            });
            Ok(())
        }

        fn apply_compute_management(&mut self, op: ComputeOp) -> Result<(), FfiError> {
            match op {
                ComputeOp::RegisterPipeline(desc) => self.register_compute_pipeline(desc),
                ComputeOp::DestroyPipeline(id) => self.destroy_compute_pipeline(id),
                ComputeOp::CreateBuffer(desc) => self.create_compute_buffer(desc),
                ComputeOp::DestroyBuffer(id) => self.destroy_compute_buffer(id),
                ComputeOp::UploadBuffer(_) | ComputeOp::Dispatch(_) => Ok(()),
            }
        }

        pub fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
            if !self.supports_compute() {
                return Err(FfiError::Backend("Metal device lacks compute support"));
            }
            match op {
                ComputeOp::RegisterPipeline(_)
                | ComputeOp::DestroyPipeline(_)
                | ComputeOp::CreateBuffer(_)
                | ComputeOp::DestroyBuffer(_) => self.apply_compute_management(op),
                ComputeOp::UploadBuffer(_) | ComputeOp::Dispatch(_) => {
                    self.compute.push_pending(op)
                }
            }
        }

        pub fn clear_queued_compute(&mut self) {
            self.compute.clear_pending();
        }

        fn execute_compute_batch_sync(
            &mut self,
            ops: &[ComputeOp],
        ) -> Result<Option<u64>, FfiError> {
            if ops.is_empty() {
                return Ok(None);
            }
            self.finish()?;
            autoreleasepool(|_| {
                let Some(cb) = self.shared.queue.commandBuffer() else {
                    self.device_lost = true;
                    SHARED_METAL.invalidate(&self.shared);
                    return Err(FfiError::Backend("Metal commandBuffer failed"));
                };
                self.compute
                    .encode_batch(&self.shared.device, &cb, 0, &self.atlases, ops)?;
                cb.commit();
                cb.waitUntilCompleted();
                if cb.status() == MTLCommandBufferStatus::Error {
                    self.device_lost = true;
                    SHARED_METAL.invalidate(&self.shared);
                    return Err(FfiError::Backend(
                        "Metal compute command buffer execution error",
                    ));
                }
                let mut gpu_ns = None;
                if cb.respondsToSelector(sel!(GPUStartTime))
                    && cb.respondsToSelector(sel!(GPUEndTime))
                {
                    let t0 = cb.GPUStartTime();
                    let t1 = cb.GPUEndTime();
                    if t1 > t0 {
                        gpu_ns = Some(((t1 - t0) * 1e9) as u64);
                    }
                }
                Ok(gpu_ns)
            })
        }

        pub fn execute_compute_ops(
            &mut self,
            ops: Vec<ComputeOp>,
        ) -> Result<Option<u64>, FfiError> {
            if ops.is_empty() {
                return Ok(None);
            }
            if !self.supports_compute() {
                return Err(FfiError::Backend("Metal device lacks compute support"));
            }
            let mut total_ns: Option<u64> = None;
            let mut batch: Vec<ComputeOp> = Vec::new();
            let mut batch_dispatches = 0usize;
            for op in ops {
                match op {
                    ComputeOp::RegisterPipeline(_)
                    | ComputeOp::DestroyPipeline(_)
                    | ComputeOp::CreateBuffer(_)
                    | ComputeOp::DestroyBuffer(_) => {
                        if !batch.is_empty() {
                            if let Some(n) = self.execute_compute_batch_sync(&batch)? {
                                total_ns = Some(total_ns.unwrap_or(0).saturating_add(n));
                            }
                            batch.clear();
                            batch_dispatches = 0;
                        }
                        self.apply_compute_management(op)?;
                    }
                    ComputeOp::UploadBuffer(_) | ComputeOp::Dispatch(_) => {
                        let is_disp = matches!(op, ComputeOp::Dispatch(_));
                        if is_disp && batch_dispatches >= 128 {
                            if let Some(n) = self.execute_compute_batch_sync(&batch)? {
                                total_ns = Some(total_ns.unwrap_or(0).saturating_add(n));
                            }
                            batch.clear();
                            batch_dispatches = 0;
                        }
                        if is_disp {
                            batch_dispatches += 1;
                        }
                        batch.push(op);
                    }
                }
            }
            if !batch.is_empty()
                && let Some(n) = self.execute_compute_batch_sync(&batch)?
            {
                total_ns = Some(total_ns.unwrap_or(0).saturating_add(n));
            }
            Ok(total_ns)
        }

        #[must_use]
        pub fn compute_buffer_bytes(&self) -> (usize, usize) {
            self.compute.buffer_bytes()
        }

        pub fn read_compute_buffer(
            &mut self,
            id: ComputeBufferId,
            offset: u64,
            size: usize,
        ) -> Result<Vec<u8>, FfiError> {
            self.finish()?;
            autoreleasepool(|_| {
                let mut lost = false;
                let res = self.compute.read_buffer(
                    &self.shared.device,
                    &self.shared.queue,
                    id,
                    offset,
                    size,
                    &mut lost,
                );
                if lost {
                    self.device_lost = true;
                    SHARED_METAL.invalidate(&self.shared);
                }
                res
            })
        }

        pub fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
            let (tex, desc) = self
                .atlases
                .iter()
                .find(|(_, d)| d.id == id)
                .map(|(t, d)| (t.clone(), *d))
                .ok_or(FfiError::UnknownAtlas(id))?;
            if desc.format != AtlasFormat::Rgba8Unorm || !desc.storage {
                return Err(FfiError::AtlasFormatMismatch(id));
            }
            self.readback_tex(&tex, [desc.width, desc.height], 4)
        }

        pub fn attach_surface(
            &mut self,
            surface: NativeSurface,
            width: u32,
            height: u32,
        ) -> Result<(), FfiError> {
            self.attach_surface_with_alpha(surface, width, height, false)
        }

        pub fn attach_surface_with_alpha(
            &mut self,
            surface: NativeSurface,
            width: u32,
            height: u32,
            transparent: bool,
        ) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                let NativeSurface::Metal { ns_view } = surface else {
                    return Err(FfiError::Backend("Metal requires NativeSurface::Metal"));
                };
                let view_ptr = NonNull::new(ns_view as *mut AnyObject)
                    .ok_or(FfiError::Backend("null NSView"))?;
                self.detach_surface();
                let layer = CAMetalLayer::layer();
                layer.setDevice(Some(&self.shared.device));
                layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm_sRGB);
                layer.setFramebufferOnly(false);
                layer.setOpaque(!transparent);
                layer.setMaximumDrawableCount(FRAMES_IN_FLIGHT);
                layer.setDisplaySyncEnabled(true);
                // Keep Apple's default drawable timeout so drawable starvation cannot block indefinitely.
                if layer.respondsToSelector(sel!(setPresentsWithTransaction:)) {
                    layer.setPresentsWithTransaction(false);
                }
                layer.setDrawableSize(CoreCGSize::new(f64::from(width), f64::from(height)));
                // SAFETY: caller passed a live `NSView` in `NativeSurface::Metal`.
                let view = unsafe { view_ptr.as_ref() };
                sync_layer_scale(view, &layer);
                // Apple AppKit layer-hosting contract: call `[view setLayer:metalLayer]` BEFORE `[view setWantsLayer:YES]`.
                // SAFETY: `view` is a live `NSView` and `layer` is a live `CAMetalLayer` subclass of `CALayer`.
                unsafe {
                    let _: () = msg_send![view, setLayer: &*layer];
                    let _: () = msg_send![view, setWantsLayer: true];
                }
                self.surface = Some(MetalSurface {
                    ns_view: view_ptr,
                    layer,
                    format: MTLPixelFormat::BGRA8Unorm_sRGB,
                    extent: [width, height],
                    transparent,
                    last_present_mode: MetalPresentMode::Async,
                    tracker: DrawableTracker::default(),
                });
                self.ages.reset(4, [width, height]);
                Ok(())
            })
        }

        pub fn set_surface_transparent(&mut self, transparent: bool) {
            if let Some(s) = self.surface.as_mut()
                && s.transparent != transparent
            {
                s.transparent = transparent;
                s.layer.setOpaque(!transparent);
                self.ages.invalidate();
            }
        }

        pub fn detach_surface(&mut self) {
            autoreleasepool(|_| {
                let _ = self.finish();
                if let Some(s) = self.surface.take() {
                    if s.layer
                        .respondsToSelector(sel!(setPresentsWithTransaction:))
                    {
                        s.layer.setPresentsWithTransaction(false);
                    }
                    // Restore a fresh backing `CALayer` (NEVER `nil`) so `AppKitWindow::present_rgba8`
                    // continues to have a live layer after detaching Metal.
                    // SAFETY: `s.ns_view` was attached as a live `NSView` by the caller and remains valid until detach.
                    let view = unsafe { s.ns_view.as_ref() };
                    let backing = CALayer::layer();
                    backing.setContentsScale(s.layer.contentsScale());
                    sync_layer_scale(view, &backing);
                    backing.setOpaque(!s.transparent);
                    // SAFETY: `view` is a live `NSView`; setting `backing` before `setWantsLayer:YES` follows AppKit contract.
                    unsafe {
                        let _: () = msg_send![view, setLayer: &*backing];
                        let _: () = msg_send![view, setWantsLayer: true];
                    }
                }
            });
        }

        fn ensure_target(
            &mut self,
            extent: [u32; 2],
            format: MTLPixelFormat,
            bloom: bool,
        ) -> Result<(), FfiError> {
            let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), extent.map(u64::from));
            if let Some((e, f, _)) = self.target.as_mut()
                && *f == format
                && vw <= cw
                && vh <= ch
                && 4 * vw * vh >= cw * ch
                && (!bloom || self.target_cap == extent)
            {
                *e = extent;
                return Ok(());
            }
            let cap = if bloom {
                extent
            } else {
                [
                    extent[0].div_ceil(256).max(1) * 256,
                    extent[1].div_ceil(256).max(1) * 256,
                ]
            };
            let tex = make_tex(&self.shared.device, cap[0], cap[1], format, true)?;
            match self.target.replace((extent, format, tex)) {
                Some((pe, pf, pt)) if pf == format => {
                    if let Some((_, stale)) = self.grown_from.replace((pe, pt)) {
                        self.retire(stale);
                    }
                }
                Some((_, _, pt)) => {
                    self.retire(pt);
                    if let Some((_, stale)) = self.grown_from.take() {
                        self.retire(stale);
                    }
                }
                None => {}
            }
            self.target_cap = cap;
            self.fresh_target = true;
            Ok(())
        }

        fn ensure_blur(&mut self, need: [u32; 2]) -> Result<(), FfiError> {
            if self.blur.0[0] >= need[0] && self.blur.0[1] >= need[1] && self.blur.1.is_some() {
                return Ok(());
            }
            let [w, h] = [
                need[0].max(64).next_multiple_of(64),
                need[1].max(64).next_multiple_of(64),
            ];
            let tex = make_tex(&self.shared.device, w, h, MTLPixelFormat::RGBA16Float, true)?;
            if let Some(old) = core::mem::replace(&mut self.blur, ([w, h], Some(tex))).1 {
                self.retire(old);
            }
            Ok(())
        }

        fn ensure_glyph_atlas(
            &mut self,
        ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, FfiError> {
            if let Some(tex) = self.glyph_atlas.as_ref() {
                return Ok(tex.clone());
            }
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            let tex = make_tex(
                &self.shared.device,
                side,
                side,
                MTLPixelFormat::R16Float,
                true,
            )?;
            clear_tex_sync(&self.shared.queue, &tex)?;
            self.glyph_atlas = Some(tex.clone());
            Ok(tex)
        }

        fn ensure_post(&mut self, extent: [u32; 2], bloom: bool) -> Result<(), FfiError> {
            let ([cw, ch], [vw, vh]) = (self.post.cap.map(u64::from), extent.map(u64::from));
            let fits = self.post.output.is_some()
                && vw <= cw
                && vh <= ch
                && 4 * vw * vh >= cw * ch
                && (!bloom || self.post.cap == extent);
            if fits && (!bloom || (self.post.extent == extent && self.post.bloom[0].is_some())) {
                if self.post.extent != extent {
                    self.post.extent = extent;
                    if self.surface.is_none() {
                        self.ages.set_extent(extent);
                    }
                }
                return Ok(());
            }
            if !fits {
                if let Some(old_out) = self.post.output.take() {
                    self.retire(old_out);
                }
                for t in core::mem::take(&mut self.post.bloom).into_iter().flatten() {
                    self.retire(t);
                }
                let cap = if bloom {
                    extent
                } else {
                    [
                        extent[0].div_ceil(256).max(1) * 256,
                        extent[1].div_ceil(256).max(1) * 256,
                    ]
                };
                self.post.output = Some(make_tex(
                    &self.shared.device,
                    cap[0],
                    cap[1],
                    MTLPixelFormat::RGBA8Unorm_sRGB,
                    true,
                )?);
                self.post.extent = extent;
                self.post.cap = cap;
                self.post.presented = false;
                if self.surface.is_none() {
                    self.ages.reset(1, extent);
                }
            } else {
                for t in core::mem::take(&mut self.post.bloom).into_iter().flatten() {
                    self.retire(t);
                }
                self.post.extent = extent;
                if self.surface.is_none() {
                    self.ages.set_extent(extent);
                }
            }
            if bloom && self.post.bloom[0].is_none() {
                let (mut w, mut h) = (extent[0], extent[1]);
                for slot in &mut self.post.bloom {
                    w = (w / 2).max(1);
                    h = (h / 2).max(1);
                    *slot = Some(make_tex(
                        &self.shared.device,
                        w,
                        h,
                        MTLPixelFormat::RGBA16Float,
                        true,
                    )?);
                }
            }
            Ok(())
        }

        // Lazy built-in MTLLibrary & entry-point loaders.
        fn ensure_quad_lib(&mut self) -> Result<(MtlLib, MtlFn), FfiError> {
            if let (Some(lib), Some(vs)) = (self.quad_lib.as_ref(), self.quad_vs.as_ref()) {
                return Ok((lib.clone(), vs.clone()));
            }
            let lib = compile_lib(&self.shared.device, QUAD_MSL_SRC)?;
            let vs = lib_fn_spec(&lib, "vs_main", &[])?;
            self.quad_lib = Some(lib.clone());
            self.quad_vs = Some(vs.clone());
            Ok((lib, vs))
        }

        fn ensure_post_lib(&mut self) -> Result<(MtlLib, MtlFn, MtlFn), FfiError> {
            if let (Some(lib), Some(vs), Some(fs)) = (
                self.post_lib.as_ref(),
                self.post_vs.as_ref(),
                self.post_fs.as_ref(),
            ) {
                return Ok((lib.clone(), vs.clone(), fs.clone()));
            }
            let lib = compile_lib(&self.shared.device, POST_MSL_SRC)?;
            let vs = lib_fn_spec(&lib, "post_vs", &[])?;
            let fs = lib_fn_spec(&lib, "post_fs", &[])?;
            self.post_lib = Some(lib.clone());
            self.post_vs = Some(vs.clone());
            self.post_fs = Some(fs.clone());
            Ok((lib, vs, fs))
        }

        fn ensure_stroke_lib(&mut self) -> Result<(MtlLib, MtlFn), FfiError> {
            if let (Some(lib), Some(vs)) = (self.stroke_lib.as_ref(), self.stroke_vs.as_ref()) {
                return Ok((lib.clone(), vs.clone()));
            }
            let lib = compile_lib(&self.shared.device, STROKE_MSL_SRC)?;
            let vs = lib_fn_spec(&lib, "stroke_vs", &[])?;
            self.stroke_lib = Some(lib.clone());
            self.stroke_vs = Some(vs.clone());
            Ok((lib, vs))
        }

        fn quad_pipe(
            &mut self,
            fmt: MTLPixelFormat,
            spec: u32,
        ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
            if let Some((_, _, p)) = self
                .quad_pipes
                .iter()
                .find(|(f, s, _)| *f == fmt && *s == spec)
            {
                return Ok(p.clone());
            }
            let (lib, vs) = self.ensure_quad_lib()?;
            let fs = lib_fn_spec(&lib, "fs_main", &[(spec & 1) != 0, (spec & 2) != 0])?;
            let pso = make_pso(
                &self.shared.device,
                self.binary_archive.as_deref(),
                &mut self.pipeline_cache_dirty,
                &vs,
                &fs,
                fmt,
                Some((
                    MTLBlendFactor::One,
                    MTLBlendFactor::OneMinusSourceAlpha,
                    MTLBlendOperation::Add,
                )),
            )?;
            self.quad_pipes.push((fmt, spec, pso.clone()));
            Ok(pso)
        }

        fn stroke_pipe(
            &mut self,
            fmt: MTLPixelFormat,
            spec: u32,
        ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
            if let Some((_, _, p)) = self
                .stroke_pipes
                .iter()
                .find(|(f, s, _)| *f == fmt && *s == spec)
            {
                return Ok(p.clone());
            }
            let (lib, vs) = self.ensure_stroke_lib()?;
            let fs = lib_fn_spec(
                &lib,
                "stroke_fs",
                &[(spec & 1) != 0, (spec & 2) != 0, (spec & 4) != 0],
            )?;
            let pso = make_pso(
                &self.shared.device,
                self.binary_archive.as_deref(),
                &mut self.pipeline_cache_dirty,
                &vs,
                &fs,
                fmt,
                Some((
                    MTLBlendFactor::One,
                    MTLBlendFactor::OneMinusSourceAlpha,
                    MTLBlendOperation::Add,
                )),
            )?;
            self.stroke_pipes.push((fmt, spec, pso.clone()));
            Ok(pso)
        }

        fn stroke_cov_pipe(
            &mut self,
        ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
            if let Some(p) = self.stroke_cov_pipe.as_ref() {
                return Ok(p.clone());
            }
            let (lib, vs) = self.ensure_stroke_lib()?;
            let fs = lib_fn_spec(&lib, "stroke_fs", &[false, false, false])?;
            let pso = make_pso(
                &self.shared.device,
                self.binary_archive.as_deref(),
                &mut self.pipeline_cache_dirty,
                &vs,
                &fs,
                MTLPixelFormat::RGBA16Float,
                Some((
                    MTLBlendFactor::One,
                    MTLBlendFactor::One,
                    MTLBlendOperation::Max,
                )),
            )?;
            self.stroke_cov_pipe = Some(pso.clone());
            Ok(pso)
        }

        fn glyph_bake_pipe(
            &mut self,
        ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
            if let Some(p) = self.glyph_bake_pipe.as_ref() {
                return Ok(p.clone());
            }
            let (lib, vs) = self.ensure_quad_lib()?;
            let fs = lib_fn_spec(&lib, "fs_main", &[false, false])?;
            let pso = make_pso(
                &self.shared.device,
                self.binary_archive.as_deref(),
                &mut self.pipeline_cache_dirty,
                &vs,
                &fs,
                MTLPixelFormat::R16Float,
                None,
            )?;
            self.glyph_bake_pipe = Some(pso.clone());
            Ok(pso)
        }

        fn ensure_post_pipes(&mut self, need_over: bool) -> Result<(), FfiError> {
            let need = [true, true, need_over];
            if (0..3).all(|i| !need[i] || self.post_pipes[i].is_some()) {
                return Ok(());
            }
            let (_, vs, fs) = self.ensure_post_lib()?;
            let blends = [
                None,
                Some((
                    MTLBlendFactor::One,
                    MTLBlendFactor::One,
                    MTLBlendOperation::Add,
                )),
                Some((
                    MTLBlendFactor::One,
                    MTLBlendFactor::OneMinusSourceAlpha,
                    MTLBlendOperation::Add,
                )),
            ];
            for i in 0..3 {
                if need[i] && self.post_pipes[i].is_none() {
                    self.post_pipes[i] = Some(make_pso(
                        &self.shared.device,
                        self.binary_archive.as_deref(),
                        &mut self.pipeline_cache_dirty,
                        &vs,
                        &fs,
                        MTLPixelFormat::RGBA16Float,
                        blends[i],
                    )?);
                }
            }
            Ok(())
        }

        fn present_pipe(
            &mut self,
            fmt: MTLPixelFormat,
        ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
            if let Some((_, p)) = self.present_pipes.iter().find(|(f, _)| *f == fmt) {
                return Ok(p.clone());
            }
            let (_, vs, fs) = self.ensure_post_lib()?;
            let pso = make_pso(
                &self.shared.device,
                self.binary_archive.as_deref(),
                &mut self.pipeline_cache_dirty,
                &vs,
                &fs,
                fmt,
                None,
            )?;
            self.present_pipes.push((fmt, pso.clone()));
            Ok(pso)
        }

        fn shader_fn(
            &mut self,
            id: u64,
            msl: &str,
        ) -> Result<Retained<ProtocolObject<dyn MTLFunction>>, FfiError> {
            if let Some((_, _, fs)) = self.shaders.iter().find(|s| s.0 == id) {
                return Ok(fs.clone());
            }
            let lib = compile_lib(&self.shared.device, msl)
                .map_err(|_| FfiError::Backend("custom MSL shader rejected by Metal"))?;
            let fs = lib_fn_spec(&lib, "fs_main", &[])?;
            self.shaders.push((id, lib, fs.clone()));
            Ok(fs)
        }

        #[allow(clippy::too_many_arguments)]
        fn blend_pipe(
            &mut self,
            shader_id: u64,
            msl: Option<&str>,
            fmt: MTLPixelFormat,
            blend: BlendMode,
            uncovered: bool,
            ldr: bool,
            has_clip: bool,
        ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
            let clip = has_clip && shader_id == 0;
            if shader_id == 0 && blend == BlendMode::SrcOver && !uncovered {
                return self.quad_pipe(fmt, quad_spec_flags(ldr, clip));
            }
            if let Some((_, _, _, _, _, pso)) = self.blended_pipes.iter().find(|p| {
                p.0 == shader_id && p.1 == fmt && p.2 == blend && p.3 == uncovered && p.4 == clip
            }) {
                return Ok(pso.clone());
            }
            let (qlib, qvs) = self.ensure_quad_lib()?;
            let fs = match msl {
                Some(src) => self.shader_fn(shader_id, src)?,
                None => lib_fn_spec(&qlib, "fs_main", &[ldr, clip])?,
            };
            let pso = make_pso_att(
                &self.shared.device,
                self.binary_archive.as_deref(),
                &mut self.pipeline_cache_dirty,
                &qvs,
                &fs,
                fmt,
                metal_blend_att(blend, uncovered),
            )
            .map_err(|_| FfiError::Backend("custom Metal blend pipeline failed"))?;
            self.blended_pipes
                .push((shader_id, fmt, blend, uncovered, clip, pso.clone()));
            Ok(pso)
        }

        #[allow(clippy::too_many_arguments)]
        fn prepare_frame_pipes(
            &mut self,
            first: MtlPso,
            fmt: MTLPixelFormat,
            ldr: bool,
            has_clip: bool,
            stream: &CommandStream<'_>,
            shaders: &[GpuShader<'_>],
            out: &mut Vec<MtlPso>,
            out_blends: &mut Vec<BlendPipeEntry>,
        ) -> Result<(), FfiError> {
            out.clear();
            out.push(first);
            out_blends.clear();
            for &cmd in stream.commands() {
                let GpuCommand::BindShader(slot, blend) = cmd else {
                    continue;
                };
                if out_blends.iter().any(|e| e.0 == slot && e.1 == blend) {
                    continue;
                }
                let (id, msl) = match slot {
                    None => (0u64, None),
                    Some(s) => {
                        let sh = shaders
                            .get(s as usize)
                            .ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?;
                        (sh.id, Some(sh.msl))
                    }
                };
                let p1 = self.blend_pipe(id, msl, fmt, blend, false, ldr, has_clip)?;
                let p2 = if blend == BlendMode::Multiply {
                    Some(self.blend_pipe(id, msl, fmt, blend, true, ldr, has_clip)?)
                } else {
                    None
                };
                out_blends.push((slot, blend, p1, p2));
            }
            Ok(())
        }

        fn effect_pipes(
            &mut self,
            shaders: &[GpuShader<'_>],
            out: &mut Vec<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        ) -> Result<(), FfiError> {
            out.clear();
            if shaders.is_empty() {
                return Ok(());
            }
            let (_, post_vs, _) = self.ensure_post_lib()?;
            for sh in shaders {
                if let Some((_, _, pso)) = self.effect_shaders.iter().find(|s| s.0 == sh.id) {
                    out.push(pso.clone());
                    continue;
                }
                let lib = compile_lib(&self.shared.device, sh.msl)
                    .map_err(|_| FfiError::Backend("custom MSL effect shader rejected by Metal"))?;
                let fs = lib_fn_spec(&lib, "effect_fs", &[])?;
                let pso = make_pso(
                    &self.shared.device,
                    self.binary_archive.as_deref(),
                    &mut self.pipeline_cache_dirty,
                    &post_vs,
                    &fs,
                    MTLPixelFormat::RGBA16Float,
                    None,
                )
                .map_err(|_| FfiError::Backend("custom Metal effect pipeline failed"))?;
                self.effect_shaders.push((sh.id, lib, pso.clone()));
                out.push(pso);
            }
            Ok(())
        }

        /// Pre-compiles custom MSL fragment shaders into the persistent `MTLBinaryArchive` and flushes it to disk.
        pub fn warm_shaders(&mut self, shaders: &[(u64, &str)]) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                for &(id, msl) in shaders {
                    if msl.is_empty() {
                        continue;
                    }
                    self.blend_pipe(
                        id,
                        Some(msl),
                        MTLPixelFormat::RGBA16Float,
                        BlendMode::SrcOver,
                        false,
                        false,
                        false,
                    )?;
                }
                self.save_binary_archive();
                Ok(())
            })
        }

        /// Persists the `MTLBinaryArchive` atomically to disk when new pipelines have been added.
        pub fn save_binary_archive(&mut self) {
            let Some(arch) = self.binary_archive.as_deref() else {
                return;
            };
            if !self.pipeline_cache_dirty {
                return;
            }
            autoreleasepool(|_| {
                let Some(path) = self.pipeline_cache_path.as_ref() else {
                    return;
                };
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let tmp = unique_cache_tmp_path(path);
                let Some(url) = file_url(&tmp) else { return };
                if arch.serializeToURL_error(&url).is_ok() {
                    if std::fs::rename(&tmp, path).is_ok() {
                        self.pipeline_cache_dirty = false;
                    } else {
                        let _ = std::fs::remove_file(&tmp);
                    }
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            });
        }

        fn atlas_tex(&self, id: AtlasTextureId) -> &ProtocolObject<dyn MTLTexture> {
            self.atlases
                .iter()
                .find(|(_, d)| d.id == id)
                .map_or(&*self.dummy_tex, |(t, _)| &**t)
        }

        #[allow(clippy::too_many_arguments)]
        pub fn execute(
            &mut self,
            stream: &CommandStream<'_>,
            ssbo: [(usize, usize); 2],
            record_copies: &[(usize, usize, usize)],
            atlas: &[AtlasUploadDesc<'_>],
            clear_color: Option<[f32; 4]>,
            viewport: [u32; 2],
            hdr_peak: f32,
            damage: Option<[u32; 4]>,
            shaders: &[GpuShader<'_>],
            fx: &GpuFrameEffects<'_>,
        ) -> Result<DispatchStats, FfiError> {
            autoreleasepool(|_| {
                self.execute_inner(
                    stream,
                    ssbo,
                    record_copies,
                    atlas,
                    clear_color,
                    viewport,
                    hdr_peak,
                    damage,
                    shaders,
                    fx,
                )
            })
        }

        #[allow(clippy::too_many_arguments)]
        fn execute_inner(
            &mut self,
            stream: &CommandStream<'_>,
            ssbo: [(usize, usize); 2],
            record_copies: &[(usize, usize, usize)],
            atlas: &[AtlasUploadDesc<'_>],
            clear_color: Option<[f32; 4]>,
            viewport: [u32; 2],
            hdr_peak: f32,
            damage: Option<[u32; 4]>,
            shaders: &[GpuShader<'_>],
            fx: &GpuFrameEffects<'_>,
        ) -> Result<DispatchStats, FfiError> {
            let max_ring = ssbo
                .iter()
                .map(|&(o, l)| o + l)
                .chain(record_copies.iter().map(|&(s, _, l)| s + l))
                .max()
                .unwrap_or(0);
            self.ensure_staging(max_ring)?;
            let max_records = record_copies
                .iter()
                .map(|&(_, d, l)| d + l)
                .max()
                .unwrap_or(0);
            self.ensure_records(max_records)?;
            let config = self
                .config
                .or_else(|| self.surface.is_some().then(PresentConfig::default));
            let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
            let has_fx = !fx.is_empty()
                || stream
                    .commands()
                    .iter()
                    .any(|c| matches!(c, GpuCommand::BackdropBlur(_) | GpuCommand::PushLayer(_)));
            let effects = !shaders.is_empty()
                || has_fx
                || stream
                    .commands()
                    .iter()
                    .any(|c| matches!(c, GpuCommand::BindShader(_, _)));
            if damage.is_none() {
                self.opaque = clear_color.is_some_and(|c| c[3] >= 1.0);
            }
            let hdr = self.needs_hdr(hdr_peak, effects);
            if hdr && changed {
                self.hdr_until = self.frames + HDR_HOLD;
            }
            let format = self.frame_format(hdr, changed);
            let bloom =
                config.is_some_and(|c| c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold);
            if self.switches_target(hdr_peak, effects, damage) {
                return Err(FfiError::NeedsFullFrame);
            }
            self.ensure_target(viewport, format, bloom)?;
            let ldr = format != MTLPixelFormat::RGBA16Float;
            let k = self.active_slot % FRAMES_IN_FLIGHT;
            self.wait_slot(k)?;
            if has_fx {
                self.fx_pools[k].reset_frame();
            }

            let mut has_stroke = false;
            let mut scratch_need: Option<[u32; 2]> = None;
            for c in stream.commands() {
                if let GpuCommand::DrawStroke(s) = c {
                    has_stroke = true;
                    if s.union {
                        let e = stroke_window_extent(s.window);
                        if e[0] > 0 && e[1] > 0 {
                            scratch_need = Some(match scratch_need {
                                Some(a) => [a[0].max(e[0]), a[1].max(e[1])],
                                None => e,
                            });
                        }
                    }
                }
            }
            if let Some(need) = scratch_need {
                self.ensure_blur(need)?;
            }
            let glyph_bake = self.glyph_bake.take();
            let glyph_tex = if glyph_bake.is_some() {
                Some(self.ensure_glyph_atlas()?)
            } else {
                self.glyph_atlas.clone()
            };
            let frame_spec = consume_frame_spec(&mut self.frame_spec);
            let has_clip = (frame_spec & 2) != 0;
            let has_stroke_grad = (frame_spec & 4) != 0;
            let first = self.quad_pipe(format, quad_spec_flags(ldr, has_clip))?;
            let stroke_direct = if has_stroke {
                Some(self.stroke_pipe(format, stroke_spec_flags(ldr, has_clip, has_stroke_grad))?)
            } else {
                None
            };
            let stroke_cov = if scratch_need.is_some() {
                Some(self.stroke_cov_pipe()?)
            } else {
                None
            };
            let glyph_bake_pipe = if glyph_bake.is_some() {
                Some(self.glyph_bake_pipe()?)
            } else {
                None
            };
            if bloom || has_fx {
                self.ensure_post_pipes(has_fx)?;
            }

            let mut pipelines = core::mem::take(&mut self.frame_pipes);
            let mut blend_pipes = core::mem::take(&mut self.frame_blend_pipes);
            let mut eff_pipes = core::mem::take(&mut self.frame_effect_pipes);
            let prep = self
                .prepare_frame_pipes(
                    first,
                    format,
                    ldr,
                    has_clip,
                    stream,
                    shaders,
                    &mut pipelines,
                    &mut blend_pipes,
                )
                .and_then(|()| self.effect_pipes(fx.effect_shaders, &mut eff_pipes));
            if let Err(e) = prep {
                self.frame_pipes = pipelines;
                self.frame_blend_pipes = blend_pipes;
                self.frame_effect_pipes = eff_pipes;
                return Err(e);
            }

            let mut drawable: Option<Retained<ProtocolObject<dyn CAMetalDrawable>>> = None;
            let mut present_tex: Option<Retained<ProtocolObject<dyn MTLTexture>>> = None;
            let mut present_fmt = MTLPixelFormat::RGBA8Unorm_sRGB;
            let mut present_ext = viewport;
            let mut present_img_idx = 0usize;
            let mut transaction = None;
            if config.is_some() && changed {
                if let Some(surf) = self.surface.as_mut() {
                    let extent_changed = surf.extent != viewport;
                    // SAFETY: `surf.ns_view` was attached as a live `NSView` and stays valid until `detach_surface`.
                    let view = unsafe { surf.ns_view.as_ref() };
                    if extent_changed {
                        surf.layer.setDrawableSize(CoreCGSize::new(
                            f64::from(viewport[0]),
                            f64::from(viewport[1]),
                        ));
                        sync_layer_scale(view, &surf.layer);
                        surf.extent = viewport;
                        surf.tracker.reset();
                        self.ages.reset(4, viewport);
                    }
                    let mode = resolve_present_mode(
                        extent_changed,
                        self.live_resize,
                        view_in_live_resize(view),
                    );
                    if mode == MetalPresentMode::Transaction {
                        transaction = ResizeTransaction::begin(&surf.layer);
                    }
                    if let Some(d) = surf.layer.nextDrawable() {
                        let tex = d.texture();
                        let tex_addr = Retained::as_ptr(&tex) as usize;
                        let (idx, evicted) = surf.tracker.slot_for(tex_addr);
                        present_img_idx = idx;
                        if evicted {
                            self.ages.invalidate();
                        }
                        present_tex = Some(tex);
                        present_fmt = surf.format;
                        present_ext = surf.extent;
                        drawable = Some(d);
                    } else {
                        // Drawable unavailable (window occluded/minimized): mark all drawables stale so next present recovers.
                        self.ages.invalidate();
                    }
                } else {
                    self.ensure_post(viewport, bloom)?;
                    present_tex = self.post.output.clone();
                    present_fmt = MTLPixelFormat::RGBA8Unorm_sRGB;
                }
                if bloom {
                    self.ensure_post(viewport, true)?;
                }
            }

            let Some(cb) = self.shared.queue.commandBuffer() else {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
                self.frame_pipes = pipelines;
                self.frame_blend_pipes = blend_pipes;
                self.frame_effect_pipes = eff_pipes;
                return Err(FfiError::Backend("Metal commandBuffer failed"));
            };
            if self.compute.has_pending() {
                let ops = self.compute.take_pending();
                if let Err(e) =
                    self.compute
                        .encode_batch(&self.shared.device, &cb, k, &self.atlases, &ops)
                {
                    self.frame_pipes = pipelines;
                    self.frame_blend_pipes = blend_pipes;
                    self.frame_effect_pipes = eff_pipes;
                    return Err(e);
                }
            }
            let tgt_tex = self
                .target
                .as_ref()
                .map(|(_, _, t)| t.clone())
                .ok_or(FfiError::Backend("missing Metal target"))?;
            if self.fresh_target {
                if let Some(([ow, oh], old_tex)) = self.grown_from.as_ref() {
                    if *ow < viewport[0] || *oh < viewport[1] {
                        clear_tex_in_cb(&cb, &tgt_tex)?;
                    }
                    if let Some(blit) = cb.blitCommandEncoder() {
                        let sz = MetalSize {
                            width: (*ow).min(viewport[0]) as usize,
                            height: (*oh).min(viewport[1]) as usize,
                            depth: 1,
                        };
                        let z = MetalOrigin { x: 0, y: 0, z: 0 };
                        // SAFETY: `sz` is bounded by both `old_tex` and `tgt_tex` dimensions.
                        unsafe {
                            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                                old_tex, 0, 0, z, sz, &tgt_tex, 0, 0, z,
                            );
                        }
                        blit.endEncoding();
                    }
                } else if damage.is_some() || clear_color.is_none() {
                    clear_tex_in_cb(&cb, &tgt_tex)?;
                }
            }
            // GPU-timeline copy for persistent record uploads (no CPU/GPU race across 3 in-flight frames).
            let staging_buf = self
                .staging_buf
                .as_deref()
                .ok_or(FfiError::Backend("Metal staging buffer missing"))?;
            if record_copies.iter().any(|&(_, _, l)| l > 0) {
                let Some(records_buf) = self.records_buf.as_deref() else {
                    self.frame_pipes = pipelines;
                    self.frame_blend_pipes = blend_pipes;
                    self.frame_effect_pipes = eff_pipes;
                    return Err(FfiError::Backend("Metal records buffer missing"));
                };
                let Some(blit) = cb.blitCommandEncoder() else {
                    self.frame_pipes = pipelines;
                    self.frame_blend_pipes = blend_pipes;
                    self.frame_effect_pipes = eff_pipes;
                    return Err(FfiError::Backend("Metal blitCommandEncoder failed"));
                };
                for &(src, dst, len) in record_copies {
                    if len > 0 {
                        // SAFETY: `src + len <= ring_capacity` and `dst + len <= records_capacity` ensured above.
                        unsafe {
                            blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                                staging_buf,
                                src,
                                records_buf,
                                dst,
                                len,
                            );
                        }
                    }
                }
                blit.endEncoding();
            }

            let mut fx_pool = core::mem::take(&mut self.fx_pools[k]);
            let ramp_tex = self.atlas_tex(AtlasTextureId::COLOR_RAMP);
            let glyph_slot: &ProtocolObject<dyn MTLTexture> =
                glyph_tex.as_deref().unwrap_or(&*self.dummy_tex);
            let tex_slots = [
                self.atlas_tex(AtlasTextureId::GLYPH_CURVES),
                ramp_tex,
                self.blur.1.as_deref().unwrap_or(&*self.dummy_tex),
                self.atlas_tex(AtlasTextureId::IMAGES),
                self.atlas_tex(AtlasTextureId::SHADER_DATA),
                glyph_slot,
            ];
            let (atlas_off, atlas_end) = atlas_staging_range(self.ring_capacity, k);
            let ctx = MetalTypedContext {
                target: tgt_tex.clone(),
                target_extent: viewport,
                staging_buf,
                records_buf: self.records_buf.as_deref(),
                ssbo,
                atlas_staging_offset: atlas_off,
                atlas_staging_end: atlas_end,
                sampler: &self.sampler,
                dummy_tex: &self.dummy_tex,
                tex_slots,
                blur_scratch: self.blur.1.as_deref(),
                blur_extent: self.blur.0,
                stroke_direct: stroke_direct.as_deref(),
                stroke_cov: stroke_cov.as_deref(),
                has_stroke_grad,
            };
            let mut exec = MetalTypedExecutor::new(
                &cb,
                &pipelines,
                &blend_pipes,
                self.staging_ptr,
                self.ring_capacity,
                &self.atlases,
                ctx,
            );
            if let (Some((first_p, count_p, clear_p)), Some(gt), Some(bp)) =
                (glyph_bake, glyph_tex.as_deref(), glyph_bake_pipe.as_deref())
            {
                exec.glyph_bake = Some((gt, bp, first_p, count_p, clear_p));
            }
            if has_fx {
                exec.mfx = Some(effects::MetalFx {
                    device: &self.shared.device,
                    cb: &cb,
                    pool: &mut fx_pool,
                    post_pipes: [
                        self.post_pipes[0].as_deref(),
                        self.post_pipes[1].as_deref(),
                        self.post_pipes[2].as_deref(),
                    ],
                    effect_pipes: &eff_pipes,
                    staging_buf: self.staging_buf.as_deref(),
                    styles_off: ssbo[1].0,
                    sampler: &self.sampler,
                    ramp_tex,
                    dummy_tex: &self.dummy_tex,
                    fx: *fx,
                });
            }
            // SAFETY: `staging_ptr` maps `ring_capacity` bytes in shared storage.
            let ring = unsafe { core::slice::from_raw_parts(self.staging_ptr, self.ring_capacity) };
            let stats = dispatch_stream(&mut exec, stream, ring, atlas, clear_color, SurfaceId(0));
            drop(exec);
            self.fx_pools[k] = fx_pool;
            self.frame_pipes = pipelines;
            self.frame_blend_pipes = blend_pipes;
            self.frame_effect_pipes = eff_pipes;
            let damage_tiles_len = core::mem::take(&mut self.damage_tiles_len);
            let stats = match stats {
                Ok(s) => s,
                Err(e) => {
                    self.ages.invalidate();
                    return Err(e);
                }
            };

            if let Some(cfg) = config
                && let Some(ptex) = present_tex.as_deref()
            {
                if bloom || present_ext != viewport {
                    self.ages.invalidate();
                }
                let area = if present_ext == viewport {
                    self.ages.present(present_img_idx, damage)
                } else {
                    [0, 0, present_ext[0], present_ext[1]]
                };
                let mut copy_tiles_buf = [[0u32; 4]; 16];
                let copy_tiles_n = if !bloom
                    && present_ext == viewport
                    && damage == Some(area)
                    && damage_tiles_len > 0
                    && (self.surface.is_some() || self.post.presented)
                {
                    clamp_damage_tiles(
                        &self.damage_tiles[..damage_tiles_len],
                        viewport,
                        &mut copy_tiles_buf,
                    )
                } else {
                    0
                };
                let copy_tiles = &copy_tiles_buf[..copy_tiles_n];
                if ldr && present_ext == viewport {
                    let fallback = [if area[2] > 0 && area[3] > 0 {
                        area
                    } else {
                        [0, 0, viewport[0], viewport[1]]
                    }];
                    let rects: &[[u32; 4]] = if !copy_tiles.is_empty() {
                        copy_tiles
                    } else {
                        &fallback
                    };
                    if let Some(blit) = cb.blitCommandEncoder() {
                        for &[ax, ay, aw, ah] in rects {
                            let (w, h) = (
                                aw.min(viewport[0].saturating_sub(ax)),
                                ah.min(viewport[1].saturating_sub(ay)),
                            );
                            if w == 0 || h == 0 {
                                continue;
                            }
                            let orig = MetalOrigin {
                                x: ax as usize,
                                y: ay as usize,
                                z: 0,
                            };
                            let sz = MetalSize {
                                width: w as usize,
                                height: h as usize,
                                depth: 1,
                            };
                            // SAFETY: `orig + sz` is clamped to `viewport == present_ext`.
                            unsafe {
                                blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                                    &tgt_tex, 0, 0, orig, sz, ptex, 0, 0, orig,
                                );
                            }
                        }
                        blit.endEncoding();
                    }
                } else {
                    self.record_post(
                        &cb,
                        cfg,
                        bloom,
                        &tgt_tex,
                        viewport,
                        ptex,
                        present_fmt,
                        present_ext,
                        area,
                        copy_tiles,
                    )?;
                }
            }
            if let Some(d) = drawable.as_deref() {
                let mode = if transaction.is_some() {
                    // Apple CAMetalLayer.presentsWithTransaction contract: commit, waitUntilScheduled, then present drawable.
                    cb.commit();
                    cb.waitUntilScheduled();
                    d.present();
                    MetalPresentMode::Transaction
                } else {
                    cb.presentDrawable(ProtocolObject::from_ref(d));
                    cb.commit();
                    MetalPresentMode::Async
                };
                if let Some(surface) = &mut self.surface {
                    surface.last_present_mode = mode;
                }
            } else {
                if config.is_some() && changed && self.surface.is_none() {
                    self.post.presented = true;
                }
                cb.commit();
            }
            drop(transaction);
            self.frames += 1;
            self.slots[k] = MetalSlot {
                cb: Some(cb),
                frame: self.frames,
            };
            self.active_slot = (k + 1) % FRAMES_IN_FLIGHT;
            if let Some((_, old_tex)) = self.grown_from.take() {
                self.retire(old_tex);
            }
            self.records_used = self.records_used.max(max_records);
            self.fresh_target = false;
            self.direct = ldr;
            Ok(stats)
        }

        #[allow(clippy::too_many_arguments)]
        fn record_post(
            &mut self,
            cb: &ProtocolObject<dyn MTLCommandBuffer>,
            cfg: PresentConfig,
            bloom: bool,
            tgt_tex: &ProtocolObject<dyn MTLTexture>,
            viewport: [u32; 2],
            out_tex: &ProtocolObject<dyn MTLTexture>,
            out_fmt: MTLPixelFormat,
            ext: [u32; 2],
            area: [u32; 4],
            copy_tiles: &[[u32; 4]],
        ) -> Result<(), FfiError> {
            let mut bloom_src: Retained<ProtocolObject<dyn MTLTexture>> = self.dummy_tex.clone();
            if bloom {
                let mut dims = [[0u32; 2]; 3];
                let (mut w, mut h) = (ext[0], ext[1]);
                for d in &mut dims {
                    w = (w / 2).max(1);
                    h = (h / 2).max(1);
                    *d = [w, h];
                }
                let p0 = self.post_pipes[0]
                    .clone()
                    .ok_or(FfiError::Backend("Metal post pipeline 0 missing"))?;
                let p1 = self.post_pipes[1]
                    .clone()
                    .ok_or(FfiError::Backend("Metal post pipeline 1 missing"))?;
                let bloom_tex = [
                    self.post.bloom[0]
                        .clone()
                        .ok_or(FfiError::Backend("Metal bloom texture 0 missing"))?,
                    self.post.bloom[1]
                        .clone()
                        .ok_or(FfiError::Backend("Metal bloom texture 1 missing"))?,
                    self.post.bloom[2]
                        .clone()
                        .ok_or(FfiError::Backend("Metal bloom texture 2 missing"))?,
                ];
                let mut src: &ProtocolObject<dyn MTLTexture> = tgt_tex;
                for (i, &d) in dims.iter().enumerate() {
                    let push = [
                        1.0 / d[0] as f32,
                        1.0 / d[1] as f32,
                        if i == 0 { 0.0 } else { 1.0 },
                        cfg.bloom_threshold,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                    ];
                    self.post_pass_rects(
                        cb,
                        &bloom_tex[i],
                        d,
                        &[[0, 0, d[0], d[1]]],
                        &p0,
                        src,
                        &self.dummy_tex,
                        push,
                        false,
                    )?;
                    src = &bloom_tex[i];
                }
                for i in (0..2).rev() {
                    let d = dims[i];
                    let push = [
                        1.0 / d[0] as f32,
                        1.0 / d[1] as f32,
                        2.0,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                    ];
                    self.post_pass_rects(
                        cb,
                        &bloom_tex[i],
                        d,
                        &[[0, 0, d[0], d[1]]],
                        &p1,
                        &bloom_tex[i + 1],
                        &self.dummy_tex,
                        push,
                        true,
                    )?;
                }
                bloom_src = bloom_tex[0].clone();
            }
            let pipe = self.present_pipe(out_fmt)?;
            let srgb_hw = out_fmt == MTLPixelFormat::RGBA8Unorm_sRGB
                || out_fmt == MTLPixelFormat::BGRA8Unorm_sRGB;
            let uv_scale = present_uv_scale(viewport, self.target_cap, ext);
            let is_post_out = self
                .post
                .output
                .as_deref()
                .is_some_and(|p| core::ptr::eq(out_tex, p));
            let premul = !is_post_out && self.surface.as_ref().is_some_and(|s| s.transparent);
            let push = [
                uv_scale[0],
                uv_scale[1],
                3.0,
                if premul { 1.0 } else { 0.0 },
                if bloom { cfg.bloom_intensity } else { 0.0 },
                cfg.exposure,
                if cfg.dither { 1.0 / 255.0 } else { 0.0 },
                if srgb_hw { 0.0 } else { 1.0 },
            ];
            let fallback = [if area[2] > 0 && area[3] > 0 {
                area
            } else {
                [0, 0, ext[0], ext[1]]
            }];
            let rects: &[[u32; 4]] = if !copy_tiles.is_empty() {
                copy_tiles
            } else {
                &fallback
            };
            let load = !copy_tiles.is_empty() || fallback[0] != [0, 0, ext[0], ext[1]];
            self.post_pass_rects(
                cb, out_tex, ext, rects, &pipe, tgt_tex, &bloom_src, push, load,
            )
        }

        #[allow(clippy::too_many_arguments)]
        fn post_pass_rects(
            &self,
            cb: &ProtocolObject<dyn MTLCommandBuffer>,
            dst: &ProtocolObject<dyn MTLTexture>,
            [w, h]: [u32; 2],
            rects: &[[u32; 4]],
            pipe: &ProtocolObject<dyn MTLRenderPipelineState>,
            src: &ProtocolObject<dyn MTLTexture>,
            bloom: &ProtocolObject<dyn MTLTexture>,
            push: [f32; 8],
            load: bool,
        ) -> Result<(), FfiError> {
            let has_rect = rects.iter().any(|&[sx, sy, sw, sh]| {
                sw.min(w.saturating_sub(sx)) > 0 && sh.min(h.saturating_sub(sy)) > 0
            });
            if !has_rect {
                return Ok(());
            }
            let rpd = MTLRenderPassDescriptor::renderPassDescriptor();
            // SAFETY: color attachment index 0 is always valid on `MTLRenderPassDescriptor`.
            let att0 = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
            att0.setTexture(Some(dst));
            att0.setLoadAction(if load {
                MTLLoadAction::Load
            } else {
                MTLLoadAction::DontCare
            });
            att0.setStoreAction(MTLStoreAction::Store);
            let enc = cb
                .renderCommandEncoderWithDescriptor(&rpd)
                .ok_or(FfiError::Backend("Metal post render encoder failed"))?;
            enc.setViewport(MetalViewport {
                originX: 0.0,
                originY: 0.0,
                width: f64::from(w),
                height: f64::from(h),
                znear: 0.0,
                zfar: 1.0,
            });
            enc.setRenderPipelineState(pipe);
            // SAFETY: `push` is a 32-byte `[f32; 8]` copied immediately into the command encoder.
            unsafe {
                enc.setFragmentBytes_length_atIndex(
                    NonNull::from(&push).cast(),
                    core::mem::size_of_val(&push),
                    0,
                );
            }
            if let Some(staging_buf) = self.staging_buf.as_deref() {
                // SAFETY: `staging_buf` outlives the command buffer.
                unsafe {
                    enc.setFragmentBuffer_offset_atIndex(Some(staging_buf), 0, 1);
                }
            }
            // SAFETY: all bound textures and sampler outlive the command buffer.
            unsafe {
                enc.setFragmentTexture_atIndex(Some(src), 0);
                enc.setFragmentTexture_atIndex(Some(bloom), 1);
                enc.setFragmentTexture_atIndex(Some(&self.dummy_tex), 2);
                enc.setFragmentSamplerState_atIndex(Some(&self.sampler), 0);
            }
            let mut last_scissor: Option<[usize; 4]> = None;
            for &[sx, sy, sw, sh] in rects {
                let (rw, rh) = (sw.min(w.saturating_sub(sx)), sh.min(h.saturating_sub(sy)));
                if rw == 0 || rh == 0 {
                    continue;
                }
                let sc = [sx as usize, sy as usize, rw as usize, rh as usize];
                if last_scissor != Some(sc) {
                    enc.setScissorRect(MetalScissorRect {
                        x: sc[0],
                        y: sc[1],
                        width: sc[2],
                        height: sc[3],
                    });
                    last_scissor = Some(sc);
                }
                // SAFETY: fullscreen triangle draws 3 vertices.
                unsafe {
                    enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
                }
            }
            enc.endEncoding();
            Ok(())
        }

        /// Reads back `w x h` pixels (`bpp` bytes/pixel) from a `Private` texture via a shared staging blit.
        fn readback_tex(
            &mut self,
            tex: &ProtocolObject<dyn MTLTexture>,
            [w, h]: [u32; 2],
            bpp: usize,
        ) -> Result<Vec<u8>, FfiError> {
            self.finish()?;
            autoreleasepool(|_| {
                let row = (w as usize) * bpp;
                let total = row * (h as usize);
                if total == 0 {
                    return Ok(Vec::new());
                }
                let buf = self
                    .shared
                    .device
                    .newBufferWithLength_options(total, MTLResourceOptions::StorageModeShared)
                    .ok_or(FfiError::Backend(
                        "Metal readback staging buffer allocation failed",
                    ))?;
                let cb = self
                    .shared
                    .queue
                    .commandBuffer()
                    .ok_or(FfiError::Backend("Metal commandBuffer failed"))?;
                let blit = cb
                    .blitCommandEncoder()
                    .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))?;
                let orig = MetalOrigin { x: 0, y: 0, z: 0 };
                let sz = MetalSize {
                    width: w as usize,
                    height: h as usize,
                    depth: 1,
                };
                // SAFETY: `buf` holds `total == row * h` bytes and `sz` matches the texture region.
                unsafe {
                    blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                        tex, 0, 0, orig, sz, &buf, 0, row, total,
                    );
                }
                blit.endEncoding();
                cb.commit();
                cb.waitUntilCompleted();
                if cb.status() == MTLCommandBufferStatus::Error {
                    self.device_lost = true;
                    return Err(FfiError::Backend("Metal texture readback blit failed"));
                }
                let ptr = buf.contents().as_ptr().cast::<u8>();
                // SAFETY: GPU completed the blit above; `ptr` holds `total` readable bytes.
                Ok(unsafe { core::slice::from_raw_parts(ptr, total) }.to_vec())
            })
        }

        /// Reads back the linear RGBA16F offscreen target (macOS GPU-vs-CPU parity oracle).
        pub fn read_target_linear(
            &mut self,
            viewport: [u32; 2],
        ) -> Result<Vec<[f32; 4]>, FfiError> {
            let (fmt, tex) = self
                .target
                .as_ref()
                .map(|(_, f, t)| (*f, t.clone()))
                .ok_or(FfiError::Backend("no Metal render target"))?;
            if fmt != MTLPixelFormat::RGBA16Float {
                return Err(FfiError::Backend("Metal target is not RGBA16Float"));
            }
            let raw = self.readback_tex(&tex, viewport, 8)?;
            Ok(raw
                .as_chunks::<8>()
                .0
                .iter()
                .map(|px| {
                    [
                        f16_to_f32(u16::from_le_bytes([px[0], px[1]])),
                        f16_to_f32(u16::from_le_bytes([px[2], px[3]])),
                        f16_to_f32(u16::from_le_bytes([px[4], px[5]])),
                        f16_to_f32(u16::from_le_bytes([px[6], px[7]])),
                    ]
                })
                .collect())
        }

        /// Reads back the RGBA8 offscreen present image (macOS GPU-vs-CPU parity oracle).
        pub fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
            let Some(out) = self.post.output.clone() else {
                return Err(FfiError::Backend("no Metal offscreen present output"));
            };
            if !self.post.presented {
                return Err(FfiError::Backend("no Metal offscreen present output"));
            }
            self.readback_tex(&out, self.post.extent, 4)
        }
    }

    #[cfg(feature = "scene3d")]
    impl Scene3dExecutor for MetalDevice {
        fn scene3d_capability(&self) -> Scene3dCapability {
            self.scene3d.capability()
        }

        fn create_scene3d_target(
            &mut self,
            desc: Scene3dTargetDesc,
        ) -> Result<AtlasTextureId, FfiError> {
            autoreleasepool(|_| {
                let target = self.scene3d.allocate_target(&self.shared.device, desc)?;
                clear_tex_sync(&self.shared.queue, &target.resolved_color)?;
                let atlas_tex = target.resolved_color.clone();
                if let Some(old) = self.scene3d.insert_target(target) {
                    if let Some(pos) = self.atlases.iter().position(|(tex, d)| {
                        d.id == old.desc.color_atlas_id
                            && core::ptr::eq(
                                Retained::as_ptr(tex),
                                Retained::as_ptr(&old.resolved_color),
                            )
                    }) {
                        let (tex, _) = self.atlases.swap_remove(pos);
                        self.retire(tex);
                    }
                    self.retire(old.resolved_color);
                    if let Some(msaa) = old.msaa_color {
                        self.retire(msaa);
                    }
                    if let Some(depth) = old.depth {
                        self.retire(depth);
                    }
                }
                if let Some(pos) = self
                    .atlases
                    .iter()
                    .position(|(_, d)| d.id == desc.color_atlas_id)
                {
                    let (old, _) = self.atlases.swap_remove(pos);
                    self.retire(old);
                }
                self.atlases.push((
                    atlas_tex,
                    AtlasTextureDesc {
                        id: desc.color_atlas_id,
                        format: desc.color_format.to_atlas_format(),
                        width: desc.width,
                        height: desc.height,
                        storage: false,
                    },
                ));
                Ok(desc.color_atlas_id)
            })
        }

        fn destroy_scene3d_target(&mut self, id: Scene3dTargetId) {
            autoreleasepool(|_| {
                if let Some(old) = self.scene3d.remove_target(id) {
                    if let Some(pos) = self.atlases.iter().position(|(tex, d)| {
                        d.id == old.desc.color_atlas_id
                            && core::ptr::eq(
                                Retained::as_ptr(tex),
                                Retained::as_ptr(&old.resolved_color),
                            )
                    }) {
                        let (tex, _) = self.atlases.swap_remove(pos);
                        self.retire(tex);
                    }
                    self.retire(old.resolved_color);
                    if let Some(msaa) = old.msaa_color {
                        self.retire(msaa);
                    }
                    if let Some(depth) = old.depth {
                        self.retire(depth);
                    }
                }
            });
        }

        fn target_color_atlas_id(&self, id: Scene3dTargetId) -> Option<AtlasTextureId> {
            self.scene3d.target_color_atlas_id(id)
        }

        fn create_mesh_buffer(&mut self, desc: MeshBufferDesc) -> Result<(), FfiError> {
            self.scene3d.create_mesh_buffer(&self.shared.device, desc)
        }

        fn destroy_mesh_buffer(&mut self, id: MeshBufferId) {
            self.scene3d.destroy_mesh_buffer(id);
        }

        fn upload_mesh_buffer(&mut self, upload: Scene3dBufferUpload<'_>) -> Result<(), FfiError> {
            self.wait_scene3d()?;
            self.scene3d.upload_mesh_buffer(upload)
        }

        fn register_scene3d_pipeline(&mut self, desc: Scene3dPipelineDesc) -> Result<(), FfiError> {
            self.scene3d.register_pipeline(&self.shared.device, &desc)
        }

        fn destroy_scene3d_pipeline(&mut self, id: Scene3dPipelineId) {
            self.scene3d.destroy_pipeline(id);
        }

        fn execute_scene3d_pass(
            &mut self,
            pass: &Scene3dPass<'_>,
        ) -> Result<Scene3dReceipt, FfiError> {
            let mut lost = false;
            let res = self.scene3d.execute_pass(
                &self.shared.device,
                &self.shared.queue,
                &self.atlases,
                pass,
                &mut lost,
            );
            if lost {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
            }
            res
        }
    }

    impl Drop for MetalDevice {
        fn drop(&mut self) {
            autoreleasepool(|_| {
                let _ = self.finish();
                self.save_binary_archive();
                self.detach_surface();
                #[cfg(feature = "scene3d")]
                self.scene3d.destroy();
                self.compute.destroy();
                for p in &mut self.fx_pools {
                    p.destroy();
                }
                self.graveyard.clear();
                self.blended_pipes.clear();
                self.effect_shaders.clear();
                self.shaders.clear();
                self.quad_pipes.clear();
                self.stroke_pipes.clear();
                self.present_pipes.clear();
                self.atlases.clear();
                self.target = None;
                self.grown_from = None;
                self.glyph_atlas = None;
                self.blur.1 = None;
                self.post.output = None;
                for t in &mut self.post.bloom {
                    *t = None;
                }
                if self.device_lost {
                    SHARED_METAL.invalidate(&self.shared);
                }
            });
        }
    }
}

#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
pub use device::MetalDevice;

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::collections::HashSet;

    #[test]
    fn darwin_dlopen_flags_combine_rtld_now_and_rtld_local() {
        assert_eq!(DARWIN_RTLD_NOW, 0x2);
        assert_eq!(DARWIN_RTLD_LOCAL, 0x4);
        assert_eq!(DARWIN_DLOPEN_FLAGS, 0x6);
        assert_ne!(DARWIN_DLOPEN_FLAGS & DARWIN_RTLD_NOW, 0);
        assert_ne!(DARWIN_DLOPEN_FLAGS & DARWIN_RTLD_LOCAL, 0);
    }

    #[test]
    fn resolve_present_mode_uses_transaction_during_live_resize_only() {
        assert_eq!(
            resolve_present_mode(false, false, false),
            MetalPresentMode::Async
        );
        assert_eq!(
            resolve_present_mode(true, false, false),
            MetalPresentMode::Transaction
        );
        assert_eq!(
            resolve_present_mode(false, true, false),
            MetalPresentMode::Transaction
        );
        assert_eq!(
            resolve_present_mode(false, false, true),
            MetalPresentMode::Transaction
        );
        assert_eq!(
            resolve_present_mode(true, true, true),
            MetalPresentMode::Transaction
        );
    }

    #[test]
    fn binary_archive_tmp_paths_are_unique_across_threads() {
        let base = PathBuf::from("/tmp/morf-metal-test/metal-pso-0001.mtlarc");
        let pid_tag = format!(".tmp.{}.", std::process::id());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let b = base.clone();
                std::thread::spawn(move || {
                    (0..16)
                        .map(|_| unique_cache_tmp_path(&b))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut seen = HashSet::new();
        for h in handles {
            for p in h.join().expect("thread") {
                assert_eq!(p.parent(), base.parent());
                let name = p.file_name().expect("file_name").to_string_lossy();
                assert!(
                    name.starts_with("metal-pso-0001.mtlarc.tmp."),
                    "unexpected tmp format: {name}"
                );
                assert!(name.contains(&pid_tag), "missing pid in {name}");
                let suffix = name.split_once(".tmp.").expect(".tmp.").1;
                let parts: Vec<_> = suffix.split('.').collect();
                assert_eq!(parts.len(), 3, "expected <pid>.<tid>.<seq>, got {suffix}");
                assert!(parts.iter().all(|s| s.parse::<u64>().is_ok()));
                assert!(seen.insert(p), "duplicate temp path generated");
            }
        }
        assert_eq!(seen.len(), 64);
    }

    #[test]
    fn shared_device_registry_shares_instances_invalidates_and_cleans_up_on_last_drop() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        struct DummyDev(usize);
        impl Drop for DummyDev {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::SeqCst);
            }
        }

        let reg: SharedDeviceRegistry<DummyDev> = SharedDeviceRegistry::new();
        let inits = AtomicUsize::new(0);
        let a = reg
            .acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("a");
        let b = reg
            .acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("b");
        assert!(
            Arc::ptr_eq(&a, &b),
            "multiple editor instances must share one device/queue"
        );
        assert_eq!(a.0, 0);
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(reg.live_count(), 2);

        // Invalidation evicts the lost device for future editors without dropping while `b` still holds it.
        reg.invalidate(&a);
        assert_eq!(reg.live_count(), 0);
        let c = reg
            .acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("c");
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.0, 1);
        assert_eq!(DROPS.load(Ordering::SeqCst), 0);

        drop(a);
        assert_eq!(
            DROPS.load(Ordering::SeqCst),
            0,
            "old device must stay alive while second editor holds it"
        );
        drop(b);
        assert_eq!(
            DROPS.load(Ordering::SeqCst),
            1,
            "old device must drop once its last holder closes"
        );
        drop(c);
        assert_eq!(
            DROPS.load(Ordering::SeqCst),
            2,
            "replacement device must drop once its last holder closes"
        );
        assert_eq!(reg.live_count(), 0);
    }

    #[test]
    fn metal_bind_profile_matches_specialized_shader_slots() {
        assert!(!MetalBindProfile::Quad.is_stroke());
        assert_eq!(
            MetalBindProfile::Quad.fragment_texture_slots(),
            &[0, 1, 3, 5]
        );
        assert!(MetalBindProfile::Quad.uses_fragment_sampler());

        assert!(!MetalBindProfile::CustomShader.is_stroke());
        assert_eq!(
            MetalBindProfile::CustomShader.fragment_texture_slots(),
            &[0, 1, 2, 3, 4, 5]
        );
        assert!(MetalBindProfile::CustomShader.uses_fragment_sampler());

        let stroke_flat = MetalBindProfile::Stroke { grad: false };
        assert!(stroke_flat.is_stroke());
        assert_eq!(stroke_flat.fragment_texture_slots(), &[2]);
        assert!(!stroke_flat.uses_fragment_sampler());

        let stroke_grad = MetalBindProfile::Stroke { grad: true };
        assert!(stroke_grad.is_stroke());
        assert_eq!(stroke_grad.fragment_texture_slots(), &[1, 2]);
        assert!(stroke_grad.uses_fragment_sampler());
    }
}
