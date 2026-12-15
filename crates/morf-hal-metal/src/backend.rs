//! Raw C-ABI Metal Objective-C runtime FFI executor & device (zero external dependencies).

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
    DispatchStats, GpuShader, NativeSurface, PresentAges, PresentConfig, dispatch_stream, f16_to_f32,
};
use morf_hal_core::ffi::{
    DrawCall, FfiError, FfiExecutor, PipelineId, RenderPassDesc, ScissorRect, SurfaceId,
    copy_staging, stage_atlas_rows, validate_pass_dims,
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
use std::sync::{Arc, Mutex, Weak};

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
pub const fn resolve_present_mode(extent_changed: bool, live_resize: bool, view_in_live_resize: bool) -> MetalPresentMode {
    if extent_changed || live_resize || view_in_live_resize {
        MetalPresentMode::Transaction
    } else {
        MetalPresentMode::Async
    }
}

/// Process-local (per-DLL) reference-counted registry sharing one GPU device/queue across
/// multiple open plugin editor instances without leaking after the last instance closes.
#[derive(Debug)]
pub struct SharedDeviceRegistry<T> {
    slot: Mutex<Option<Weak<T>>>,
}

impl<T> Default for SharedDeviceRegistry<T> {
    fn default() -> Self { Self::new() }
}

impl<T> SharedDeviceRegistry<T> {
    #[must_use]
    pub const fn new() -> Self {
        Self { slot: Mutex::new(None) }
    }

    /// Returns the currently live shared handle or initializes a new one under the registry lock.
    pub fn acquire<E>(&self, init: impl FnOnce() -> Result<T, E>) -> Result<Arc<T>, E> {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref().and_then(Weak::upgrade) {
            return Ok(existing);
        }
        let created = Arc::new(init()?);
        *guard = Some(Arc::downgrade(&created));
        Ok(created)
    }

    /// Evicts `handle` from reuse (e.g. after device loss) while letting any other live holders
    /// keep their `Arc<T>` alive until they drop.
    pub fn invalidate(&self, handle: &Arc<T>) {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|w| w.ptr_eq(&Arc::downgrade(handle))) {
            *guard = None;
        }
    }

    /// Strong reference count of the currently registered live instance (`0` if none is alive).
    #[must_use]
    pub fn live_count(&self) -> usize {
        let guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map_or(0, Weak::strong_count)
    }
}

pub type Id = *mut c_void;
pub type Sel = *mut c_void;
pub const MTL_PRIMITIVE_TYPE_TRIANGLE: usize = 3;
/// Number of frames kept in flight simultaneously (1:1 with `TripleRingBuffer`).
pub const FRAMES_IN_FLIGHT: usize = 3;
/// Per-slot atlas staging capacity in bytes (disjoint slice per [`FRAMES_IN_FLIGHT`] slot).
pub const ATLAS_STAGING_BYTES: usize = 20 << 20;
const RING_ALIGN: usize = 256;

#[repr(C)] #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct MTLScissorRect { pub x: usize, pub y: usize, pub width: usize, pub height: usize }
#[repr(C)] #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct MTLOrigin { pub x: usize, pub y: usize, pub z: usize }
#[repr(C)] #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct MTLSize { pub width: usize, pub height: usize, pub depth: usize }
#[repr(C)] #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct MTLRegion { pub origin: MTLOrigin, pub size: MTLSize }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct MTLViewport { pub origin_x: f64, pub origin_y: f64, pub width: f64, pub height: f64, pub znear: f64, pub zfar: f64 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct MTLClearColor { pub r: f64, pub g: f64, pub b: f64, pub a: f64 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct CGSize { pub width: f64, pub height: f64 }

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
    let mut name = path.file_name().map(std::ffi::OsString::from).unwrap_or_else(|| std::ffi::OsString::from("metal-pso"));
    name.push(format!(".tmp.{pid}.{tid}.{seq}"));
    path.with_file_name(name)
}

/// Overrides the on-disk directory used for `MTLBinaryArchive` persistence without mutating process env vars.
/// `Some(Some(dir))` uses `dir`, `Some(None)` disables disk persistence, and `None` restores default lookup.
pub fn set_pipeline_cache_dir(dir: Option<Option<PathBuf>>) {
    if let Ok(mut slot) = CACHE_DIR_OVERRIDE.lock() { *slot = dir; }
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
    let dir = if let Ok(slot) = CACHE_DIR_OVERRIDE.lock() && let Some(over) = slot.as_ref() {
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
                        { PathBuf::from(v).join("Library").join("Caches").join("morf") }
                        #[cfg(not(target_os = "macos"))]
                        { PathBuf::from(v).join(".cache").join("morf") }
                    })
                })
                .unwrap_or_else(|| std::env::temp_dir().join("morf-metal-cache")),
        }
    };
    Some(dir.join(format!("metal-pso-{registry_id:016x}-{shader_fingerprint:016x}.mtlarc")))
}

/// Computes `(ring_capacity, total_staging_capacity)` reserving `FRAMES_IN_FLIGHT` disjoint atlas slices.
#[inline] #[must_use]
pub const fn staging_layout(ring_len: usize) -> Option<(usize, usize)> {
    let ring = if ring_len < 64 * 1024 { 64 * 1024 } else { ring_len };
    let Some(ring_cap) = ring.checked_next_multiple_of(RING_ALIGN) else { return None };
    let Some(atlas_total) = ATLAS_STAGING_BYTES.checked_mul(FRAMES_IN_FLIGHT) else { return None };
    let Some(total) = ring_cap.checked_add(atlas_total) else { return None };
    Some((ring_cap, total))
}

/// Byte range `[start, end)` of `slot`'s disjoint atlas staging slice inside the shared staging buffer.
#[inline] #[must_use]
pub const fn atlas_staging_range(ring_capacity: usize, slot: usize) -> (usize, usize) {
    let start = ring_capacity + (slot % FRAMES_IN_FLIGHT) * ATLAS_STAGING_BYTES;
    (start, start + ATLAS_STAGING_BYTES)
}

/// Packs Metal `quad.metal` specialization flags: bit 0 = `LDR`, bit 1 = `HAS_CLIP`.
#[inline] #[must_use]
pub const fn quad_spec_flags(ldr: bool, has_clip: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1)
}

/// Packs Metal `stroke.metal` specialization flags: bit 0 = `LDR`, bit 1 = `HAS_CLIP`, bit 2 = `STROKE_GRAD`.
#[inline] #[must_use]
pub const fn stroke_spec_flags(ldr: bool, has_clip: bool, has_stroke_grad: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1) | ((has_stroke_grad as u32) << 2)
}

/// Conservative default frame specialization bits (`HAS_CLIP | STROKE_GRAD`) when `set_frame_spec` was not called.
pub const DEFAULT_FRAME_SPEC: u32 = 6;

/// Consumes a one-shot per-frame specialization override, defaulting conservatively to [`DEFAULT_FRAME_SPEC`].
#[inline] #[must_use]
pub fn consume_frame_spec(slot: &mut Option<u32>) -> u32 {
    slot.take().unwrap_or(DEFAULT_FRAME_SPEC)
}

/// Computes union-stroke scratch extent `[width, height]` from `[x0, y0, x1, y1]` without underflow.
#[inline] #[must_use]
pub const fn stroke_window_extent(window: [u32; 4]) -> [u32; 2] {
    [window[2].saturating_sub(window[0]), window[3].saturating_sub(window[1])]
}

/// Clamps partial-damage tiles to `viewport`, dropping empty rects; returns the count written to `out`.
pub fn clamp_damage_tiles(tiles: &[[u32; 4]], viewport: [u32; 2], out: &mut [[u32; 4]; 16]) -> usize {
    let mut n = 0usize;
    for &[x, y, rw, rh] in tiles {
        let w = rw.min(viewport[0].saturating_sub(x));
        let h = rh.min(viewport[1].saturating_sub(y));
        if w == 0 || h == 0 { continue; }
        out[n] = [x, y, w, h];
        n += 1;
        if n == out.len() { break; }
    }
    n
}

/// Computes `post.metal` mode-3 UV scale `a.xy` mapping `out_ext` onto `viewport` inside a `target_cap` texture.
#[inline] #[must_use]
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
    pub const fn reset(&mut self) { self.texes = [0; 4]; self.next_evict = 0; }
    /// Returns `(image_index, evicted)` for `tex_addr`; `evicted` signals that the caller must invalidate ages.
    pub fn slot_for(&mut self, tex_addr: usize) -> (usize, bool) {
        if let Some(idx) = self.texes.iter().position(|&t| t == tex_addr) { return (idx, false); }
        if let Some(idx) = self.texes.iter().position(|&t| t == 0) { self.texes[idx] = tex_addr; return (idx, false); }
        let idx = self.next_evict % self.texes.len();
        self.next_evict = (idx + 1) % self.texes.len();
        self.texes[idx] = tex_addr;
        (idx, true)
    }
}

#[cfg(target_os = "macos")] #[link(name = "Metal", kind = "framework")] #[link(name = "objc")]
unsafe extern "C" {
    pub(crate) fn sel_registerName(name: *const core::ffi::c_char) -> Sel;
    pub(crate) fn objc_getClass(name: *const core::ffi::c_char) -> Id;
    pub(crate) fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    fn dlopen(filename: *const core::ffi::c_char, flags: core::ffi::c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const core::ffi::c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> core::ffi::c_int;
}

#[inline] pub fn sel_register(name: &CStr) -> Sel {
    // SAFETY: `name` is a valid NUL-terminated C string; the runtime interns selectors.
    #[cfg(target_os = "macos")] { unsafe { sel_registerName(name.as_ptr()) } }
    #[cfg(not(target_os = "macos"))] { let _ = name; core::ptr::null_mut() }
}

macro_rules! objc_send {
    ($obj:expr, $sel:expr, $sig:ty $(, $arg:expr)*) => {{
        #[cfg(target_os = "macos")] {
            if $obj.is_null() { return Err(FfiError::Backend("null Metal receiver")); }
            // SAFETY: `objc_msgSend` is cast to the exact C signature `$sig` for `$sel`; receiver is non-null.
            // Every selector invoked here returns `void`, scalar, `f64`, or <=16B struct, all of which use
            // `objc_msgSend` on both `aarch64-apple-darwin` and `x86_64-apple-darwin`.
            let f: $sig = unsafe { core::mem::transmute(objc_msgSend as *const ()) };
            // SAFETY: receiver and arguments match `$sig` by construction.
            unsafe { f($obj, $sel $(, $arg)*); }
            Ok::<(), FfiError>(())
        }
        #[cfg(not(target_os = "macos"))] { let _ = ($obj, $sel $(, $arg)*); Err(FfiError::Backend("Metal requires macOS")) }
    }};
}

#[cfg(target_os = "macos")]
macro_rules! objc_ret {
    ($obj:expr, $sel:expr, $sig:ty $(, $arg:expr)*) => {{
        let obj = $obj;
        let sel = $sel;
        // SAFETY: caller ensures `$obj` is a valid Objective-C object/class and `$sig` matches `$sel`.
        // Note: ObjC `BOOL` returns are typed `u8` (`!= 0`) so both arm64 `bool` and x86_64 `signed char` are sound.
        let f: $sig = unsafe { core::mem::transmute(objc_msgSend as *const ()) };
        // SAFETY: arguments match `$sig` by construction.
        unsafe { f(obj, sel $(, $arg)*) }
    }};
}

/// Optional live-device resources for `MetalFfiExecutor` (target, atlas staging slice, glyph/stroke pipelines).
#[derive(Debug, Clone, Copy)]
pub struct MetalContext {
    pub target: Id, pub target_extent: [u32; 2], pub staging_buf: Id, pub records_buf: Id, pub ssbo: [(usize, usize); 2],
    pub atlas_staging_offset: usize, pub atlas_staging_end: usize,
    pub sampler: Id, pub dummy_tex: Id, pub tex_slots: [Id; 6],
    pub blur_scratch: Id, pub stroke_direct: Id, pub stroke_cov: Id,
}

/// Metal executor. When bound to a live [`MetalContext`], atlas uploads stage into the active frame slot's
/// disjoint slice and issue GPU `MTLBlitCommandEncoder` copies (safe across `FRAMES_IN_FLIGHT = 3` and discrete GPUs).
#[derive(Debug)]
pub struct MetalFfiExecutor<'a> {
    encoder: Id, command_buffer: Id, drawable: Id, pipelines: &'a [Id],
    blend_pipes: &'a [(Option<u32>, BlendMode, Id, Id)],
    staging_ptr: *mut u8, staging_capacity: usize, atlases: &'a [(Id, AtlasTextureDesc)],
    ctx: Option<MetalContext>, atlas_cursor: usize,
    glyph_bake: Option<(Id, Id, u32, u32, bool)>,
    pass_extent: [u32; 2], origin: [u32; 2], scissor: MTLScissorRect,
    active_pipe: Id, cur_pipe: Id, multiply_pass2: Id, in_pass: bool, bound: bool,
    #[cfg(target_os = "macos")]
    active_target: Id,
    #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
    mfx: Option<effects::MetalFx<'a>>,
    #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
    layers: Vec<(usize, GpuLayer, effects::MetalSavedTarget)>,
}

impl<'a> MetalFfiExecutor<'a> {
    /// # Safety
    /// All `Id`s must be live Metal objects (or null, which errors), and `staging_ptr` must map
    /// `staging_capacity` writable bytes for the executor's lifetime.
    #[must_use] pub unsafe fn new(encoder: Id, command_buffer: Id, drawable: Id, pipelines: &'a [Id], staging_ptr: *mut u8, staging_capacity: usize, atlases: &'a [(Id, AtlasTextureDesc)]) -> Self {
        Self {
            encoder, command_buffer, drawable, pipelines, blend_pipes: &[], staging_ptr, staging_capacity, atlases,
            ctx: None, atlas_cursor: 0, glyph_bake: None,
            pass_extent: [0; 2], origin: [0; 2], scissor: MTLScissorRect { x: 0, y: 0, width: 0, height: 0 },
            active_pipe: core::ptr::null_mut(), cur_pipe: core::ptr::null_mut(), multiply_pass2: core::ptr::null_mut(), in_pass: false, bound: false,
            #[cfg(target_os = "macos")]
            active_target: core::ptr::null_mut(),
            #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
            mfx: None,
            #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
            layers: Vec::new(),
        }
    }

    pub fn set_blend_pipes(&mut self, blend_pipes: &'a [(Option<u32>, BlendMode, Id, Id)]) { self.blend_pipes = blend_pipes; }
    #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
    pub(crate) fn set_fx(&mut self, mfx: effects::MetalFx<'a>) { self.mfx = Some(mfx); }

    /// Queues a pre-pass GPU R16F glyph-atlas bake `(atlas_tex, bake_pipe, first_prim, count, clear)` before the main pass.
    /// # Safety
    /// `atlas_tex` and `bake_pipe` must be live Metal objects outliving the command buffer.
    pub unsafe fn set_glyph_bake(&mut self, bake: (Id, Id, u32, u32, bool)) { self.glyph_bake = Some(bake); }

    /// Attaches live `MetalDevice` resources so `begin_render_pass`, `backdrop_blur`, `draw_stroke`, and
    /// `bind_shader` open/close real `MTLRenderCommandEncoder` passes on `command_buffer`.
    /// # Safety
    /// Every `Id` in `ctx` must outlive the executor.
    pub unsafe fn set_context(&mut self, ctx: MetalContext) {
        self.atlas_cursor = ctx.atlas_staging_offset;
        self.ctx = Some(ctx);
    }

    #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
    fn quad_push(&self) -> [u32; 4] {
        let ([w, h], [ox, oy]) = (self.pass_extent, self.origin);
        [(w as f32).to_bits(), (h as f32).to_bits(), (ox as f32).to_bits(), (oy as f32).to_bits()]
    }

    #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
    fn reopen_parent_pass(&mut self, parent: effects::MetalSavedTarget) -> Result<(), FfiError> {
        if let Some(ctx) = self.ctx.as_mut() { ctx.target = parent.tex; ctx.target_extent = parent.pass_extent; }
        self.pass_extent = parent.pass_extent;
        self.origin = parent.origin;
        self.scissor = parent.scissor;
        self.open_target_pass(parent.tex, parent.pass_extent, None, true)?;
        objc_send!(self.encoder, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), self.scissor)?;
        let first = *self.pipelines.first().ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
        self.active_pipe = first;
        self.cur_pipe = first;
        self.multiply_pass2 = core::ptr::null_mut();
        self.bind_quad_resources(first, self.quad_push())
    }

    #[cfg(target_os = "macos")]
    fn open_target_pass(&mut self, tex: Id, extent: [u32; 2], clear: Option<[f32; 4]>, load_existing: bool) -> Result<(), FfiError> {
        // SAFETY: `MTLRenderPassDescriptor` is a standard Metal class.
        let rpd = objc_ret!(unsafe { objc_getClass(c"MTLRenderPassDescriptor".as_ptr()) }, sel_register(c"renderPassDescriptor"), unsafe extern "C" fn(Id, Sel) -> Id);
        let atts = objc_ret!(rpd, sel_register(c"colorAttachments"), unsafe extern "C" fn(Id, Sel) -> Id);
        let att0 = objc_ret!(atts, sel_register(c"objectAtIndexedSubscript:"), unsafe extern "C" fn(Id, Sel, usize) -> Id, 0usize);
        objc_send!(att0, sel_register(c"setTexture:"), unsafe extern "C" fn(Id, Sel, Id), tex)?;
        let load_action = if clear.is_some() { 2usize } else if load_existing { 1usize } else { 0usize };
        objc_send!(att0, sel_register(c"setLoadAction:"), unsafe extern "C" fn(Id, Sel, usize), load_action)?;
        objc_send!(att0, sel_register(c"setStoreAction:"), unsafe extern "C" fn(Id, Sel, usize), 1usize)?;
        if let Some(c) = clear {
            let cc = MTLClearColor { r: f64::from(c[0]), g: f64::from(c[1]), b: f64::from(c[2]), a: f64::from(c[3]) };
            objc_send!(att0, sel_register(c"setClearColor:"), unsafe extern "C" fn(Id, Sel, MTLClearColor), cc)?;
        }
        let enc = objc_ret!(self.command_buffer, sel_register(c"renderCommandEncoderWithDescriptor:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, rpd);
        if enc.is_null() { return Err(FfiError::Backend("Metal renderCommandEncoderWithDescriptor failed")); }
        self.encoder = enc;
        self.active_target = tex;
        let vp = MTLViewport { origin_x: 0.0, origin_y: 0.0, width: f64::from(extent[0]), height: f64::from(extent[1]), znear: 0.0, zfar: 1.0 };
        objc_send!(enc, sel_register(c"setViewport:"), unsafe extern "C" fn(Id, Sel, MTLViewport), vp)?;
        objc_send!(enc, sel_register(c"setCullMode:"), unsafe extern "C" fn(Id, Sel, usize), 0usize)?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn bind_quad_resources(&self, pipe: Id, push: [u32; 4]) -> Result<(), FfiError> {
        objc_send!(self.encoder, sel_register(c"setRenderPipelineState:"), unsafe extern "C" fn(Id, Sel, Id), pipe)?;
        if let Some(ctx) = self.ctx {
            for (idx, (off, _)) in ctx.ssbo.iter().enumerate() {
                objc_send!(self.encoder, sel_register(c"setVertexBuffer:offset:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize, usize), ctx.staging_buf, *off, idx)?;
                objc_send!(self.encoder, sel_register(c"setFragmentBuffer:offset:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize, usize), ctx.staging_buf, *off, idx)?;
            }
            objc_send!(self.encoder, sel_register(c"setVertexBytes:length:atIndex:"), unsafe extern "C" fn(Id, Sel, *const c_void, usize, usize), push.as_ptr().cast(), 16usize, 2usize)?;
            objc_send!(self.encoder, sel_register(c"setFragmentBytes:length:atIndex:"), unsafe extern "C" fn(Id, Sel, *const c_void, usize, usize), push.as_ptr().cast(), 16usize, 2usize)?;
            if !ctx.records_buf.is_null() {
                objc_send!(self.encoder, sel_register(c"setVertexBuffer:offset:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize, usize), ctx.records_buf, 0usize, 3usize)?;
                objc_send!(self.encoder, sel_register(c"setFragmentBuffer:offset:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize, usize), ctx.records_buf, 0usize, 3usize)?;
            }
            for (i, &slot_tex) in ctx.tex_slots.iter().enumerate() {
                // Avoid Metal validation R/W hazards whenever a sampled slot aliases the active render target
                // (e.g. `glyph_atlas` during glyph bake or `blur_scratch` during union stroke Pass 1).
                let t = if !self.active_target.is_null() && slot_tex == self.active_target {
                    ctx.dummy_tex
                } else {
                    slot_tex
                };
                if !t.is_null() {
                    objc_send!(self.encoder, sel_register(c"setFragmentTexture:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), t, i)?;
                }
            }
            if !ctx.sampler.is_null() {
                objc_send!(self.encoder, sel_register(c"setFragmentSamplerState:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), ctx.sampler, 0usize)?;
            }
        }
        Ok(())
    }
}

impl FfiExecutor for MetalFfiExecutor<'_> {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        validate_pass_dims(desc)?;
        if self.in_pass { return Err(FfiError::NestedRenderPass); }
        #[cfg(target_os = "macos")]
        if let Some((atlas_tex, bake_pipe, first, count, clear)) = self.glyph_bake.take() && self.ctx.is_some() {
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            self.open_target_pass(atlas_tex, [side, side], clear.then_some([0.0; 4]), !clear)?;
            let sc = MTLScissorRect { x: 0, y: 0, width: side as usize, height: side as usize };
            objc_send!(self.encoder, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), sc)?;
            self.bind_quad_resources(bake_pipe, [(side as f32).to_bits(), (side as f32).to_bits(), (-1.0f32).to_bits(), 0])?;
            objc_send!(self.encoder, sel_register(c"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"),
                unsafe extern "C" fn(Id, Sel, usize, usize, usize, usize, usize),
                MTL_PRIMITIVE_TYPE_TRIANGLE, 0usize, 6usize, count as usize, first as usize)?;
            objc_send!(self.encoder, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))?;
        }
        self.pass_extent = [desc.width, desc.height];
        self.scissor = MTLScissorRect { x: 0, y: 0, width: desc.width as usize, height: desc.height as usize };
        #[cfg(target_os = "macos")]
        if let Some(ctx) = self.ctx {
            self.open_target_pass(ctx.target, [desc.width, desc.height], desc.clear_color, true)?;
            objc_send!(self.encoder, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), self.scissor)?;
        }
        (self.in_pass, self.bound, self.cur_pipe, self.multiply_pass2, self.origin) = (true, false, core::ptr::null_mut(), core::ptr::null_mut(), [0; 2]);
        Ok(())
    }
    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
        let pso = *self.pipelines.get(pipeline.0 as usize).ok_or(FfiError::UnknownPipeline(pipeline))?;
        self.active_pipe = pso;
        self.cur_pipe = pso;
        self.multiply_pass2 = core::ptr::null_mut();
        self.bound = true;
        #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
        if self.ctx.is_some() {
            return self.bind_quad_resources(pso, self.quad_push());
        }
        objc_send!(self.encoder, sel_register(c"setRenderPipelineState:"), unsafe extern "C" fn(Id, Sel, Id), pso)
    }
    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
        let [pw, ph] = self.pass_extent;
        if rect.width == 0 || rect.height == 0 || (pw > 0 && rect.x.checked_add(rect.width).is_none_or(|r| r > pw)) || (ph > 0 && rect.y.checked_add(rect.height).is_none_or(|b| b > ph)) {
            return Err(FfiError::ScissorOutOfBounds { rect, pass_w: if pw > 0 { pw } else { u32::MAX }, pass_h: if ph > 0 { ph } else { u32::MAX } });
        }
        let r = MTLScissorRect { x: rect.x as usize, y: rect.y as usize, width: rect.width as usize, height: rect.height as usize };
        self.scissor = r;
        objc_send!(self.encoder, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), r)
    }
    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
        if self.ctx.is_some() && !self.staging_ptr.is_null() {
            let end = offset.checked_add(bytes.len()).ok_or(FfiError::UploadOutOfBounds { offset, len: bytes.len(), capacity: self.staging_capacity })?;
            if end <= self.staging_capacity && core::ptr::eq(bytes.as_ptr(), self.staging_ptr.wrapping_add(offset)) { return Ok(0); }
        }
        copy_staging(self.staging_ptr, self.staging_capacity, offset, bytes).map(|()| bytes.len())
    }
    fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
        if self.in_pass { return Err(FfiError::UploadInsideRenderPass); }
        let &(tex, desc) = self.atlases.iter().find(|(_, d)| d.id == up.texture).ok_or(FfiError::UnknownAtlas(up.texture))?;
        let row_bytes = up.validate(&desc)?;
        let r = up.rect;
        if let Some(ctx) = self.ctx && !ctx.staging_buf.is_null() && !self.staging_ptr.is_null() && ctx.atlas_staging_end > ctx.atlas_staging_offset {
            let offset = self.atlas_cursor.next_multiple_of(16);
            let staged = stage_atlas_rows(self.staging_ptr, ctx.atlas_staging_end, offset, row_bytes, &up, &desc)?;
            self.atlas_cursor = offset + staged;
            #[cfg(target_os = "macos")] {
                let blit = objc_ret!(self.command_buffer, sel_register(c"blitCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
                if blit.is_null() { return Err(FfiError::Backend("Metal blitCommandEncoder failed")); }
                let sz = MTLSize { width: r.width as usize, height: r.height as usize, depth: 1 };
                let orig = MTLOrigin { x: r.x as usize, y: r.y as usize, z: 0 };
                objc_send!(blit, sel_register(c"copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:"),
                    unsafe extern "C" fn(Id, Sel, Id, usize, usize, usize, MTLSize, Id, usize, usize, MTLOrigin),
                    ctx.staging_buf, offset, row_bytes, staged, sz, tex, 0usize, 0usize, orig)?;
                return objc_send!(blit, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel));
            }
            #[cfg(not(target_os = "macos"))] { return Err(FfiError::Backend("Metal requires macOS")); }
        }
        let region = MTLRegion { origin: MTLOrigin { x: r.x as usize, y: r.y as usize, z: 0 }, size: MTLSize { width: r.width as usize, height: r.height as usize, depth: 1 } };
        objc_send!(tex, sel_register(c"replaceRegion:mipmapLevel:withBytes:bytesPerRow:"), unsafe extern "C" fn(Id, Sel, MTLRegion, usize, *const c_void, usize),
            region, 0usize, up.bytes.as_ptr().cast::<c_void>(), up.bytes_per_row as usize)
    }
    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("DrawInstanced")); }
        #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
        if self.ctx.is_some() && self.cur_pipe != self.active_pipe {
            self.bind_quad_resources(self.active_pipe, self.quad_push())?;
            self.cur_pipe = self.active_pipe;
        }
        if !self.multiply_pass2.is_null() {
            #[cfg_attr(not(target_os = "macos"), allow(clippy::never_loop))]
            for k in 0..draw.instance_count {
                let first = draw.first_instance + k;
                objc_send!(self.encoder, sel_register(c"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize, usize, usize),
                    MTL_PRIMITIVE_TYPE_TRIANGLE, draw.first_vertex as usize, draw.vertex_count as usize, 1usize, first as usize)?;
                objc_send!(self.encoder, sel_register(c"setRenderPipelineState:"), unsafe extern "C" fn(Id, Sel, Id), self.multiply_pass2)?;
                objc_send!(self.encoder, sel_register(c"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize, usize, usize),
                    MTL_PRIMITIVE_TYPE_TRIANGLE, draw.first_vertex as usize, draw.vertex_count as usize, 1usize, first as usize)?;
                objc_send!(self.encoder, sel_register(c"setRenderPipelineState:"), unsafe extern "C" fn(Id, Sel, Id), self.active_pipe)?;
            }
            return Ok(());
        }
        objc_send!(self.encoder, sel_register(c"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize, usize, usize),
            MTL_PRIMITIVE_TYPE_TRIANGLE, draw.first_vertex as usize, draw.vertex_count as usize, draw.instance_count as usize, draw.first_instance as usize)
    }
    fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("DrawStroke")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let ctx = self.ctx.ok_or(FfiError::Backend("Metal draw_stroke requires MetalDevice context"))?;
        #[cfg(target_os = "macos")] {
            let [pw, ph] = self.pass_extent;
            if !stroke.union {
                let push = [(pw as f32).to_bits(), (ph as f32).to_bits(), stroke.target, if stroke.batch { 3 } else { 0 }];
                self.bind_quad_resources(ctx.stroke_direct, push)?;
                self.cur_pipe = ctx.stroke_direct;
                return objc_send!(self.encoder, sel_register(c"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize, usize, usize),
                    MTL_PRIMITIVE_TYPE_TRIANGLE, 0usize, 6usize, stroke.segs as usize, 0usize);
            }
            let [x0, y0, x1, y1] = stroke.window;
            if x0 >= x1 || y0 >= y1 || x1 > pw || y1 > ph || ctx.blur_scratch.is_null() {
                return Err(FfiError::InvalidDimensions { width: x1.saturating_sub(x0), height: y1.saturating_sub(y0) });
            }
            let (ww, wh) = (x1 - x0, y1 - y0);
            objc_send!(self.encoder, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))?;
            // Pass 1: MAX-blend coverage into scratch (cleared to 0).
            self.open_target_pass(ctx.blur_scratch, [ww, wh], Some([0.0; 4]), false)?;
            let sc = MTLScissorRect { x: 0, y: 0, width: ww as usize, height: wh as usize };
            objc_send!(self.encoder, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), sc)?;
            self.bind_quad_resources(ctx.stroke_cov, [(ww as f32).to_bits(), (wh as f32).to_bits(), stroke.prim, 1])?;
            objc_send!(self.encoder, sel_register(c"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize, usize, usize),
                MTL_PRIMITIVE_TYPE_TRIANGLE, 0usize, 6usize, stroke.segs as usize, 0usize)?;
            objc_send!(self.encoder, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))?;
            // Pass 2: composite scratch coverage into target (load existing).
            self.open_target_pass(ctx.target, [pw, ph], None, true)?;
            objc_send!(self.encoder, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), self.scissor)?;
            self.bind_quad_resources(ctx.stroke_direct, [(pw as f32).to_bits(), (ph as f32).to_bits(), stroke.prim, 2])?;
            objc_send!(self.encoder, sel_register(c"setFragmentTexture:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), ctx.blur_scratch, 2usize)?;
            self.cur_pipe = ctx.stroke_direct;
            objc_send!(self.encoder, sel_register(c"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize, usize, usize),
                MTL_PRIMITIVE_TYPE_TRIANGLE, 0usize, 6usize, 1usize, 0usize)
        }
        #[cfg(not(target_os = "macos"))] { let _ = (stroke, ctx); Err(FfiError::Backend("Metal requires macOS")) }
    }
    fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("BackdropBlur")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let ctx = self.ctx.ok_or(FfiError::Backend("Metal backdrop blur requires MetalDevice context"))?;
        #[cfg(all(target_os = "macos", feature = "metal-ffi"))] {
            let parent = effects::MetalSavedTarget { tex: ctx.target, pass_extent: self.pass_extent, origin: self.origin, scissor: self.scissor };
            let mfx = self.mfx.as_mut().ok_or(FfiError::Backend("backdrop effect without MetalFx"))?;
            let bd = *mfx.fx.backdrops.iter().find(|b| b.prim == barrier.prim).ok_or(FfiError::Backend("missing GpuBackdrop for barrier"))?;
            objc_send!(self.encoder, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))?;
            mfx.backdrop_effect(bd, parent)?;
            self.reopen_parent_pass(parent)
        }
        #[cfg(not(all(target_os = "macos", feature = "metal-ffi")))] { let _ = (barrier, ctx); Err(FfiError::Backend("Metal requires macOS")) }
    }
    fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("PushLayer")); }
        let ctx = self.ctx.ok_or(FfiError::Backend("Metal PushLayer requires MetalDevice context"))?;
        #[cfg(all(target_os = "macos", feature = "metal-ffi"))] {
            let parent = effects::MetalSavedTarget { tex: ctx.target, pass_extent: self.pass_extent, origin: self.origin, scissor: self.scissor };
            let mfx = self.mfx.as_mut().ok_or(FfiError::Backend("PushLayer without MetalFx"))?;
            let layer = *mfx.fx.layers.get(layer_id as usize).ok_or(FfiError::Backend("layer index out of range"))?;
            objc_send!(self.encoder, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))?;
            let (pool_idx, tex, extent) = mfx.push_layer(layer)?;
            self.layers.push((pool_idx, layer, parent));
            if let Some(c) = self.ctx.as_mut() { c.target = tex; c.target_extent = extent; }
            self.pass_extent = extent;
            self.origin = [layer.rect[0], layer.rect[1]];
            self.scissor = MTLScissorRect { x: 0, y: 0, width: extent[0] as usize, height: extent[1] as usize };
            self.open_target_pass(tex, extent, Some([0.0; 4]), false)?;
            objc_send!(self.encoder, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), self.scissor)?;
            let first = *self.pipelines.first().ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
            self.active_pipe = first;
            self.cur_pipe = first;
            self.multiply_pass2 = core::ptr::null_mut();
            self.bound = true;
            self.bind_quad_resources(first, self.quad_push())
        }
        #[cfg(not(all(target_os = "macos", feature = "metal-ffi")))] { let _ = (layer_id, ctx); Err(FfiError::Backend("Metal requires macOS")) }
    }
    fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("PopLayer")); }
        #[cfg(all(target_os = "macos", feature = "metal-ffi"))] {
            let (pool_idx, layer, parent) = self.layers.pop().ok_or(FfiError::Backend("PopLayer without matching PushLayer"))?;
            let mfx = self.mfx.as_mut().ok_or(FfiError::Backend("PopLayer without MetalFx"))?;
            objc_send!(self.encoder, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))?;
            mfx.pop_layer(pool_idx, layer, parent)?;
            self.reopen_parent_pass(parent)
        }
        #[cfg(not(all(target_os = "macos", feature = "metal-ffi")))] { Err(FfiError::Backend("Metal requires macOS")) }
    }
    fn bind_shader(&mut self, slot: Option<u32>, blend: BlendMode) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("BindShader")); }
        let (pso, pass2) = if let Some(&(_, _, p1, p2)) = self.blend_pipes.iter().find(|e| e.0 == slot && e.1 == blend) {
            (p1, p2)
        } else if blend == BlendMode::SrcOver {
            let idx = slot.map_or(0usize, |s| s as usize + 1);
            (*self.pipelines.get(idx).ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?, core::ptr::null_mut())
        } else {
            return Err(FfiError::Backend("shader/blend pipeline missing"));
        };
        self.active_pipe = pso;
        self.cur_pipe = pso;
        self.multiply_pass2 = pass2;
        self.bound = true;
        #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
        if self.ctx.is_some() {
            return self.bind_quad_resources(pso, self.quad_push());
        }
        objc_send!(self.encoder, sel_register(c"setRenderPipelineState:"), unsafe extern "C" fn(Id, Sel, Id), pso)
    }
    fn end_render_pass(&mut self) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::NoActiveRenderPass); }
        self.in_pass = false;
        self.bound = false;
        #[cfg(target_os = "macos")] { self.active_target = core::ptr::null_mut(); }
        objc_send!(self.encoder, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))
    }
    fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> {
        if self.in_pass { return Err(FfiError::PresentInsideRenderPass); }
        if self.ctx.is_some() { return Ok(()); }
        objc_send!(self.command_buffer, sel_register(c"presentDrawable:"), unsafe extern "C" fn(Id, Sel, Id), self.drawable)?;
        objc_send!(self.command_buffer, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel))
    }
    fn finish(&mut self) -> Result<(), FfiError> { if self.in_pass { Err(FfiError::UnclosedRenderPass) } else { Ok(()) } }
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
    use core::ptr::null_mut;

    const FMT_R8: usize = 10;
    const FMT_R16F: usize = 25;
    const FMT_R32F: usize = 55;
    pub(crate) const FMT_RGBA8: usize = 70;
    const FMT_RGBA8_SRGB: usize = 71;
    const FMT_BGRA8_SRGB: usize = 81;
    pub(crate) const FMT_RGBA16F: usize = 115;
    const FMT_RGBA32F: usize = 125;
    const STORAGE_PRIVATE: usize = 2;
    pub(crate) const RES_SHARED: usize = 0;
    pub(crate) const RES_PRIVATE: usize = STORAGE_PRIVATE << 4;
    pub(crate) const CB_STATUS_ERROR: usize = 5;
    const HDR_HOLD: u64 = 30;

    pub(crate) fn release(obj: Id) {
        if !obj.is_null() {
            // SAFETY: `obj` is a retained Objective-C object.
            unsafe {
                let f: unsafe extern "C" fn(Id, Sel) = core::mem::transmute(objc_msgSend as *const ());
                f(obj, sel_register(c"release"));
            }
        }
    }
    fn retain(obj: Id) -> Id {
        if !obj.is_null() {
            // SAFETY: `obj` is a live Objective-C object.
            unsafe {
                let f: unsafe extern "C" fn(Id, Sel) -> Id = core::mem::transmute(objc_msgSend as *const ());
                f(obj, sel_register(c"retain"))
            }
        } else { null_mut() }
    }
    pub(crate) fn ns_string(s: &str) -> Id {
        let mut buf = Vec::with_capacity(s.len() + 1);
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
        // SAFETY: `NSString` class and `stringWithUTF8String:` selector are standard Foundation APIs.
        let cls = unsafe { objc_getClass(c"NSString".as_ptr()) };
        objc_ret!(cls, sel_register(c"stringWithUTF8String:"), unsafe extern "C" fn(Id, Sel, *const core::ffi::c_char) -> Id, buf.as_ptr().cast())
    }
    fn file_url(path: &std::path::Path) -> Option<Id> {
        let s = path.to_str()?;
        let ns = ns_string(s);
        if ns.is_null() { return None; }
        // SAFETY: `NSURL` is a standard Foundation class.
        let cls = unsafe { objc_getClass(c"NSURL".as_ptr()) };
        if cls.is_null() { return None; }
        let url = objc_ret!(cls, sel_register(c"fileURLWithPath:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, ns);
        (!url.is_null()).then_some(url)
    }
    pub(crate) fn log_ns_error(context: &str, err: Id) {
        if err.is_null() {
            return;
        }
        let desc = objc_ret!(err, sel_register(c"localizedDescription"), unsafe extern "C" fn(Id, Sel) -> Id);
        if desc.is_null() {
            return;
        }
        let cstr = objc_ret!(desc, sel_register(c"UTF8String"), unsafe extern "C" fn(Id, Sel) -> *const core::ffi::c_char);
        if !cstr.is_null() {
            // SAFETY: `UTF8String` returns a NUL-terminated UTF-8 C string backed by the autoreleased `NSString`.
            let msg = unsafe { CStr::from_ptr(cstr) }.to_string_lossy();
            eprintln!("[morf-hal-metal] {context}: {msg}");
        }
    }
    pub(crate) fn compile_lib(device: Id, src: &str) -> Result<Id, FfiError> {
        let ns = ns_string(src);
        let mut err: Id = null_mut();
        let lib = objc_ret!(device, sel_register(c"newLibraryWithSource:options:error:"), unsafe extern "C" fn(Id, Sel, Id, Id, *mut Id) -> Id, ns, null_mut(), &mut err);
        if lib.is_null() {
            log_ns_error("newLibraryWithSource:options:error: failed", err);
            Err(FfiError::Backend("Metal MSL compilation failed"))
        } else {
            Ok(lib)
        }
    }
    fn lib_fn_spec(lib: Id, name: &str, consts: &[bool]) -> Result<Id, FfiError> {
        let ns = ns_string(name);
        let f = if !consts.is_empty() {
            // SAFETY: `MTLFunctionConstantValues` is a standard Metal class.
            let cls = unsafe { objc_getClass(c"MTLFunctionConstantValues".as_ptr()) };
            let cv = objc_ret!(objc_ret!(cls, sel_register(c"alloc"), unsafe extern "C" fn(Id, Sel) -> Id), sel_register(c"init"), unsafe extern "C" fn(Id, Sel) -> Id);
            for (idx, &val) in consts.iter().enumerate() {
                let b: u8 = u8::from(val);
                let _ = objc_send!(cv, sel_register(c"setConstantValue:type:atIndex:"), unsafe extern "C" fn(Id, Sel, *const c_void, usize, usize), core::ptr::from_ref(&b).cast(), 53usize, idx);
            }
            let mut err: Id = null_mut();
            let fun = objc_ret!(lib, sel_register(c"newFunctionWithName:constantValues:error:"), unsafe extern "C" fn(Id, Sel, Id, Id, *mut Id) -> Id, ns, cv, &mut err);
            if fun.is_null() {
                log_ns_error("newFunctionWithName:constantValues:error: failed", err);
            }
            release(cv);
            fun
        } else {
            objc_ret!(lib, sel_register(c"newFunctionWithName:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, ns)
        };
        if f.is_null() { Err(FfiError::Backend("Metal shader entry point missing")) } else { Ok(f) }
    }
    /// Full Metal blend attachment descriptor: `(enable, src_rgb, dst_rgb, op_rgb, src_a, dst_a, op_a, write_mask)`.
    /// `MTLBlendFactor`: Zero=0, One=1, SrcColor=2, InvSrcColor=3, SrcAlpha=4, InvSrcAlpha=5,
    /// DstColor=6, InvDstColor=7, DstAlpha=8, InvDstAlpha=9. `MTLBlendOperation`: Add=0, ReverseSubtract=2, Max=4.
    fn metal_blend_att(blend: BlendMode, uncovered: bool) -> (bool, usize, usize, usize, usize, usize, usize, usize) {
        use BlendMode as B;
        if uncovered { return (true, 9, 1, 0, 9, 1, 0, 0xf); }
        match blend {
            B::SrcOver | B::Overlay => (true, 1, 5, 0, 1, 5, 0, 0xf),
            B::Opaque => (false, 1, 0, 0, 1, 0, 0, 0xf),
            B::Add => (true, 1, 1, 0, 1, 1, 0, 0xf),
            B::Sub => (true, 1, 1, 2, 0, 1, 0, 0xf),
            B::Multiply => (true, 6, 5, 0, 0, 1, 0, 0xf),
            B::Screen => (true, 1, 3, 0, 1, 5, 0, 0xf),
            B::MaskAdd => (true, 1, 5, 0, 1, 5, 0, 0x1),
            B::MaskRemove => (true, 1, 1, 2, 1, 1, 2, 0x1),
            B::MaskMult => (true, 0, 4, 0, 0, 4, 0, 0xf),
        }
    }
    fn make_pso_att(device: Id, archive: Id, dirty: &mut bool, vs: Id, fs: Id, fmt: usize, att: (bool, usize, usize, usize, usize, usize, usize, usize)) -> Result<Id, FfiError> {
        let (en, sc, dc, oc, sa, da, oa, mask) = att;
        // SAFETY: `MTLRenderPipelineDescriptor` is a standard Metal class.
        let cls = unsafe { objc_getClass(c"MTLRenderPipelineDescriptor".as_ptr()) };
        let desc = objc_ret!(objc_ret!(cls, sel_register(c"alloc"), unsafe extern "C" fn(Id, Sel) -> Id), sel_register(c"init"), unsafe extern "C" fn(Id, Sel) -> Id);
        let _ = objc_send!(desc, sel_register(c"setVertexFunction:"), unsafe extern "C" fn(Id, Sel, Id), vs);
        let _ = objc_send!(desc, sel_register(c"setFragmentFunction:"), unsafe extern "C" fn(Id, Sel, Id), fs);
        let atts = objc_ret!(desc, sel_register(c"colorAttachments"), unsafe extern "C" fn(Id, Sel) -> Id);
        let att0 = objc_ret!(atts, sel_register(c"objectAtIndexedSubscript:"), unsafe extern "C" fn(Id, Sel, usize) -> Id, 0usize);
        let _ = objc_send!(att0, sel_register(c"setPixelFormat:"), unsafe extern "C" fn(Id, Sel, usize), fmt);
        let _ = objc_send!(att0, sel_register(c"setWriteMask:"), unsafe extern "C" fn(Id, Sel, usize), mask);
        if en {
            let _ = objc_send!(att0, sel_register(c"setBlendingEnabled:"), unsafe extern "C" fn(Id, Sel, u8), 1u8);
            let _ = objc_send!(att0, sel_register(c"setSourceRGBBlendFactor:"), unsafe extern "C" fn(Id, Sel, usize), sc);
            let _ = objc_send!(att0, sel_register(c"setDestinationRGBBlendFactor:"), unsafe extern "C" fn(Id, Sel, usize), dc);
            let _ = objc_send!(att0, sel_register(c"setRgbBlendOperation:"), unsafe extern "C" fn(Id, Sel, usize), oc);
            let _ = objc_send!(att0, sel_register(c"setSourceAlphaBlendFactor:"), unsafe extern "C" fn(Id, Sel, usize), sa);
            let _ = objc_send!(att0, sel_register(c"setDestinationAlphaBlendFactor:"), unsafe extern "C" fn(Id, Sel, usize), da);
            let _ = objc_send!(att0, sel_register(c"setAlphaBlendOperation:"), unsafe extern "C" fn(Id, Sel, usize), oa);
        }
        if !archive.is_null() {
            // SAFETY: `NSArray` is a standard Foundation class; `archive` is a live `MTLBinaryArchive`.
            let arr_cls = unsafe { objc_getClass(c"NSArray".as_ptr()) };
            let arr = objc_ret!(arr_cls, sel_register(c"arrayWithObject:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, archive);
            if !arr.is_null() {
                let _ = objc_send!(desc, sel_register(c"setBinaryArchives:"), unsafe extern "C" fn(Id, Sel, Id), arr);
            }
        }
        let mut err: Id = null_mut();
        let pso = objc_ret!(device, sel_register(c"newRenderPipelineStateWithDescriptor:error:"), unsafe extern "C" fn(Id, Sel, Id, *mut Id) -> Id, desc, &mut err);
        if !pso.is_null() && !archive.is_null() {
            let mut aerr: Id = null_mut();
            let added = objc_ret!(archive, sel_register(c"addRenderPipelineFunctionsWithDescriptor:error:"), unsafe extern "C" fn(Id, Sel, Id, *mut Id) -> u8, desc, &mut aerr);
            if added != 0 { *dirty = true; }
        }
        release(desc);
        if pso.is_null() {
            log_ns_error("newRenderPipelineStateWithDescriptor:error: failed", err);
            Err(FfiError::Backend("Metal pipeline creation failed"))
        } else {
            Ok(pso)
        }
    }
    fn make_pso(device: Id, archive: Id, dirty: &mut bool, vs: Id, fs: Id, fmt: usize, blend: Option<(usize, usize, usize)>) -> Result<Id, FfiError> {
        let att = match blend { Some((s, d, o)) => (true, s, d, o, s, d, o, 0xf), None => (false, 1, 0, 0, 1, 0, 0, 0xf) };
        make_pso_att(device, archive, dirty, vs, fs, fmt, att)
    }
    /// Allocates a `MTLStorageModePrivate` 2D texture with explicit `MTLTextureUsage` flags.
    pub(crate) fn make_tex_with_usage(device: Id, w: u32, h: u32, fmt: usize, usage: usize) -> Result<Id, FfiError> {
        // SAFETY: `MTLTextureDescriptor` is a standard Metal class.
        let cls = unsafe { objc_getClass(c"MTLTextureDescriptor".as_ptr()) };
        let desc = objc_ret!(cls, sel_register(c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize, u8) -> Id, fmt, w as usize, h as usize, 0u8);
        let _ = objc_send!(desc, sel_register(c"setUsage:"), unsafe extern "C" fn(Id, Sel, usize), usage);
        let _ = objc_send!(desc, sel_register(c"setStorageMode:"), unsafe extern "C" fn(Id, Sel, usize), STORAGE_PRIVATE);
        let tex = objc_ret!(device, sel_register(c"newTextureWithDescriptor:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, desc);
        if tex.is_null() { Err(FfiError::Backend("Metal texture allocation failed")) } else { Ok(tex) }
    }
    /// Allocates a `MTLStorageModePrivate` 2D texture (valid on both Apple Silicon and Intel discrete GPUs).
    pub(crate) fn make_tex(device: Id, w: u32, h: u32, fmt: usize, render_target: bool) -> Result<Id, FfiError> {
        let usage = if render_target { 1usize | 4usize } else { 1usize };
        make_tex_with_usage(device, w, h, fmt, usage)
    }
    fn clear_tex_in_cb(cb: Id, tex: Id) -> Result<(), FfiError> {
        // SAFETY: `MTLRenderPassDescriptor` is a standard Metal class.
        let rpd = objc_ret!(unsafe { objc_getClass(c"MTLRenderPassDescriptor".as_ptr()) }, sel_register(c"renderPassDescriptor"), unsafe extern "C" fn(Id, Sel) -> Id);
        let atts = objc_ret!(rpd, sel_register(c"colorAttachments"), unsafe extern "C" fn(Id, Sel) -> Id);
        let att0 = objc_ret!(atts, sel_register(c"objectAtIndexedSubscript:"), unsafe extern "C" fn(Id, Sel, usize) -> Id, 0usize);
        objc_send!(att0, sel_register(c"setTexture:"), unsafe extern "C" fn(Id, Sel, Id), tex)?;
        objc_send!(att0, sel_register(c"setLoadAction:"), unsafe extern "C" fn(Id, Sel, usize), 2usize)?;
        objc_send!(att0, sel_register(c"setStoreAction:"), unsafe extern "C" fn(Id, Sel, usize), 1usize)?;
        objc_send!(att0, sel_register(c"setClearColor:"), unsafe extern "C" fn(Id, Sel, MTLClearColor), MTLClearColor { r: 0.0, g: 0.0, b: 0.0, a: 0.0 })?;
        let enc = objc_ret!(cb, sel_register(c"renderCommandEncoderWithDescriptor:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, rpd);
        if enc.is_null() { return Err(FfiError::Backend("Metal clear render encoder failed")); }
        objc_send!(enc, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))
    }
    fn clear_tex_sync(queue: Id, tex: Id) -> Result<(), FfiError> {
        let cb = objc_ret!(queue, sel_register(c"commandBuffer"), unsafe extern "C" fn(Id, Sel) -> Id);
        if cb.is_null() { return Err(FfiError::Backend("Metal commandBuffer failed")); }
        clear_tex_in_cb(cb, tex)?;
        objc_send!(cb, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel))?;
        objc_send!(cb, sel_register(c"waitUntilCompleted"), unsafe extern "C" fn(Id, Sel))?;
        if objc_ret!(cb, sel_register(c"status"), unsafe extern "C" fn(Id, Sel) -> usize) == CB_STATUS_ERROR {
            return Err(FfiError::Backend("Metal clear texture command buffer failed"));
        }
        Ok(())
    }
    pub(crate) fn responds_to(obj: Id, sel: Sel) -> bool {
        if obj.is_null() || sel.is_null() { return false; }
        objc_ret!(obj, sel_register(c"respondsToSelector:"), unsafe extern "C" fn(Id, Sel, Sel) -> u8, sel) != 0
    }
    fn view_in_live_resize(view: Id) -> bool {
        let sel = sel_register(c"inLiveResize");
        responds_to(view, sel) && objc_ret!(view, sel, unsafe extern "C" fn(Id, Sel) -> u8) != 0
    }
    fn sync_layer_scale(view: Id, layer: Id) {
        if view.is_null() || layer.is_null() { return; }
        let win = objc_ret!(view, sel_register(c"window"), unsafe extern "C" fn(Id, Sel) -> Id);
        if !win.is_null() {
            let scale = objc_ret!(win, sel_register(c"backingScaleFactor"), unsafe extern "C" fn(Id, Sel) -> f64);
            if scale.is_finite() && scale > 0.0 {
                objc_ret!(layer, sel_register(c"setContentsScale:"), unsafe extern "C" fn(Id, Sel, f64), scale);
            }
        }
    }
    fn open_binary_archive(device: Id, path: Option<&std::path::Path>) -> (Id, usize) {
        let Some(p) = path else { return (null_mut(), 0); };
        // SAFETY: `MTLBinaryArchiveDescriptor` exists on macOS 11.0+; null on older OS.
        let cls = unsafe { objc_getClass(c"MTLBinaryArchiveDescriptor".as_ptr()) };
        if cls.is_null() { return (null_mut(), 0); }
        let desc = objc_ret!(objc_ret!(cls, sel_register(c"alloc"), unsafe extern "C" fn(Id, Sel) -> Id), sel_register(c"init"), unsafe extern "C" fn(Id, Sel) -> Id);
        if desc.is_null() { return (null_mut(), 0); }
        let mut loaded = 0usize;
        let mut arch = null_mut();
        if let Ok(meta) = std::fs::metadata(p) && meta.len() > 0 && meta.len() <= (64 << 20) && let Some(url) = file_url(p) {
            objc_ret!(desc, sel_register(c"setUrl:"), unsafe extern "C" fn(Id, Sel, Id), url);
            let mut err: Id = null_mut();
            arch = objc_ret!(device, sel_register(c"newBinaryArchiveWithDescriptor:error:"), unsafe extern "C" fn(Id, Sel, Id, *mut Id) -> Id, desc, &mut err);
            if !arch.is_null() { loaded = meta.len() as usize; }
        }
        if arch.is_null() {
            objc_ret!(desc, sel_register(c"setUrl:"), unsafe extern "C" fn(Id, Sel, Id), null_mut());
            let mut err: Id = null_mut();
            arch = objc_ret!(device, sel_register(c"newBinaryArchiveWithDescriptor:error:"), unsafe extern "C" fn(Id, Sel, Id, *mut Id) -> Id, desc, &mut err);
        }
        release(desc);
        (arch, loaded)
    }
    fn atlas_fmt(f: AtlasFormat) -> usize {
        match f { AtlasFormat::R8Unorm => FMT_R8, AtlasFormat::Rgba8Unorm => FMT_RGBA8, AtlasFormat::R32Float => FMT_R32F, AtlasFormat::Rgba16Float => FMT_RGBA16F, AtlasFormat::Rgba32Float => FMT_RGBA32F }
    }

    #[derive(Debug)]
    struct MetalSurface {
        ns_view: Id,
        layer: Id,
        format: usize,
        extent: [u32; 2],
        transparent: bool,
        presents_with_transaction: bool,
        tracker: DrawableTracker,
    }
    #[derive(Debug, Default)]
    struct MetalPost { extent: [u32; 2], cap: [u32; 2], bloom: [Id; 3], output: Id, presented: bool }
    #[derive(Debug, Default, Clone, Copy)]
    struct MetalSlot { cb: Id, frame: u64 }

    /// Process-local shared Metal device + command queue owned by [`SHARED_METAL`] while at least
    /// one [`MetalDevice`] instance is alive in this DLL/bundle.
    #[derive(Debug)]
    struct SharedMetalContext {
        mtl_dl: *mut c_void,
        device: Id,
        queue: Id,
        adapter_name: String,
        driver_version: String,
        low_power: bool,
        unified: bool,
        vram: u64,
        registry_id: u64,
    }

    // SAFETY: Apple Metal guarantees `id<MTLDevice>` and `id<MTLCommandQueue>` are thread-safe
    // (`[queue commandBuffer]` and device resource factories may be called concurrently); all fields
    // are immutable after construction and released once in `Drop` when the final `Arc` drops.
    unsafe impl Send for SharedMetalContext {}
    // SAFETY: as above.
    unsafe impl Sync for SharedMetalContext {}

    impl SharedMetalContext {
        fn create() -> Result<Self, FfiError> {
            let _pool = AutoreleasePool::push();
            // SAFETY: loads system Metal.framework with RTLD_NOW | RTLD_LOCAL so host symbols are never polluted.
            let mtl_dl = unsafe { dlopen(c"/System/Library/Frameworks/Metal.framework/Metal".as_ptr(), DARWIN_DLOPEN_FLAGS) };
            if mtl_dl.is_null() { return Err(FfiError::Backend("Metal.framework not available")); }
            let close_dl = |h: *mut c_void| {
                // SAFETY: `h` is a live handle returned by `dlopen` above and closed at most once.
                unsafe { dlclose(h) };
            };
            // SAFETY: `mtl_dl` is a valid dlopen handle.
            let sym = unsafe { dlsym(mtl_dl, c"MTLCreateSystemDefaultDevice".as_ptr()) };
            if sym.is_null() { close_dl(mtl_dl); return Err(FfiError::Backend("MTLCreateSystemDefaultDevice missing")); }
            // SAFETY: `MTLCreateSystemDefaultDevice` takes no args and returns a +1 `id<MTLDevice>`.
            let device = unsafe {
                let create: unsafe extern "C" fn() -> Id = core::mem::transmute(sym);
                create()
            };
            if device.is_null() { close_dl(mtl_dl); return Err(FfiError::NoHardwareAdapter(FallbackReason::NoAdaptersFound)); }
            let name_ns = objc_ret!(device, sel_register(c"name"), unsafe extern "C" fn(Id, Sel) -> Id);
            let adapter_name = if !name_ns.is_null() {
                let utf8 = objc_ret!(name_ns, sel_register(c"UTF8String"), unsafe extern "C" fn(Id, Sel) -> *const core::ffi::c_char);
                if !utf8.is_null() {
                    // SAFETY: `NSString::UTF8String` returns a valid NUL-terminated C string alive for the enclosing autorelease pool.
                    let s = unsafe { core::ffi::CStr::from_ptr(utf8) }.to_string_lossy();
                    if s.is_empty() { String::from("Metal GPU") } else { s.into_owned() }
                } else {
                    String::from("Metal GPU")
                }
            } else {
                String::from("Metal GPU")
            };
            let low_power = objc_ret!(device, sel_register(c"isLowPower"), unsafe extern "C" fn(Id, Sel) -> u8) != 0;
            let unified_sel = sel_register(c"hasUnifiedMemory");
            let unified = responds_to(device, unified_sel)
                && objc_ret!(device, unified_sel, unsafe extern "C" fn(Id, Sel) -> u8) != 0;
            let family_sel = sel_register(c"supportsFamily:");
            let family_label = if responds_to(device, family_sel) {
                const FAMILIES: &[(isize, &str)] = &[
                    (1009, "Apple9"),
                    (1008, "Apple8"),
                    (1007, "Apple7"),
                    (1006, "Apple6"),
                    (1005, "Apple5"),
                    (2002, "Mac2"),
                ];
                FAMILIES
                    .iter()
                    .find(|&&(fam, _)| objc_ret!(device, family_sel, unsafe extern "C" fn(Id, Sel, isize) -> u8, fam) != 0)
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
            let vram = objc_ret!(device, sel_register(c"recommendedMaxWorkingSetSize"), unsafe extern "C" fn(Id, Sel) -> u64).max(256 << 20);
            let registry_id = objc_ret!(device, sel_register(c"registryID"), unsafe extern "C" fn(Id, Sel) -> u64);
            let queue = objc_ret!(device, sel_register(c"newCommandQueue"), unsafe extern "C" fn(Id, Sel) -> Id);
            if queue.is_null() {
                release(device);
                close_dl(mtl_dl);
                return Err(FfiError::Backend("Metal newCommandQueue failed"));
            }
            Ok(Self { mtl_dl, device, queue, adapter_name, driver_version, low_power, unified, vram, registry_id })
        }

        fn adapter_info(&self) -> AdapterInfo {
            let dev_type = if self.unified || self.low_power { DeviceType::IntegratedGpu } else { DeviceType::DiscreteGpu };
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

    impl Drop for SharedMetalContext {
        fn drop(&mut self) {
            {
                let _pool = AutoreleasePool::push();
                release(self.queue);
                release(self.device);
            }
            // SAFETY: `self.mtl_dl` was acquired in `SharedMetalContext::create` and is closed once here.
            if !self.mtl_dl.is_null() { unsafe { dlclose(self.mtl_dl); } }
        }
    }

    static SHARED_METAL: SharedDeviceRegistry<SharedMetalContext> = SharedDeviceRegistry::new();

    /// Full native Metal device owned by `GpuPresenter` on macOS.
    /// Shares the underlying per-DLL `MTLDevice` and `MTLCommandQueue` safely across open editor instances.
    #[derive(Debug)]
    pub struct MetalDevice {
        shared: Arc<SharedMetalContext>,
        qc_dl: *mut c_void, device: Id, queue: Id, sampler: Id, dummy_tex: Id,
        binary_archive: Id, pipeline_cache_path: Option<PathBuf>, pipeline_cache_loaded_bytes: usize, pipeline_cache_dirty: bool,
        quad_lib: Id, post_lib: Id, stroke_lib: Id, quad_vs: Id, post_vs: Id, post_fs: Id, stroke_vs: Id,
        quad_pipes: Vec<(usize, u32, Id)>,
        stroke_pipes: Vec<(usize, u32, Id)>, stroke_cov_pipe: Id,
        glyph_bake_pipe: Id,
        post_pipes: [Id; 3], present_pipes: Vec<(usize, Id)>,
        shaders: Vec<(u64, Id, Id)>,
        effect_shaders: Vec<(u64, Id, Id)>,
        blended_pipes: Vec<(u64, usize, BlendMode, bool, bool, Id)>,
        frame_pipes: Vec<Id>,
        frame_blend_pipes: Vec<(Option<u32>, BlendMode, Id, Id)>,
        frame_effect_pipes: Vec<Id>,
        slots: [MetalSlot; FRAMES_IN_FLIGHT],
        fx_pools: [effects::MetalFxPool; FRAMES_IN_FLIGHT],
        active_slot: usize, done: u64, graveyard: Vec<(u64, Id)>,
        staging_buf: Id, staging_ptr: *mut u8, ring_capacity: usize, staging_capacity: usize,
        records_buf: Id, records_capacity: usize, records_used: usize,
        atlases: Vec<(Id, AtlasTextureDesc)>, glyph_atlas: Id,
        compute: compute::MetalComputeState,
        target: Option<([u32; 2], usize, Id)>, target_cap: [u32; 2], grown_from: Option<([u32; 2], Id)>, fresh_target: bool,
        blur: ([u32; 2], Id), post: MetalPost, surface: Option<MetalSurface>, live_resize: bool,
        config: Option<PresentConfig>, ages: PresentAges, opaque: bool, hdr_until: u64,
        frames: u64, direct: bool,
        glyph_bake: Option<(u32, u32, bool)>, frame_spec: Option<u32>,
        damage_tiles: [[u32; 4]; 16], damage_tiles_len: usize,
        last_gpu_frame: u64, last_gpu_ns: Option<u64>, device_lost: bool, tier_label: &'static str,
    }

    /// RAII Objective-C autorelease pool guard so off-AppKit-thread calls always pop even on early `?` returns.
    struct AutoreleasePool(*mut c_void);
    impl AutoreleasePool {
        #[inline]
        fn push() -> Self {
            // SAFETY: pushes a balanced Objective-C autorelease pool for the current thread.
            Self(unsafe { objc_autoreleasePoolPush() })
        }
    }
    impl Drop for AutoreleasePool {
        #[inline]
        fn drop(&mut self) {
            // SAFETY: pops the exact pool token pushed in `AutoreleasePool::push`.
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }

    impl MetalDevice {
        pub fn new(filter: &AdapterFilter) -> Result<Self, FfiError> {
            let _pool = AutoreleasePool::push();
            Self::init_inner(filter)
        }

        fn init_inner(filter: &AdapterFilter) -> Result<Self, FfiError> {
            let shared = SHARED_METAL.acquire(SharedMetalContext::create)?;
            let info = shared.adapter_info();
            if let HardwareSelection::FallbackToCpu { reason, .. } = filter.select_hardware(&[info]) {
                return Err(FfiError::NoHardwareAdapter(reason));
            }
            let (device, queue) = (shared.device, shared.queue);
            // SAFETY: `MTLSamplerDescriptor` is a standard Metal class.
            let scls = unsafe { objc_getClass(c"MTLSamplerDescriptor".as_ptr()) };
            let sd = objc_ret!(objc_ret!(scls, sel_register(c"alloc"), unsafe extern "C" fn(Id, Sel) -> Id), sel_register(c"init"), unsafe extern "C" fn(Id, Sel) -> Id);
            let _ = objc_send!(sd, sel_register(c"setMinFilter:"), unsafe extern "C" fn(Id, Sel, usize), 1usize);
            let _ = objc_send!(sd, sel_register(c"setMagFilter:"), unsafe extern "C" fn(Id, Sel, usize), 1usize);
            let _ = objc_send!(sd, sel_register(c"setSAddressMode:"), unsafe extern "C" fn(Id, Sel, usize), 0usize);
            let _ = objc_send!(sd, sel_register(c"setTAddressMode:"), unsafe extern "C" fn(Id, Sel, usize), 0usize);
            let sampler = objc_ret!(device, sel_register(c"newSamplerStateWithDescriptor:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, sd);
            release(sd);
            if sampler.is_null() { return Err(FfiError::Backend("Metal sampler creation failed")); }
            let dummy_tex = match make_tex(device, 1, 1, FMT_RGBA16F, true) {
                Ok(t) => t,
                Err(e) => { release(sampler); return Err(e); }
            };
            if let Err(e) = clear_tex_sync(queue, dummy_tex) {
                release(dummy_tex); release(sampler); return Err(e);
            }
            let cache_path = pipeline_cache_path(shared.registry_id, builtin_shader_fingerprint());
            let (binary_archive, pipeline_cache_loaded_bytes) = open_binary_archive(device, cache_path.as_deref());
            let tier_label = if shared.unified { "Metal (Apple Silicon Unified)" } else if shared.low_power { "Metal (Integrated GPU)" } else { "Metal (Discrete GPU)" };
            // Zero eager MTLLibrary / PSO compilation during device creation (lazy on first frame).
            Ok(Self {
                shared, qc_dl: null_mut(), device, queue, sampler, dummy_tex,
                binary_archive, pipeline_cache_path: cache_path, pipeline_cache_loaded_bytes, pipeline_cache_dirty: false,
                quad_lib: null_mut(), post_lib: null_mut(), stroke_lib: null_mut(),
                quad_vs: null_mut(), post_vs: null_mut(), post_fs: null_mut(), stroke_vs: null_mut(),
                quad_pipes: Vec::new(), stroke_pipes: Vec::new(), stroke_cov_pipe: null_mut(),
                glyph_bake_pipe: null_mut(), post_pipes: [null_mut(); 3], present_pipes: Vec::new(),
                shaders: Vec::new(), effect_shaders: Vec::new(), blended_pipes: Vec::new(),
                frame_pipes: Vec::new(), frame_blend_pipes: Vec::new(), frame_effect_pipes: Vec::new(),
                slots: [MetalSlot::default(); FRAMES_IN_FLIGHT],
                fx_pools: core::array::from_fn(|_| effects::MetalFxPool::default()),
                active_slot: 0, done: 0, graveyard: Vec::new(),
                staging_buf: null_mut(), staging_ptr: null_mut(), ring_capacity: 0, staging_capacity: 0,
                records_buf: null_mut(), records_capacity: 0, records_used: 0,
                atlases: Vec::new(), glyph_atlas: null_mut(),
                compute: compute::MetalComputeState::new(device),
                target: None, target_cap: [0; 2], grown_from: None, fresh_target: true,
                blur: ([0; 2], null_mut()), post: MetalPost::default(), surface: None, live_resize: false,
                config: None, ages: PresentAges::default(), opaque: false, hdr_until: 0,
                frames: 0, direct: false, glyph_bake: None, frame_spec: None,
                damage_tiles: [[0; 4]; 16], damage_tiles_len: 0,
                last_gpu_frame: 0, last_gpu_ns: None, device_lost: false, tier_label,
            })
        }

        /// Marks whether the host view is in a live interactive resize (`presentsWithTransaction = YES`).
        pub fn set_live_resize(&mut self, resizing: bool) { self.live_resize = resizing; }

        #[must_use] pub const fn tier_label(&self) -> &'static str { self.tier_label }
        #[must_use] pub fn adapter_name(&self) -> &str { &self.shared.adapter_name }
        #[must_use] pub fn adapter_driver_version(&self) -> &str { &self.shared.driver_version }
        #[must_use] pub fn adapter_memory_mb(&self) -> (u64, u64) {
            let mb = self.shared.vram / (1024 * 1024);
            if self.shared.unified { (0, mb) } else { (mb, 0) }
        }
        #[must_use] pub fn adapter_pci_ids(&self) -> (u32, u32) { (0x106B, self.shared.registry_id as u32) }
        #[must_use] pub fn swapchain_mode_name(&self) -> &'static str {
            match self.surface.as_ref() {
                Some(s) if s.presents_with_transaction => "CAMetalLayer/Transaction",
                Some(_) => "CAMetalLayer/Async",
                None => "Metal/Offscreen",
            }
        }
        #[must_use] pub const fn compute_capability(&self) -> ComputeCapability { self.compute.capability() }
        #[must_use] pub const fn supports_compute(&self) -> bool { self.compute.capability().supported }
        #[must_use] pub fn has_pending_compute(&self) -> bool { self.compute.has_pending() }
        #[must_use] pub const fn last_gpu_ns(&self) -> Option<u64> { self.last_gpu_ns }
        #[must_use] pub const fn direct(&self) -> bool { self.direct }
        #[must_use] pub const fn is_device_lost(&self) -> bool { self.device_lost }
        #[must_use] pub const fn pipeline_cache_loaded_bytes(&self) -> usize { self.pipeline_cache_loaded_bytes }
        #[must_use] pub fn in_flight_slots(&self) -> usize { self.slots.iter().filter(|s| !s.cb.is_null()).count() }
        #[must_use] pub fn atlas_staging_slice(&self, slot: usize) -> (usize, usize) { atlas_staging_range(self.ring_capacity, slot) }
        #[must_use] pub fn compiled_pipeline_count(&self) -> usize {
            self.quad_pipes.len()
                + self.stroke_pipes.len()
                + usize::from(!self.stroke_cov_pipe.is_null())
                + usize::from(!self.glyph_bake_pipe.is_null())
                + self.post_pipes.iter().filter(|p| !p.is_null()).count()
                + self.present_pipes.len()
                + self.blended_pipes.len()
                + self.effect_shaders.len()
        }
        pub fn set_glyph_bake(&mut self, bake: Option<(u32, u32, bool)>) { self.glyph_bake = bake; }
        pub fn set_frame_spec(&mut self, has_clip: bool, has_stroke_grad: bool) {
            self.frame_spec = Some((u32::from(has_clip) << 1) | (u32::from(has_stroke_grad) << 2));
        }
        pub fn set_damage_tiles(&mut self, tiles: &[[u32; 4]]) {
            let n = tiles.len().min(self.damage_tiles.len());
            self.damage_tiles[..n].copy_from_slice(&tiles[..n]);
            self.damage_tiles_len = n;
        }
        pub fn set_present_config(&mut self, config: Option<PresentConfig>) {
            if self.config != config { self.ages.invalidate(); self.config = config; }
        }
        #[must_use] pub const fn keeps_target(&self, _viewport: [u32; 2]) -> bool { self.target.is_some() }

        fn ldr_format(&self) -> Option<usize> {
            Some(self.surface.as_ref().map_or(FMT_RGBA8_SRGB, |s| s.format))
        }
        fn needs_hdr(&self, hdr_peak: f32, effects: bool) -> bool {
            let cfg = self.config.or_else(|| self.surface.is_some().then(PresentConfig::default));
            hdr_peak > 1.0 || effects || cfg.is_none_or(|c| !c.direct || (c.exposure - 1.0).abs() > 1e-4 || (c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold))
        }
        fn frame_format(&self, hdr: bool, changed: bool) -> usize {
            if !changed && let Some((_, fmt, _)) = self.target { return fmt; }
            match self.ldr_format() {
                Some(f) if !hdr && self.opaque && self.frames >= self.hdr_until => f,
                _ => FMT_RGBA16F,
            }
        }
        #[must_use] pub fn switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool {
            let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
            damage.is_some() && self.target.is_some_and(|(_, fmt, _)| fmt != self.frame_format(self.needs_hdr(hdr_peak, effects), changed))
        }

        fn retire(&mut self, obj: Id) {
            if obj.is_null() { return; }
            if self.frames <= self.done { release(obj); } else { self.graveyard.push((self.frames, obj)); }
        }
        fn drain_graveyard(&mut self) {
            while let Some(i) = self.graveyard.iter().position(|&(last, _)| last <= self.done) {
                let (_, obj) = self.graveyard.swap_remove(i);
                release(obj);
            }
        }
        fn wait_slot(&mut self, k: usize) -> Result<(), FfiError> {
            let slot = self.slots[k];
            if slot.cb.is_null() { return Ok(()); }
            let wait_res = objc_send!(slot.cb, sel_register(c"waitUntilCompleted"), unsafe extern "C" fn(Id, Sel));
            let status = objc_ret!(slot.cb, sel_register(c"status"), unsafe extern "C" fn(Id, Sel) -> usize);
            let start_sel = sel_register(c"GPUStartTime");
            let end_sel = sel_register(c"GPUEndTime");
            if responds_to(slot.cb, start_sel) && responds_to(slot.cb, end_sel) {
                let t0 = objc_ret!(slot.cb, start_sel, unsafe extern "C" fn(Id, Sel) -> f64);
                let t1 = objc_ret!(slot.cb, end_sel, unsafe extern "C" fn(Id, Sel) -> f64);
                if t1 > t0 && slot.frame > self.last_gpu_frame {
                    self.last_gpu_ns = Some(((t1 - t0) * 1e9) as u64);
                    self.last_gpu_frame = slot.frame;
                }
            }
            release(slot.cb);
            self.slots[k] = MetalSlot::default();
            self.done = self.done.max(slot.frame);
            self.drain_graveyard();
            wait_res?;
            if status == CB_STATUS_ERROR {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
                return Err(FfiError::Backend("Metal command buffer execution error"));
            }
            Ok(())
        }
        pub fn finish(&mut self) -> Result<(), FfiError> {
            let mut first_err = None;
            for k in 0..FRAMES_IN_FLIGHT {
                if let Err(e) = self.wait_slot(k) && first_err.is_none() { first_err = Some(e); }
            }
            match first_err { Some(e) => Err(e), None => Ok(()) }
        }

        fn ensure_staging(&mut self, len: usize) -> Result<(), FfiError> {
            if len <= self.ring_capacity && !self.staging_buf.is_null() { return Ok(()); }
            self.finish()?;
            release(self.staging_buf);
            (self.staging_buf, self.staging_ptr, self.ring_capacity, self.staging_capacity) = (null_mut(), null_mut(), 0, 0);
            let (ring_cap, total_cap) = staging_layout(len).ok_or(FfiError::AtlasStagingFull { required: usize::MAX, capacity: 0 })?;
            let buf = objc_ret!(self.device, sel_register(c"newBufferWithLength:options:"), unsafe extern "C" fn(Id, Sel, usize, usize) -> Id, total_cap, RES_SHARED);
            if buf.is_null() { return Err(FfiError::Backend("Metal staging buffer allocation failed")); }
            let ptr = objc_ret!(buf, sel_register(c"contents"), unsafe extern "C" fn(Id, Sel) -> *mut u8);
            if ptr.is_null() { release(buf); return Err(FfiError::Backend("Metal staging buffer contents null")); }
            (self.staging_buf, self.staging_ptr, self.ring_capacity, self.staging_capacity) = (buf, ptr, ring_cap, total_cap);
            Ok(())
        }
        fn ensure_records(&mut self, needed: usize) -> Result<(), FfiError> {
            let need = needed.max(256);
            if need <= self.records_capacity && !self.records_buf.is_null() { return Ok(()); }
            self.finish()?;
            let cap = need.max(192 * 1024).next_power_of_two();
            let buf = objc_ret!(self.device, sel_register(c"newBufferWithLength:options:"), unsafe extern "C" fn(Id, Sel, usize, usize) -> Id, cap, RES_PRIVATE);
            if buf.is_null() { return Err(FfiError::Backend("Metal persistent records buffer allocation failed")); }
            if !self.records_buf.is_null() && self.records_used > 0 {
                let cb = objc_ret!(self.queue, sel_register(c"commandBuffer"), unsafe extern "C" fn(Id, Sel) -> Id);
                if cb.is_null() { release(buf); return Err(FfiError::Backend("Metal commandBuffer failed")); }
                let blit = objc_ret!(cb, sel_register(c"blitCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
                if blit.is_null() { release(buf); return Err(FfiError::Backend("Metal blitCommandEncoder failed")); }
                let copy_res = objc_send!(blit, sel_register(c"copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:"),
                    unsafe extern "C" fn(Id, Sel, Id, usize, Id, usize, usize),
                    self.records_buf, 0usize, buf, 0usize, self.records_used)
                    .and_then(|()| objc_send!(blit, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel)))
                    .and_then(|()| objc_send!(cb, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel)))
                    .and_then(|()| objc_send!(cb, sel_register(c"waitUntilCompleted"), unsafe extern "C" fn(Id, Sel)));
                let status = objc_ret!(cb, sel_register(c"status"), unsafe extern "C" fn(Id, Sel) -> usize);
                if copy_res.is_err() || status == CB_STATUS_ERROR {
                    release(buf);
                    if status == CB_STATUS_ERROR { self.device_lost = true; SHARED_METAL.invalidate(&self.shared); }
                    return Err(FfiError::Backend("Metal records buffer grow copy failed"));
                }
            }
            release(self.records_buf);
            (self.records_buf, self.records_capacity) = (buf, cap);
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
            let _pool = AutoreleasePool::push();
            let usage = if desc.storage && desc.format.supports_storage_image() {
                1usize | 2usize | 4usize
            } else {
                1usize | 4usize
            };
            let tex = make_tex_with_usage(self.device, desc.width, desc.height, atlas_fmt(desc.format), usage)?;
            if let Err(e) = clear_tex_sync(self.queue, tex) { release(tex); return Err(e); }
            if let Some(pos) = self.atlases.iter().position(|(_, d)| d.id == desc.id) {
                let (old, _) = self.atlases.swap_remove(pos);
                self.retire(old);
            }
            self.atlases.push((tex, desc));
            Ok(())
        }

        pub fn register_compute_pipeline(&mut self, desc: ComputePipelineDesc) -> Result<(), FfiError> {
            let _pool = AutoreleasePool::push();
            if self.compute.has_pipeline(desc.id) {
                self.finish()?;
            }
            self.compute.register_pipeline(self.device, desc)
        }

        pub fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
            if !self.compute.has_pipeline(id) {
                return Ok(());
            }
            self.finish()?;
            let _pool = AutoreleasePool::push();
            self.compute.destroy_pipeline(id);
            Ok(())
        }

        pub fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
            let _pool = AutoreleasePool::push();
            if self.compute.has_buffer(desc.id) {
                self.finish()?;
            }
            self.compute.create_buffer(self.device, desc)
        }

        pub fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
            if !self.compute.has_buffer(id) {
                return Ok(());
            }
            self.finish()?;
            let _pool = AutoreleasePool::push();
            self.compute.destroy_buffer(id);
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
                ComputeOp::UploadBuffer(_) | ComputeOp::Dispatch(_) => self.compute.push_pending(op),
            }
        }

        pub fn clear_queued_compute(&mut self) {
            self.compute.clear_pending();
        }

        fn execute_compute_batch_sync(&mut self, ops: &[ComputeOp]) -> Result<Option<u64>, FfiError> {
            if ops.is_empty() {
                return Ok(None);
            }
            self.finish()?;
            let _pool = AutoreleasePool::push();
            let cb = objc_ret!(self.queue, sel_register(c"commandBuffer"), unsafe extern "C" fn(Id, Sel) -> Id);
            if cb.is_null() {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
                return Err(FfiError::Backend("Metal commandBuffer failed"));
            }
            self.compute.encode_batch(self.device, cb, 0, &self.atlases, ops)?;
            objc_send!(cb, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel))?;
            objc_send!(cb, sel_register(c"waitUntilCompleted"), unsafe extern "C" fn(Id, Sel))?;
            let status = objc_ret!(cb, sel_register(c"status"), unsafe extern "C" fn(Id, Sel) -> usize);
            if status == CB_STATUS_ERROR {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
                return Err(FfiError::Backend("Metal compute command buffer execution error"));
            }
            let start_sel = sel_register(c"GPUStartTime");
            let end_sel = sel_register(c"GPUEndTime");
            let mut gpu_ns = None;
            if responds_to(cb, start_sel) && responds_to(cb, end_sel) {
                let t0 = objc_ret!(cb, start_sel, unsafe extern "C" fn(Id, Sel) -> f64);
                let t1 = objc_ret!(cb, end_sel, unsafe extern "C" fn(Id, Sel) -> f64);
                if t1 > t0 {
                    gpu_ns = Some(((t1 - t0) * 1e9) as u64);
                }
            }
            Ok(gpu_ns)
        }

        pub fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError> {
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

        pub fn read_compute_buffer(&mut self, id: ComputeBufferId, offset: u64, size: usize) -> Result<Vec<u8>, FfiError> {
            self.finish()?;
            let _pool = AutoreleasePool::push();
            let mut lost = false;
            let res = self.compute.read_buffer(self.device, self.queue, id, offset, size, &mut lost);
            if lost {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
            }
            res
        }

        pub fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
            let (tex, desc) = self
                .atlases
                .iter()
                .find(|(_, d)| d.id == id)
                .copied()
                .ok_or(FfiError::UnknownAtlas(id))?;
            if desc.format != AtlasFormat::Rgba8Unorm || !desc.storage {
                return Err(FfiError::AtlasFormatMismatch(id));
            }
            self.readback_tex(tex, [desc.width, desc.height], 4)
        }

        pub fn attach_surface(&mut self, surface: NativeSurface, width: u32, height: u32) -> Result<(), FfiError> {
            self.attach_surface_with_alpha(surface, width, height, false)
        }

        pub fn attach_surface_with_alpha(&mut self, surface: NativeSurface, width: u32, height: u32, transparent: bool) -> Result<(), FfiError> {
            let _pool = AutoreleasePool::push();
            let NativeSurface::Metal { ns_view } = surface else { return Err(FfiError::Backend("Metal requires NativeSurface::Metal")); };
            if ns_view == 0 { return Err(FfiError::Backend("null NSView")); }
            self.detach_surface();
            if self.qc_dl.is_null() {
                // SAFETY: loads system QuartzCore framework with RTLD_NOW | RTLD_LOCAL for `CAMetalLayer`.
                self.qc_dl = unsafe { dlopen(c"/System/Library/Frameworks/QuartzCore.framework/QuartzCore".as_ptr(), DARWIN_DLOPEN_FLAGS) };
            }
            // SAFETY: `CAMetalLayer` is provided by QuartzCore.
            let cls = unsafe { objc_getClass(c"CAMetalLayer".as_ptr()) };
            if cls.is_null() { return Err(FfiError::Backend("CAMetalLayer class unavailable")); }
            let layer = retain(objc_ret!(cls, sel_register(c"layer"), unsafe extern "C" fn(Id, Sel) -> Id));
            if layer.is_null() { return Err(FfiError::Backend("CAMetalLayer creation failed")); }
            let view = ns_view as Id;
            let timeout_sel = sel_register(c"setAllowsNextDrawableTimeout:");
            let tx_sel = sel_register(c"setPresentsWithTransaction:");
            // Apple AppKit layer-hosting contract: call `[view setLayer:metalLayer]` BEFORE `[view setWantsLayer:YES]`.
            let setup = objc_send!(layer, sel_register(c"setDevice:"), unsafe extern "C" fn(Id, Sel, Id), self.device)
                .and_then(|()| objc_send!(layer, sel_register(c"setPixelFormat:"), unsafe extern "C" fn(Id, Sel, usize), FMT_BGRA8_SRGB))
                .and_then(|()| objc_send!(layer, sel_register(c"setFramebufferOnly:"), unsafe extern "C" fn(Id, Sel, u8), 0u8))
                .and_then(|()| objc_send!(layer, sel_register(c"setOpaque:"), unsafe extern "C" fn(Id, Sel, u8), u8::from(!transparent)))
                .and_then(|()| objc_send!(layer, sel_register(c"setMaximumDrawableCount:"), unsafe extern "C" fn(Id, Sel, usize), FRAMES_IN_FLIGHT))
                .and_then(|()| objc_send!(layer, sel_register(c"setDisplaySyncEnabled:"), unsafe extern "C" fn(Id, Sel, u8), 1u8))
                .and_then(|()| if responds_to(layer, timeout_sel) { objc_send!(layer, timeout_sel, unsafe extern "C" fn(Id, Sel, u8), 0u8) } else { Ok(()) })
                .and_then(|()| if responds_to(layer, tx_sel) { objc_send!(layer, tx_sel, unsafe extern "C" fn(Id, Sel, u8), 0u8) } else { Ok(()) })
                .and_then(|()| objc_send!(layer, sel_register(c"setDrawableSize:"), unsafe extern "C" fn(Id, Sel, CGSize), CGSize { width: f64::from(width), height: f64::from(height) }))
                .map(|()| { sync_layer_scale(view, layer); })
                .and_then(|()| objc_send!(view, sel_register(c"setLayer:"), unsafe extern "C" fn(Id, Sel, Id), layer))
                .and_then(|()| objc_send!(view, sel_register(c"setWantsLayer:"), unsafe extern "C" fn(Id, Sel, u8), 1u8));
            if let Err(e) = setup { release(layer); return Err(e); }
            self.surface = Some(MetalSurface {
                ns_view: view,
                layer,
                format: FMT_BGRA8_SRGB,
                extent: [width, height],
                transparent,
                presents_with_transaction: false,
                tracker: DrawableTracker::default(),
            });
            self.ages.reset(4, [width, height]);
            Ok(())
        }

        pub fn set_surface_transparent(&mut self, transparent: bool) {
            if let Some(s) = self.surface.as_mut() && s.transparent != transparent {
                s.transparent = transparent;
                if !s.layer.is_null() {
                    objc_ret!(s.layer, sel_register(c"setOpaque:"), unsafe extern "C" fn(Id, Sel, u8), u8::from(!transparent));
                }
                self.ages.invalidate();
            }
        }

        pub fn detach_surface(&mut self) {
            let _pool = AutoreleasePool::push();
            let _ = self.finish();
            if let Some(s) = self.surface.take() {
                if !s.ns_view.is_null() {
                    // Restore a fresh backing `CALayer` (NEVER `nil`) so `AppKitWindow::present_rgba8`
                    // continues to have a live layer after detaching Metal.
                    // SAFETY: `CALayer` is provided by QuartzCore.
                    let ca_cls = unsafe { objc_getClass(c"CALayer".as_ptr()) };
                    if !ca_cls.is_null() {
                        let backing = objc_ret!(ca_cls, sel_register(c"layer"), unsafe extern "C" fn(Id, Sel) -> Id);
                        if !backing.is_null() {
                            sync_layer_scale(s.ns_view, backing);
                            objc_ret!(backing, sel_register(c"setOpaque:"), unsafe extern "C" fn(Id, Sel, u8), u8::from(!s.transparent));
                            objc_ret!(s.ns_view, sel_register(c"setLayer:"), unsafe extern "C" fn(Id, Sel, Id), backing);
                            objc_ret!(s.ns_view, sel_register(c"setWantsLayer:"), unsafe extern "C" fn(Id, Sel, u8), 1u8);
                        }
                    }
                }
                release(s.layer);
            }
        }

        fn ensure_target(&mut self, extent: [u32; 2], format: usize, bloom: bool) -> Result<(), FfiError> {
            let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), extent.map(u64::from));
            if let Some((e, f, _)) = self.target.as_mut() && *f == format && vw <= cw && vh <= ch && 4 * vw * vh >= cw * ch && (!bloom || self.target_cap == extent) {
                *e = extent;
                return Ok(());
            }
            let cap = if bloom { extent } else { [extent[0].div_ceil(256).max(1) * 256, extent[1].div_ceil(256).max(1) * 256] };
            let tex = make_tex(self.device, cap[0], cap[1], format, true)?;
            match self.target.replace((extent, format, tex)) {
                Some((pe, pf, pt)) if pf == format => {
                    if let Some((_, stale)) = self.grown_from.replace((pe, pt)) { self.retire(stale); }
                }
                Some((_, _, pt)) => {
                    self.retire(pt);
                    if let Some((_, stale)) = self.grown_from.take() { self.retire(stale); }
                }
                None => {}
            }
            (self.target_cap, self.fresh_target) = (cap, true);
            Ok(())
        }

        fn ensure_blur(&mut self, need: [u32; 2]) -> Result<(), FfiError> {
            if self.blur.0[0] >= need[0] && self.blur.0[1] >= need[1] && !self.blur.1.is_null() { return Ok(()); }
            let [w, h] = [need[0].max(64).next_multiple_of(64), need[1].max(64).next_multiple_of(64)];
            let tex = make_tex(self.device, w, h, FMT_RGBA16F, true)?;
            let old = core::mem::replace(&mut self.blur, ([w, h], tex)).1;
            self.retire(old);
            Ok(())
        }

        fn ensure_glyph_atlas(&mut self) -> Result<Id, FfiError> {
            if !self.glyph_atlas.is_null() { return Ok(self.glyph_atlas); }
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            let tex = make_tex(self.device, side, side, FMT_R16F, true)?;
            if let Err(e) = clear_tex_sync(self.queue, tex) { release(tex); return Err(e); }
            self.glyph_atlas = tex;
            Ok(tex)
        }

        fn ensure_post(&mut self, extent: [u32; 2], bloom: bool) -> Result<(), FfiError> {
            let ([cw, ch], [vw, vh]) = (self.post.cap.map(u64::from), extent.map(u64::from));
            let fits = !self.post.output.is_null() && vw <= cw && vh <= ch && 4 * vw * vh >= cw * ch && (!bloom || self.post.cap == extent);
            if fits && (!bloom || (self.post.extent == extent && !self.post.bloom[0].is_null())) {
                if self.post.extent != extent {
                    self.post.extent = extent;
                    if self.surface.is_none() { self.ages.set_extent(extent); }
                }
                return Ok(());
            }
            if !fits {
                let old_out = core::mem::replace(&mut self.post.output, null_mut());
                let old_bloom = core::mem::replace(&mut self.post.bloom, [null_mut(); 3]);
                self.retire(old_out);
                for t in old_bloom { self.retire(t); }
                let cap = if bloom { extent } else { [extent[0].div_ceil(256).max(1) * 256, extent[1].div_ceil(256).max(1) * 256] };
                self.post.output = make_tex(self.device, cap[0], cap[1], FMT_RGBA8_SRGB, true)?;
                (self.post.extent, self.post.cap, self.post.presented) = (extent, cap, false);
                if self.surface.is_none() { self.ages.reset(1, extent); }
            } else {
                let old_bloom = core::mem::replace(&mut self.post.bloom, [null_mut(); 3]);
                for t in old_bloom { self.retire(t); }
                self.post.extent = extent;
                if self.surface.is_none() { self.ages.set_extent(extent); }
            }
            if bloom && self.post.bloom[0].is_null() {
                let (mut w, mut h) = (extent[0], extent[1]);
                for slot in &mut self.post.bloom {
                    w = (w / 2).max(1); h = (h / 2).max(1);
                    *slot = make_tex(self.device, w, h, FMT_RGBA16F, true)?;
                }
            }
            Ok(())
        }

        // Lazy built-in MTLLibrary & entry-point loaders.
        fn ensure_quad_lib(&mut self) -> Result<(Id, Id), FfiError> {
            if !self.quad_lib.is_null() { return Ok((self.quad_lib, self.quad_vs)); }
            let lib = compile_lib(self.device, QUAD_MSL_SRC)?;
            let vs = match lib_fn_spec(lib, "vs_main", &[]) { Ok(f) => f, Err(e) => { release(lib); return Err(e); } };
            (self.quad_lib, self.quad_vs) = (lib, vs);
            Ok((lib, vs))
        }
        fn ensure_post_lib(&mut self) -> Result<(Id, Id, Id), FfiError> {
            if !self.post_lib.is_null() { return Ok((self.post_lib, self.post_vs, self.post_fs)); }
            let lib = compile_lib(self.device, POST_MSL_SRC)?;
            let vs = match lib_fn_spec(lib, "post_vs", &[]) { Ok(f) => f, Err(e) => { release(lib); return Err(e); } };
            let fs = match lib_fn_spec(lib, "post_fs", &[]) { Ok(f) => f, Err(e) => { release(vs); release(lib); return Err(e); } };
            (self.post_lib, self.post_vs, self.post_fs) = (lib, vs, fs);
            Ok((lib, vs, fs))
        }
        fn ensure_stroke_lib(&mut self) -> Result<(Id, Id), FfiError> {
            if !self.stroke_lib.is_null() { return Ok((self.stroke_lib, self.stroke_vs)); }
            let lib = compile_lib(self.device, STROKE_MSL_SRC)?;
            let vs = match lib_fn_spec(lib, "stroke_vs", &[]) { Ok(f) => f, Err(e) => { release(lib); return Err(e); } };
            (self.stroke_lib, self.stroke_vs) = (lib, vs);
            Ok((lib, vs))
        }

        fn quad_pipe(&mut self, fmt: usize, spec: u32) -> Result<Id, FfiError> {
            if let Some(&(_, _, p)) = self.quad_pipes.iter().find(|&&(f, s, _)| f == fmt && s == spec) { return Ok(p); }
            let (lib, vs) = self.ensure_quad_lib()?;
            let fs = lib_fn_spec(lib, "fs_main", &[(spec & 1) != 0, (spec & 2) != 0])?;
            let pso = make_pso(self.device, self.binary_archive, &mut self.pipeline_cache_dirty, vs, fs, fmt, Some((1, 5, 0)));
            release(fs);
            let pso = pso?;
            self.quad_pipes.push((fmt, spec, pso));
            Ok(pso)
        }
        fn stroke_pipe(&mut self, fmt: usize, spec: u32) -> Result<Id, FfiError> {
            if let Some(&(_, _, p)) = self.stroke_pipes.iter().find(|&&(f, s, _)| f == fmt && s == spec) { return Ok(p); }
            let (lib, vs) = self.ensure_stroke_lib()?;
            let fs = lib_fn_spec(lib, "stroke_fs", &[(spec & 1) != 0, (spec & 2) != 0, (spec & 4) != 0])?;
            let pso = make_pso(self.device, self.binary_archive, &mut self.pipeline_cache_dirty, vs, fs, fmt, Some((1, 5, 0)));
            release(fs);
            let pso = pso?;
            self.stroke_pipes.push((fmt, spec, pso));
            Ok(pso)
        }
        fn stroke_cov_pipe(&mut self) -> Result<Id, FfiError> {
            if !self.stroke_cov_pipe.is_null() { return Ok(self.stroke_cov_pipe); }
            let (lib, vs) = self.ensure_stroke_lib()?;
            let fs = lib_fn_spec(lib, "stroke_fs", &[false, false, false])?;
            let pso = make_pso(self.device, self.binary_archive, &mut self.pipeline_cache_dirty, vs, fs, FMT_RGBA16F, Some((1, 1, 4)));
            release(fs);
            self.stroke_cov_pipe = pso?;
            Ok(self.stroke_cov_pipe)
        }
        fn glyph_bake_pipe(&mut self) -> Result<Id, FfiError> {
            if !self.glyph_bake_pipe.is_null() { return Ok(self.glyph_bake_pipe); }
            let (lib, vs) = self.ensure_quad_lib()?;
            let fs = lib_fn_spec(lib, "fs_main", &[false, false])?;
            let pso = make_pso(self.device, self.binary_archive, &mut self.pipeline_cache_dirty, vs, fs, FMT_R16F, None);
            release(fs);
            self.glyph_bake_pipe = pso?;
            Ok(self.glyph_bake_pipe)
        }
        fn ensure_post_pipes(&mut self, need_over: bool) -> Result<(), FfiError> {
            let need = [true, true, need_over];
            if (0..3).all(|i| !need[i] || !self.post_pipes[i].is_null()) { return Ok(()); }
            let (_, vs, fs) = self.ensure_post_lib()?;
            let blends = [None, Some((1, 1, 0)), Some((1, 5, 0))];
            for i in 0..3 {
                if need[i] && self.post_pipes[i].is_null() {
                    self.post_pipes[i] = make_pso(self.device, self.binary_archive, &mut self.pipeline_cache_dirty, vs, fs, FMT_RGBA16F, blends[i])?;
                }
            }
            Ok(())
        }
        fn present_pipe(&mut self, fmt: usize) -> Result<Id, FfiError> {
            if let Some(&(_, p)) = self.present_pipes.iter().find(|&&(f, _)| f == fmt) { return Ok(p); }
            let (_, vs, fs) = self.ensure_post_lib()?;
            let pso = make_pso(self.device, self.binary_archive, &mut self.pipeline_cache_dirty, vs, fs, fmt, None)?;
            self.present_pipes.push((fmt, pso));
            Ok(pso)
        }
        fn shader_fn(&mut self, id: u64, msl: &str) -> Result<Id, FfiError> {
            if let Some(&(_, _, fs)) = self.shaders.iter().find(|s| s.0 == id) { return Ok(fs); }
            let lib = compile_lib(self.device, msl).map_err(|_| FfiError::Backend("custom MSL shader rejected by Metal"))?;
            let fs = match lib_fn_spec(lib, "fs_main", &[]) {
                Ok(f) => f,
                Err(e) => { release(lib); return Err(e); }
            };
            self.shaders.push((id, lib, fs));
            Ok(fs)
        }
        #[allow(clippy::too_many_arguments)]
        fn blend_pipe(&mut self, shader_id: u64, msl: Option<&str>, fmt: usize, blend: BlendMode, uncovered: bool, ldr: bool, has_clip: bool) -> Result<Id, FfiError> {
            let clip = has_clip && shader_id == 0;
            if shader_id == 0 && blend == BlendMode::SrcOver && !uncovered {
                return self.quad_pipe(fmt, quad_spec_flags(ldr, clip));
            }
            if let Some(&(_, _, _, _, _, pso)) = self.blended_pipes.iter().find(|p| p.0 == shader_id && p.1 == fmt && p.2 == blend && p.3 == uncovered && p.4 == clip) { return Ok(pso); }
            let (qlib, qvs) = self.ensure_quad_lib()?;
            let (fs, owned) = match msl {
                Some(src) => (self.shader_fn(shader_id, src)?, false),
                None => (lib_fn_spec(qlib, "fs_main", &[ldr, clip])?, true),
            };
            let pso = make_pso_att(self.device, self.binary_archive, &mut self.pipeline_cache_dirty, qvs, fs, fmt, metal_blend_att(blend, uncovered));
            if owned { release(fs); }
            let pso = pso.map_err(|_| FfiError::Backend("custom Metal blend pipeline failed"))?;
            self.blended_pipes.push((shader_id, fmt, blend, uncovered, clip, pso));
            Ok(pso)
        }
        #[allow(clippy::too_many_arguments)]
        fn prepare_frame_pipes(&mut self, first: Id, fmt: usize, ldr: bool, has_clip: bool, stream: &CommandStream<'_>, shaders: &[GpuShader<'_>], out: &mut Vec<Id>, out_blends: &mut Vec<(Option<u32>, BlendMode, Id, Id)>) -> Result<(), FfiError> {
            out.clear();
            out.push(first);
            out_blends.clear();
            for &cmd in stream.commands() {
                let GpuCommand::BindShader(slot, blend) = cmd else { continue };
                if out_blends.iter().any(|e| e.0 == slot && e.1 == blend) { continue; }
                let (id, msl) = match slot {
                    None => (0u64, None),
                    Some(s) => {
                        let sh = shaders.get(s as usize).ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?;
                        (sh.id, Some(sh.msl))
                    }
                };
                let p1 = self.blend_pipe(id, msl, fmt, blend, false, ldr, has_clip)?;
                let p2 = if blend == BlendMode::Multiply { self.blend_pipe(id, msl, fmt, blend, true, ldr, has_clip)? } else { null_mut() };
                out_blends.push((slot, blend, p1, p2));
            }
            Ok(())
        }
        fn effect_pipes(&mut self, shaders: &[GpuShader<'_>], out: &mut Vec<Id>) -> Result<(), FfiError> {
            out.clear();
            if shaders.is_empty() { return Ok(()); }
            let (_, post_vs, _) = self.ensure_post_lib()?;
            for sh in shaders {
                if let Some(&(_, _, pso)) = self.effect_shaders.iter().find(|s| s.0 == sh.id) { out.push(pso); continue; }
                let lib = compile_lib(self.device, sh.msl).map_err(|_| FfiError::Backend("custom MSL effect shader rejected by Metal"))?;
                let fs = match lib_fn_spec(lib, "effect_fs", &[]) {
                    Ok(f) => f,
                    Err(e) => { release(lib); return Err(e); }
                };
                let pso = make_pso(self.device, self.binary_archive, &mut self.pipeline_cache_dirty, post_vs, fs, FMT_RGBA16F, None);
                release(fs);
                match pso {
                    Ok(p) => { self.effect_shaders.push((sh.id, lib, p)); out.push(p); }
                    Err(_) => { release(lib); return Err(FfiError::Backend("custom Metal effect pipeline failed")); }
                }
            }
            Ok(())
        }

        /// Pre-compiles custom MSL fragment shaders into the persistent `MTLBinaryArchive` and flushes it to disk.
        pub fn warm_shaders(&mut self, shaders: &[(u64, &str)]) -> Result<(), FfiError> {
            let _pool = AutoreleasePool::push();
            for &(id, msl) in shaders {
                if msl.is_empty() { continue; }
                self.blend_pipe(id, Some(msl), FMT_RGBA16F, BlendMode::SrcOver, false, false, false)?;
            }
            self.save_binary_archive();
            Ok(())
        }

        /// Persists the `MTLBinaryArchive` atomically to disk when new pipelines have been added.
        pub fn save_binary_archive(&mut self) {
            if self.binary_archive.is_null() || !self.pipeline_cache_dirty { return; }
            let _pool = AutoreleasePool::push();
            let Some(path) = self.pipeline_cache_path.as_ref() else { return; };
            if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
            let tmp = unique_cache_tmp_path(path);
            let Some(url) = file_url(&tmp) else { return; };
            let mut err: Id = null_mut();
            let ok = objc_ret!(self.binary_archive, sel_register(c"serializeToURL:error:"), unsafe extern "C" fn(Id, Sel, Id, *mut Id) -> u8, url, &mut err);
            if ok != 0 {
                if std::fs::rename(&tmp, path).is_ok() { self.pipeline_cache_dirty = false; }
                else { let _ = std::fs::remove_file(&tmp); }
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }

        fn atlas_tex(&self, id: AtlasTextureId) -> Id {
            self.atlases.iter().find(|(_, d)| d.id == id).map_or(self.dummy_tex, |&(t, _)| t)
        }

        #[allow(clippy::too_many_arguments)]
        pub fn execute(&mut self, stream: &CommandStream<'_>, ssbo: [(usize, usize); 2], record_copies: &[(usize, usize, usize)], atlas: &[AtlasUploadDesc<'_>], clear_color: Option<[f32; 4]>, viewport: [u32; 2], hdr_peak: f32, damage: Option<[u32; 4]>, shaders: &[GpuShader<'_>], fx: &GpuFrameEffects<'_>) -> Result<DispatchStats, FfiError> {
            let _pool = AutoreleasePool::push();
            self.execute_inner(stream, ssbo, record_copies, atlas, clear_color, viewport, hdr_peak, damage, shaders, fx)
        }

        #[allow(clippy::too_many_arguments)]
        fn execute_inner(&mut self, stream: &CommandStream<'_>, ssbo: [(usize, usize); 2], record_copies: &[(usize, usize, usize)], atlas: &[AtlasUploadDesc<'_>], clear_color: Option<[f32; 4]>, viewport: [u32; 2], hdr_peak: f32, damage: Option<[u32; 4]>, shaders: &[GpuShader<'_>], fx: &GpuFrameEffects<'_>) -> Result<DispatchStats, FfiError> {
            let max_ring = ssbo.iter().map(|&(o, l)| o + l).chain(record_copies.iter().map(|&(s, _, l)| s + l)).max().unwrap_or(0);
            self.ensure_staging(max_ring)?;
            let max_records = record_copies.iter().map(|&(_, d, l)| d + l).max().unwrap_or(0);
            self.ensure_records(max_records)?;
            let config = self.config.or_else(|| self.surface.is_some().then(PresentConfig::default));
            let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
            let has_fx = !fx.is_empty() || stream.commands().iter().any(|c| matches!(c, GpuCommand::BackdropBlur(_) | GpuCommand::PushLayer(_)));
            let effects = !shaders.is_empty() || has_fx || stream.commands().iter().any(|c| matches!(c, GpuCommand::BindShader(_, _)));
            if damage.is_none() { self.opaque = clear_color.is_some_and(|c| c[3] >= 1.0); }
            let hdr = self.needs_hdr(hdr_peak, effects);
            if hdr && changed { self.hdr_until = self.frames + HDR_HOLD; }
            let format = self.frame_format(hdr, changed);
            let bloom = config.is_some_and(|c| c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold);
            if self.switches_target(hdr_peak, effects, damage) { return Err(FfiError::NeedsFullFrame); }
            self.ensure_target(viewport, format, bloom)?;
            let ldr = format != FMT_RGBA16F;
            let k = self.active_slot % FRAMES_IN_FLIGHT;
            self.wait_slot(k)?;
            if has_fx { self.fx_pools[k].reset_frame(); }

            let mut has_stroke = false;
            let mut scratch_need: Option<[u32; 2]> = None;
            for c in stream.commands() {
                if let GpuCommand::DrawStroke(s) = c {
                    has_stroke = true;
                    if s.union {
                        let e = stroke_window_extent(s.window);
                        if e[0] > 0 && e[1] > 0 {
                            scratch_need = Some(match scratch_need { Some(a) => [a[0].max(e[0]), a[1].max(e[1])], None => e });
                        }
                    }
                }
            }
            if let Some(need) = scratch_need { self.ensure_blur(need)?; }
            let glyph_bake = self.glyph_bake.take();
            let glyph_tex = if glyph_bake.is_some() { self.ensure_glyph_atlas()? } else if !self.glyph_atlas.is_null() { self.glyph_atlas } else { self.dummy_tex };
            let frame_spec = consume_frame_spec(&mut self.frame_spec);
            let has_clip = (frame_spec & 2) != 0;
            let has_stroke_grad = (frame_spec & 4) != 0;
            let first = self.quad_pipe(format, quad_spec_flags(ldr, has_clip))?;
            let stroke_direct = if has_stroke { self.stroke_pipe(format, stroke_spec_flags(ldr, has_clip, has_stroke_grad))? } else { null_mut() };
            let stroke_cov = if scratch_need.is_some() { self.stroke_cov_pipe()? } else { null_mut() };
            let glyph_bake_pipe = if glyph_bake.is_some() { self.glyph_bake_pipe()? } else { null_mut() };
            if bloom || has_fx { self.ensure_post_pipes(has_fx)?; }

            let mut pipelines = core::mem::take(&mut self.frame_pipes);
            let mut blend_pipes = core::mem::take(&mut self.frame_blend_pipes);
            let mut eff_pipes = core::mem::take(&mut self.frame_effect_pipes);
            let prep = self.prepare_frame_pipes(first, format, ldr, has_clip, stream, shaders, &mut pipelines, &mut blend_pipes)
                .and_then(|()| self.effect_pipes(fx.effect_shaders, &mut eff_pipes));
            if let Err(e) = prep {
                (self.frame_pipes, self.frame_blend_pipes, self.frame_effect_pipes) = (pipelines, blend_pipes, eff_pipes);
                return Err(e);
            }

            let mut drawable: Id = null_mut();
            let mut present_tex: Id = null_mut();
            let mut present_fmt = FMT_RGBA8_SRGB;
            let mut present_ext = viewport;
            let mut present_img_idx = 0usize;
            let mut present_mode = MetalPresentMode::Async;
            if config.is_some() && changed {
                if let Some(surf) = self.surface.as_mut() {
                    let extent_changed = surf.extent != viewport;
                    if extent_changed {
                        let _ = objc_send!(surf.layer, sel_register(c"setDrawableSize:"), unsafe extern "C" fn(Id, Sel, CGSize), CGSize { width: f64::from(viewport[0]), height: f64::from(viewport[1]) });
                        sync_layer_scale(surf.ns_view, surf.layer);
                        surf.extent = viewport;
                        surf.tracker.reset();
                        self.ages.reset(4, viewport);
                    }
                    present_mode = resolve_present_mode(extent_changed, self.live_resize, view_in_live_resize(surf.ns_view));
                    let want_tx = present_mode == MetalPresentMode::Transaction;
                    if surf.presents_with_transaction != want_tx {
                        let tx_sel = sel_register(c"setPresentsWithTransaction:");
                        if responds_to(surf.layer, tx_sel) {
                            let _ = objc_send!(surf.layer, tx_sel, unsafe extern "C" fn(Id, Sel, u8), u8::from(want_tx));
                            surf.presents_with_transaction = want_tx;
                        } else {
                            present_mode = MetalPresentMode::Async;
                        }
                    }
                    drawable = objc_ret!(surf.layer, sel_register(c"nextDrawable"), unsafe extern "C" fn(Id, Sel) -> Id);
                    if !drawable.is_null() {
                        present_tex = objc_ret!(drawable, sel_register(c"texture"), unsafe extern "C" fn(Id, Sel) -> Id);
                        present_fmt = surf.format;
                        present_ext = surf.extent;
                        let (idx, evicted) = surf.tracker.slot_for(present_tex as usize);
                        present_img_idx = idx;
                        if evicted { self.ages.invalidate(); }
                    } else {
                        // Drawable unavailable (window occluded/minimized): mark all drawables stale so next present recovers.
                        self.ages.invalidate();
                    }
                } else {
                    self.ensure_post(viewport, bloom)?;
                    present_tex = self.post.output;
                    present_fmt = FMT_RGBA8_SRGB;
                }
                if bloom { self.ensure_post(viewport, true)?; }
            }

            let cb = objc_ret!(self.queue, sel_register(c"commandBuffer"), unsafe extern "C" fn(Id, Sel) -> Id);
            if cb.is_null() {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared);
                (self.frame_pipes, self.frame_blend_pipes, self.frame_effect_pipes) = (pipelines, blend_pipes, eff_pipes);
                return Err(FfiError::Backend("Metal commandBuffer failed"));
            }
            if self.compute.has_pending() {
                let ops = self.compute.take_pending();
                if let Err(e) = self.compute.encode_batch(self.device, cb, k, &self.atlases, &ops) {
                    (self.frame_pipes, self.frame_blend_pipes, self.frame_effect_pipes) = (pipelines, blend_pipes, eff_pipes);
                    return Err(e);
                }
            }
            let (_, _, tgt_tex) = self.target.ok_or(FfiError::Backend("missing Metal target"))?;
            if self.fresh_target {
                if let Some(([ow, oh], old_tex)) = self.grown_from {
                    if ow < viewport[0] || oh < viewport[1] { clear_tex_in_cb(cb, tgt_tex)?; }
                    let blit = objc_ret!(cb, sel_register(c"blitCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
                    if !blit.is_null() {
                        let sz = MTLSize { width: ow.min(viewport[0]) as usize, height: oh.min(viewport[1]) as usize, depth: 1 };
                        let z = MTLOrigin { x: 0, y: 0, z: 0 };
                        let _ = objc_send!(blit, sel_register(c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:"),
                            unsafe extern "C" fn(Id, Sel, Id, usize, usize, MTLOrigin, MTLSize, Id, usize, usize, MTLOrigin),
                            old_tex, 0usize, 0usize, z, sz, tgt_tex, 0usize, 0usize, z);
                        let _ = objc_send!(blit, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel));
                    }
                } else if damage.is_some() || clear_color.is_none() {
                    clear_tex_in_cb(cb, tgt_tex)?;
                }
            }
            // GPU-timeline copy for persistent record uploads (no CPU/GPU race across 3 in-flight frames).
            if record_copies.iter().any(|&(_, _, l)| l > 0) {
                let blit = objc_ret!(cb, sel_register(c"blitCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
                if blit.is_null() {
                    (self.frame_pipes, self.frame_blend_pipes, self.frame_effect_pipes) = (pipelines, blend_pipes, eff_pipes);
                    return Err(FfiError::Backend("Metal blitCommandEncoder failed"));
                }
                for &(src, dst, len) in record_copies {
                    if len > 0 {
                        let _ = objc_send!(blit, sel_register(c"copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:"),
                            unsafe extern "C" fn(Id, Sel, Id, usize, Id, usize, usize),
                            self.staging_buf, src, self.records_buf, dst, len);
                    }
                }
                let _ = objc_send!(blit, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel));
            }

            let ramp_tex = self.atlas_tex(AtlasTextureId::COLOR_RAMP);
            let tex_slots = [
                self.atlas_tex(AtlasTextureId::GLYPH_CURVES),
                ramp_tex,
                if self.blur.1.is_null() { self.dummy_tex } else { self.blur.1 },
                self.atlas_tex(AtlasTextureId::IMAGES),
                self.atlas_tex(AtlasTextureId::SHADER_DATA),
                glyph_tex,
            ];
            let (atlas_off, atlas_end) = atlas_staging_range(self.ring_capacity, k);
            let ctx = MetalContext {
                target: tgt_tex, target_extent: viewport, staging_buf: self.staging_buf, records_buf: self.records_buf, ssbo,
                atlas_staging_offset: atlas_off, atlas_staging_end: atlas_end,
                sampler: self.sampler, dummy_tex: self.dummy_tex, tex_slots, blur_scratch: self.blur.1, stroke_direct, stroke_cov,
            };
            let mut fx_pool = core::mem::take(&mut self.fx_pools[k]);
            // SAFETY: all Metal objects in `ctx`, `pipelines`, `atlases`, and `staging_ptr` are live for this call.
            let mut exec = unsafe { MetalFfiExecutor::new(null_mut(), cb, drawable, &pipelines, self.staging_ptr, self.ring_capacity, &self.atlases) };
            // SAFETY: `ctx` holds live Metal objects owned by `self`.
            unsafe { exec.set_context(ctx); }
            exec.set_blend_pipes(&blend_pipes);
            if let Some((first_p, count_p, clear_p)) = glyph_bake {
                // SAFETY: `glyph_tex` and `glyph_bake_pipe` belong to `self` and outlive `cb`.
                unsafe { exec.set_glyph_bake((glyph_tex, glyph_bake_pipe, first_p, count_p, clear_p)); }
            }
            if has_fx {
                exec.set_fx(effects::MetalFx {
                    device: self.device, cb, pool: &mut fx_pool, post_pipes: self.post_pipes,
                    effect_pipes: &eff_pipes, staging_buf: self.staging_buf, styles_off: ssbo[1].0,
                    sampler: self.sampler, ramp_tex, dummy_tex: self.dummy_tex, fx: *fx,
                });
            }
            // SAFETY: `staging_ptr` maps `ring_capacity` bytes in shared storage.
            let ring = unsafe { core::slice::from_raw_parts(self.staging_ptr, self.ring_capacity) };
            let stats = dispatch_stream(&mut exec, stream, ring, atlas, clear_color, SurfaceId(0));
            drop(exec);
            self.fx_pools[k] = fx_pool;
            (self.frame_pipes, self.frame_blend_pipes, self.frame_effect_pipes) = (pipelines, blend_pipes, eff_pipes);
            let damage_tiles_len = core::mem::take(&mut self.damage_tiles_len);
            let stats = match stats { Ok(s) => s, Err(e) => { self.ages.invalidate(); return Err(e); } };

            if let Some(cfg) = config && !present_tex.is_null() {
                if bloom || present_ext != viewport { self.ages.invalidate(); }
                let area = if present_ext == viewport { self.ages.present(present_img_idx, damage) } else { [0, 0, present_ext[0], present_ext[1]] };
                let mut copy_tiles_buf = [[0u32; 4]; 16];
                let copy_tiles_n = if !bloom && present_ext == viewport && damage == Some(area) && damage_tiles_len > 0 && (self.surface.is_some() || self.post.presented) {
                    clamp_damage_tiles(&self.damage_tiles[..damage_tiles_len], viewport, &mut copy_tiles_buf)
                } else { 0 };
                let copy_tiles = &copy_tiles_buf[..copy_tiles_n];
                if ldr && present_ext == viewport {
                    let fallback = [if area[2] > 0 && area[3] > 0 { area } else { [0, 0, viewport[0], viewport[1]] }];
                    let rects: &[[u32; 4]] = if !copy_tiles.is_empty() { copy_tiles } else { &fallback };
                    let blit = objc_ret!(cb, sel_register(c"blitCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
                    if !blit.is_null() {
                        for &[ax, ay, aw, ah] in rects {
                            let (w, h) = (aw.min(viewport[0].saturating_sub(ax)), ah.min(viewport[1].saturating_sub(ay)));
                            if w == 0 || h == 0 { continue; }
                            let orig = MTLOrigin { x: ax as usize, y: ay as usize, z: 0 };
                            let sz = MTLSize { width: w as usize, height: h as usize, depth: 1 };
                            let _ = objc_send!(blit, sel_register(c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:"),
                                unsafe extern "C" fn(Id, Sel, Id, usize, usize, MTLOrigin, MTLSize, Id, usize, usize, MTLOrigin),
                                tgt_tex, 0usize, 0usize, orig, sz, present_tex, 0usize, 0usize, orig);
                        }
                        let _ = objc_send!(blit, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel));
                    }
                } else {
                    self.record_post(cb, cfg, bloom, tgt_tex, viewport, present_tex, present_fmt, present_ext, area, copy_tiles)?;
                }
            }
            if !drawable.is_null() {
                match present_mode {
                    MetalPresentMode::Async => {
                        objc_send!(cb, sel_register(c"presentDrawable:"), unsafe extern "C" fn(Id, Sel, Id), drawable)?;
                        objc_send!(cb, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel))?;
                    }
                    MetalPresentMode::Transaction => {
                        // Apple CAMetalLayer.presentsWithTransaction contract: commit, waitUntilScheduled, then present drawable.
                        objc_send!(cb, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel))?;
                        objc_send!(cb, sel_register(c"waitUntilScheduled"), unsafe extern "C" fn(Id, Sel))?;
                        objc_send!(drawable, sel_register(c"present"), unsafe extern "C" fn(Id, Sel))?;
                    }
                }
            } else {
                if config.is_some() && changed && self.surface.is_none() {
                    self.post.presented = true;
                }
                objc_send!(cb, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel))?;
            }
            self.frames += 1;
            self.slots[k] = MetalSlot { cb: retain(cb), frame: self.frames };
            self.active_slot = (k + 1) % FRAMES_IN_FLIGHT;
            if let Some((_, old_tex)) = self.grown_from.take() { self.retire(old_tex); }
            self.records_used = self.records_used.max(max_records);
            self.fresh_target = false;
            self.direct = ldr;
            Ok(stats)
        }

        #[allow(clippy::too_many_arguments)]
        fn record_post(&mut self, cb: Id, cfg: PresentConfig, bloom: bool, tgt_tex: Id, viewport: [u32; 2], out_tex: Id, out_fmt: usize, ext: [u32; 2], area: [u32; 4], copy_tiles: &[[u32; 4]]) -> Result<(), FfiError> {
            let mut bloom_src = self.dummy_tex;
            if bloom {
                let mut dims = [[0u32; 2]; 3];
                let (mut w, mut h) = (ext[0], ext[1]);
                for d in &mut dims { w = (w / 2).max(1); h = (h / 2).max(1); *d = [w, h]; }
                let mut src = tgt_tex;
                for (i, &d) in dims.iter().enumerate() {
                    let push = [1.0 / d[0] as f32, 1.0 / d[1] as f32, if i == 0 { 0.0 } else { 1.0 }, cfg.bloom_threshold, 0.0, 0.0, 0.0, 0.0];
                    self.post_pass_rects(cb, self.post.bloom[i], d, &[[0, 0, d[0], d[1]]], self.post_pipes[0], src, self.dummy_tex, push, false)?;
                    src = self.post.bloom[i];
                }
                for i in (0..2).rev() {
                    let d = dims[i];
                    let push = [1.0 / d[0] as f32, 1.0 / d[1] as f32, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0];
                    self.post_pass_rects(cb, self.post.bloom[i], d, &[[0, 0, d[0], d[1]]], self.post_pipes[1], self.post.bloom[i + 1], self.dummy_tex, push, true)?;
                }
                bloom_src = self.post.bloom[0];
            }
            let pipe = self.present_pipe(out_fmt)?;
            let srgb_hw = out_fmt == FMT_RGBA8_SRGB || out_fmt == FMT_BGRA8_SRGB;
            let uv_scale = present_uv_scale(viewport, self.target_cap, ext);
            let premul = out_tex != self.post.output && self.surface.as_ref().is_some_and(|s| s.transparent);
            let push = [uv_scale[0], uv_scale[1], 3.0, if premul { 1.0 } else { 0.0 },
                if bloom { cfg.bloom_intensity } else { 0.0 }, cfg.exposure, if cfg.dither { 1.0 / 255.0 } else { 0.0 }, if srgb_hw { 0.0 } else { 1.0 }];
            let fallback = [if area[2] > 0 && area[3] > 0 { area } else { [0, 0, ext[0], ext[1]] }];
            let rects: &[[u32; 4]] = if !copy_tiles.is_empty() { copy_tiles } else { &fallback };
            let load = !copy_tiles.is_empty() || fallback[0] != [0, 0, ext[0], ext[1]];
            self.post_pass_rects(cb, out_tex, ext, rects, pipe, tgt_tex, bloom_src, push, load)
        }

        #[allow(clippy::too_many_arguments)]
        fn post_pass_rects(&self, cb: Id, dst: Id, [w, h]: [u32; 2], rects: &[[u32; 4]], pipe: Id, src: Id, bloom: Id, push: [f32; 8], load: bool) -> Result<(), FfiError> {
            // SAFETY: `MTLRenderPassDescriptor` is a standard Metal class.
            let rpd = objc_ret!(unsafe { objc_getClass(c"MTLRenderPassDescriptor".as_ptr()) }, sel_register(c"renderPassDescriptor"), unsafe extern "C" fn(Id, Sel) -> Id);
            let atts = objc_ret!(rpd, sel_register(c"colorAttachments"), unsafe extern "C" fn(Id, Sel) -> Id);
            let att0 = objc_ret!(atts, sel_register(c"objectAtIndexedSubscript:"), unsafe extern "C" fn(Id, Sel, usize) -> Id, 0usize);
            objc_send!(att0, sel_register(c"setTexture:"), unsafe extern "C" fn(Id, Sel, Id), dst)?;
            objc_send!(att0, sel_register(c"setLoadAction:"), unsafe extern "C" fn(Id, Sel, usize), if load { 1usize } else { 0usize })?;
            objc_send!(att0, sel_register(c"setStoreAction:"), unsafe extern "C" fn(Id, Sel, usize), 1usize)?;
            let enc = objc_ret!(cb, sel_register(c"renderCommandEncoderWithDescriptor:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, rpd);
            if enc.is_null() { return Err(FfiError::Backend("Metal post render encoder failed")); }
            let vp = MTLViewport { origin_x: 0.0, origin_y: 0.0, width: f64::from(w), height: f64::from(h), znear: 0.0, zfar: 1.0 };
            objc_send!(enc, sel_register(c"setViewport:"), unsafe extern "C" fn(Id, Sel, MTLViewport), vp)?;
            objc_send!(enc, sel_register(c"setRenderPipelineState:"), unsafe extern "C" fn(Id, Sel, Id), pipe)?;
            objc_send!(enc, sel_register(c"setFragmentBytes:length:atIndex:"), unsafe extern "C" fn(Id, Sel, *const c_void, usize, usize), push.as_ptr().cast(), 32usize, 0usize)?;
            if !self.staging_buf.is_null() {
                objc_send!(enc, sel_register(c"setFragmentBuffer:offset:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize, usize), self.staging_buf, 0usize, 1usize)?;
            }
            objc_send!(enc, sel_register(c"setFragmentTexture:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), src, 0usize)?;
            objc_send!(enc, sel_register(c"setFragmentTexture:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), bloom, 1usize)?;
            objc_send!(enc, sel_register(c"setFragmentTexture:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), self.dummy_tex, 2usize)?;
            objc_send!(enc, sel_register(c"setFragmentSamplerState:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), self.sampler, 0usize)?;
            for &[sx, sy, sw, sh] in rects {
                let (rw, rh) = (sw.min(w.saturating_sub(sx)), sh.min(h.saturating_sub(sy)));
                if rw == 0 || rh == 0 { continue; }
                let s = MTLScissorRect { x: sx as usize, y: sy as usize, width: rw as usize, height: rh as usize };
                objc_send!(enc, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), s)?;
                objc_send!(enc, sel_register(c"drawPrimitives:vertexStart:vertexCount:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize), MTL_PRIMITIVE_TYPE_TRIANGLE, 0usize, 3usize)?;
            }
            objc_send!(enc, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))
        }

        /// Reads back `w x h` pixels (`bpp` bytes/pixel) from a `Private` texture via a shared staging blit.
        fn readback_tex(&mut self, tex: Id, [w, h]: [u32; 2], bpp: usize) -> Result<Vec<u8>, FfiError> {
            self.finish()?;
            let _pool = AutoreleasePool::push();
            let row = (w as usize) * bpp;
            let total = row * (h as usize);
            if total == 0 { return Ok(Vec::new()); }
            let buf = objc_ret!(self.device, sel_register(c"newBufferWithLength:options:"), unsafe extern "C" fn(Id, Sel, usize, usize) -> Id, total, RES_SHARED);
            if buf.is_null() { return Err(FfiError::Backend("Metal readback staging buffer allocation failed")); }
            let cb = objc_ret!(self.queue, sel_register(c"commandBuffer"), unsafe extern "C" fn(Id, Sel) -> Id);
            if cb.is_null() { release(buf); return Err(FfiError::Backend("Metal commandBuffer failed")); }
            let blit = objc_ret!(cb, sel_register(c"blitCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
            if blit.is_null() { release(buf); return Err(FfiError::Backend("Metal blitCommandEncoder failed")); }
            let orig = MTLOrigin { x: 0, y: 0, z: 0 };
            let sz = MTLSize { width: w as usize, height: h as usize, depth: 1 };
            let r = objc_send!(blit, sel_register(c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:"),
                unsafe extern "C" fn(Id, Sel, Id, usize, usize, MTLOrigin, MTLSize, Id, usize, usize, usize),
                tex, 0usize, 0usize, orig, sz, buf, 0usize, row, total)
                .and_then(|()| objc_send!(blit, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel)))
                .and_then(|()| objc_send!(cb, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel)))
                .and_then(|()| objc_send!(cb, sel_register(c"waitUntilCompleted"), unsafe extern "C" fn(Id, Sel)));
            let status = objc_ret!(cb, sel_register(c"status"), unsafe extern "C" fn(Id, Sel) -> usize);
            if r.is_err() || status == CB_STATUS_ERROR {
                release(buf);
                if status == CB_STATUS_ERROR { self.device_lost = true; }
                return Err(FfiError::Backend("Metal texture readback blit failed"));
            }
            let ptr = objc_ret!(buf, sel_register(c"contents"), unsafe extern "C" fn(Id, Sel) -> *const u8);
            let out = if ptr.is_null() {
                release(buf);
                return Err(FfiError::Backend("Metal readback buffer contents null"));
            } else {
                // SAFETY: GPU completed the blit above; `ptr` holds `total` readable bytes.
                unsafe { core::slice::from_raw_parts(ptr, total) }.to_vec()
            };
            release(buf);
            Ok(out)
        }

        /// Reads back the linear RGBA16F offscreen target (macOS GPU-vs-CPU parity oracle).
        pub fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
            let (_, fmt, tex) = self.target.ok_or(FfiError::Backend("no Metal render target"))?;
            if fmt != FMT_RGBA16F { return Err(FfiError::Backend("Metal target is not RGBA16Float")); }
            let raw = self.readback_tex(tex, viewport, 8)?;
            Ok(raw.as_chunks::<8>().0.iter().map(|px| [
                f16_to_f32(u16::from_le_bytes([px[0], px[1]])), f16_to_f32(u16::from_le_bytes([px[2], px[3]])),
                f16_to_f32(u16::from_le_bytes([px[4], px[5]])), f16_to_f32(u16::from_le_bytes([px[6], px[7]])),
            ]).collect())
        }

        /// Reads back the RGBA8 offscreen present image (macOS GPU-vs-CPU parity oracle).
        pub fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
            if self.post.output.is_null() || !self.post.presented { return Err(FfiError::Backend("no Metal offscreen present output")); }
            self.readback_tex(self.post.output, self.post.extent, 4)
        }
    }

    impl Drop for MetalDevice {
        fn drop(&mut self) {
            {
                let _pool = AutoreleasePool::push();
                let _ = self.finish();
                self.save_binary_archive();
                self.detach_surface();
                self.compute.destroy();
                for p in &mut self.fx_pools { p.destroy(); }
                for (_, obj) in self.graveyard.drain(..) { release(obj); }
                for (_, _, _, _, _, pso) in self.blended_pipes.drain(..) { release(pso); }
                for (_, lib, pso) in self.effect_shaders.drain(..) { release(pso); release(lib); }
                for (_, lib, fs) in self.shaders.drain(..) { release(fs); release(lib); }
                for (_, _, p) in self.quad_pipes.drain(..) { release(p); }
                for (_, _, p) in self.stroke_pipes.drain(..) { release(p); }
                for (_, p) in self.present_pipes.drain(..) { release(p); }
                for (t, _) in self.atlases.drain(..) { release(t); }
                if let Some((_, _, t)) = self.target.take() { release(t); }
                if let Some((_, t)) = self.grown_from.take() { release(t); }
                release(self.glyph_atlas);
                release(self.blur.1);
                release(self.post.output);
                for t in self.post.bloom { release(t); }
                for p in [self.stroke_cov_pipe, self.glyph_bake_pipe, self.post_pipes[0], self.post_pipes[1], self.post_pipes[2]] { release(p); }
                for o in [self.quad_vs, self.post_vs, self.post_fs, self.stroke_vs, self.quad_lib, self.post_lib, self.stroke_lib, self.binary_archive, self.staging_buf, self.records_buf, self.dummy_tex, self.sampler] { release(o); }
                if self.device_lost {
                    SHARED_METAL.invalidate(&self.shared);
                }
            }
            // SAFETY: dlopen handle acquired in `attach_surface_with_alpha`, closed once on drop.
            // `self.shared` (`MTLDevice`, `MTLCommandQueue`, `Metal.framework`) drops after this block once the final instance closes.
            if !self.qc_dl.is_null() { unsafe { dlclose(self.qc_dl); } }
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
        assert_eq!(resolve_present_mode(false, false, false), MetalPresentMode::Async);
        assert_eq!(resolve_present_mode(true, false, false), MetalPresentMode::Transaction);
        assert_eq!(resolve_present_mode(false, true, false), MetalPresentMode::Transaction);
        assert_eq!(resolve_present_mode(false, false, true), MetalPresentMode::Transaction);
        assert_eq!(resolve_present_mode(true, true, true), MetalPresentMode::Transaction);
    }

    #[test]
    fn binary_archive_tmp_paths_are_unique_across_threads() {
        let base = PathBuf::from("/tmp/morf-metal-test/metal-pso-0001.mtlarc");
        let pid_tag = format!(".tmp.{}.", std::process::id());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let b = base.clone();
                std::thread::spawn(move || (0..16).map(|_| unique_cache_tmp_path(&b)).collect::<Vec<_>>())
            })
            .collect();
        let mut seen = HashSet::new();
        for h in handles {
            for p in h.join().expect("thread") {
                assert_eq!(p.parent(), base.parent());
                let name = p.file_name().expect("file_name").to_string_lossy();
                assert!(name.starts_with("metal-pso-0001.mtlarc.tmp."), "unexpected tmp format: {name}");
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
            fn drop(&mut self) { DROPS.fetch_add(1, Ordering::SeqCst); }
        }

        let reg: SharedDeviceRegistry<DummyDev> = SharedDeviceRegistry::new();
        let inits = AtomicUsize::new(0);
        let a = reg.acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst)))).expect("a");
        let b = reg.acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst)))).expect("b");
        assert!(Arc::ptr_eq(&a, &b), "multiple editor instances must share one device/queue");
        assert_eq!(a.0, 0);
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(reg.live_count(), 2);

        // Invalidation evicts the lost device for future editors without dropping while `b` still holds it.
        reg.invalidate(&a);
        assert_eq!(reg.live_count(), 0);
        let c = reg.acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst)))).expect("c");
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.0, 1);
        assert_eq!(DROPS.load(Ordering::SeqCst), 0);

        drop(a);
        assert_eq!(DROPS.load(Ordering::SeqCst), 0, "old device must stay alive while second editor holds it");
        drop(b);
        assert_eq!(DROPS.load(Ordering::SeqCst), 1, "old device must drop once its last holder closes");
        drop(c);
        assert_eq!(DROPS.load(Ordering::SeqCst), 2, "replacement device must drop once its last holder closes");
        assert_eq!(reg.live_count(), 0);
    }
}
