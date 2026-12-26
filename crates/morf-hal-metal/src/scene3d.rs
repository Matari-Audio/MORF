//! Metal (`MTLRenderCommandEncoder`) zero-copy 3D-in-2D executor.
//!
//! Implements the GPU state and command encoding behind
//! [`morf_hal_core::scene3d::Scene3dExecutor`] on `MetalDevice`:
//! - Allocates 1× resolved color targets (`RGBA8Unorm` or `RGBA16Float`,
//!   `RenderTarget | ShaderRead`, `MTLStorageModePrivate`) registered directly in
//!   `MetalDevice`'s atlas table so the 2D pass composites them zero-copy with zero CPU readback.
//! - Uses `MTLStorageModeMemoryless` for 4× MSAA color and `Depth32Float` attachments on Apple
//!   Silicon TBDR (`hasUnifiedMemory` + Apple GPU family), falling back to `MTLStorageModePrivate`
//!   on non-TBDR / discrete GPUs.
//! - Follows the fixed cross-API 3D binding contract:
//!   - `buffer(0)`: frame uniform (`@group(0) @binding(0)`)
//!   - `buffer(1)`: material uniform (`@group(1) @binding(0)`)
//!   - `buffer(2)`: draw constants (`<= 128 B`, `@group(2) @binding(0)`)
//!   - `buffer(8..=9)`: read-only storage buffers (`@group(2) @binding(1..=2)`)
//!   - `buffer(20..=23)`: vertex stream slots `0..=3`
//!   - `buffer(30)`: runtime storage buffer sizes (`_mslBufferSizes`)
//!   - `texture(0..=2, 4..=7)`: sampled atlas textures
//!   - `sampler(0..=1)`: cached linear-wrap (`0`) and linear-clamp (`1`) samplers

#![cfg(all(target_os = "macos", feature = "metal-ffi", feature = "scene3d"))]

use core::ptr::NonNull;
use std::collections::BTreeMap;

use morf_hal_core::atlas::AtlasTextureDesc;
use morf_hal_core::ffi::FfiError;
use morf_hal_core::scene3d::{
    CompareOp, CullMode, FrontFace, IndexFormat, MAX_SCENE3D_DRAW_CONSTANTS,
    MAX_SCENE3D_TARGET_DIM, MeshBufferDesc, MeshBufferId, MeshBufferUsage, MsaaSamples,
    Scene3dBufferUpload, Scene3dCapability, Scene3dColorFormat, Scene3dPass, Scene3dPipelineDesc,
    Scene3dPipelineId, Scene3dReceipt, Scene3dTargetDesc, Scene3dTargetId, VertexFormat,
};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::sel;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBlitCommandEncoder, MTLBuffer,
    MTLClearColor as MetalClearColor, MTLColorWriteMask, MTLCommandBuffer, MTLCommandBufferStatus,
    MTLCommandQueue, MTLCompareFunction, MTLCullMode, MTLDepthStencilDescriptor,
    MTLDepthStencilState, MTLDevice, MTLFunction, MTLGPUFamily, MTLIndexType, MTLLibrary,
    MTLLoadAction, MTLOrigin as MetalOrigin, MTLPixelFormat, MTLPrimitiveType,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLResourceOptions, MTLSamplerAddressMode, MTLSamplerDescriptor,
    MTLSamplerMinMagFilter, MTLSamplerMipFilter, MTLSamplerState, MTLSize as MetalSize,
    MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureType,
    MTLTextureUsage, MTLVertexDescriptor, MTLVertexFormat, MTLVertexStepFunction,
    MTLViewport as MetalViewport, MTLWinding,
};

use crate::MetalCbErrorClass;
use crate::device::{
    ActiveBlitEnc, ActiveRenderEnc, compile_lib, handle_cb_error, log_ns_error, make_tex_with_usage,
};

type MtlTex = Retained<ProtocolObject<dyn MTLTexture>>;
type MtlBuf = Retained<ProtocolObject<dyn MTLBuffer>>;
type MtlFn = Retained<ProtocolObject<dyn MTLFunction>>;
type MtlPso = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
type MtlDepthStencil = Retained<ProtocolObject<dyn MTLDepthStencilState>>;
type MtlSampler = Retained<ProtocolObject<dyn MTLSamplerState>>;
type MtlCmdBuf = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

/// Metal buffer index for `@group(0) @binding(0)` frame uniforms.
const FRAME_UNIFORM_BUFFER_INDEX: usize = 0;
/// Metal buffer index for `@group(1) @binding(0)` material uniforms.
const MATERIAL_UNIFORM_BUFFER_INDEX: usize = 1;
/// Metal buffer index for `@group(2) @binding(0)` per-draw constants (`<= 128 B`).
const DRAW_CONSTANTS_BUFFER_INDEX: usize = 2;
/// Base Metal buffer index for `@group(2) @binding(1..=2)` storage buffers (`buffer(8..=9)`).
const STORAGE_BUFFER_BASE_INDEX: usize = 8;
/// Base Metal buffer index for vertex stream slots `0..=3` (`buffer(20..=23)`).
const VERTEX_BUFFER_BASE_INDEX: usize = 20;
/// Metal buffer index reserved for Naga's runtime-array `_mslBufferSizes` table.
const METAL_BUFFER_SIZES_INDEX: usize = 30;
/// Maximum vertex attribute index supported by Metal `MTLVertexAttributeDescriptorArray`.
const MAX_METAL_VERTEX_ATTRIBUTE_LOCATIONS: u32 = 31;
/// Size in bytes of the zero-initialized dummy `MTLBuffer` bound to omitted uniform/storage slots.
const DUMMY_BUFFER_BYTES: usize = 4096;
/// Valid sampled texture slots in the cross-API 3D contract (`0..=2` IBL/LUT, `4..=7` material).
const SCENE3D_TEXTURE_SLOTS: [usize; 7] = [0, 1, 2, 4, 5, 6, 7];
/// Maximum unawaited `scene3d` command buffers kept in flight before waiting on the oldest.
const MAX_INFLIGHT_COMMAND_BUFFERS: usize = 3;

/// Queries Metal `scene3d` capabilities for `device`.
pub(crate) fn query_scene3d_capability(
    device: &ProtocolObject<dyn MTLDevice>,
) -> Scene3dCapability {
    let max_msaa_samples = if device.supportsTextureSampleCount(4) {
        MsaaSamples::X4
    } else {
        MsaaSamples::X1
    };
    Scene3dCapability {
        supported: true,
        max_msaa_samples,
        supports_rgba16f_target: true,
        supports_d32f_depth: true,
        max_target_dim: MAX_SCENE3D_TARGET_DIM,
    }
}

fn supports_memoryless_tbdr(device: &ProtocolObject<dyn MTLDevice>) -> bool {
    let unified = device.respondsToSelector(sel!(hasUnifiedMemory)) && device.hasUnifiedMemory();
    if !unified {
        return false;
    }
    // `MTLStorageModeMemoryless` requires Apple TBDR GPUs (Apple Silicon), not Intel integrated GPUs.
    !device.respondsToSelector(sel!(supportsFamily:)) || device.supportsFamily(MTLGPUFamily::Apple5)
}

const fn map_color_format(fmt: Scene3dColorFormat) -> MTLPixelFormat {
    match fmt {
        Scene3dColorFormat::Rgba8Unorm => MTLPixelFormat::RGBA8Unorm,
        Scene3dColorFormat::Rgba16Float => MTLPixelFormat::RGBA16Float,
    }
}

const fn map_vertex_format(fmt: VertexFormat) -> MTLVertexFormat {
    match fmt {
        VertexFormat::Float32x2 => MTLVertexFormat::Float2,
        VertexFormat::Float32x3 => MTLVertexFormat::Float3,
        VertexFormat::Float32x4 => MTLVertexFormat::Float4,
        VertexFormat::Float16x4 => MTLVertexFormat::Half4,
        VertexFormat::Unorm8x4 => MTLVertexFormat::UChar4Normalized,
    }
}

const fn map_compare_op(op: CompareOp) -> MTLCompareFunction {
    match op {
        CompareOp::Always => MTLCompareFunction::Always,
        CompareOp::Less => MTLCompareFunction::Less,
        CompareOp::LessEqual => MTLCompareFunction::LessEqual,
        CompareOp::Greater => MTLCompareFunction::Greater,
        CompareOp::GreaterEqual => MTLCompareFunction::GreaterEqual,
    }
}

const fn map_cull_mode(mode: CullMode) -> MTLCullMode {
    match mode {
        CullMode::None => MTLCullMode::None,
        CullMode::Front => MTLCullMode::Front,
        CullMode::Back => MTLCullMode::Back,
    }
}

const fn map_front_face(face: FrontFace) -> MTLWinding {
    match face {
        FrontFace::Ccw => MTLWinding::CounterClockwise,
        FrontFace::Cw => MTLWinding::Clockwise,
    }
}

fn resolve_msl_function(
    lib: &ProtocolObject<dyn MTLLibrary>,
    entry: &str,
    missing_err: &'static str,
) -> Result<MtlFn, FfiError> {
    let ns = NSString::from_str(entry);
    if let Some(func) = lib.newFunctionWithName(&ns) {
        return Ok(func);
    }
    if entry == "main" {
        let fallback = NSString::from_str("main0");
        if let Some(func) = lib.newFunctionWithName(&fallback) {
            return Ok(func);
        }
    }
    Err(FfiError::Backend(missing_err))
}

fn make_sampler(
    device: &ProtocolObject<dyn MTLDevice>,
    address: MTLSamplerAddressMode,
) -> Result<MtlSampler, FfiError> {
    let sd = MTLSamplerDescriptor::new();
    sd.setMinFilter(MTLSamplerMinMagFilter::Linear);
    sd.setMagFilter(MTLSamplerMinMagFilter::Linear);
    sd.setMipFilter(MTLSamplerMipFilter::Linear);
    sd.setSAddressMode(address);
    sd.setTAddressMode(address);
    sd.setRAddressMode(address);
    device
        .newSamplerStateWithDescriptor(&sd)
        .ok_or(FfiError::Backend("Metal scene3d sampler creation failed"))
}

fn make_depth_stencil_state(
    device: &ProtocolObject<dyn MTLDevice>,
    compare: CompareOp,
    depth_write: bool,
) -> Result<MtlDepthStencil, FfiError> {
    let dsd = MTLDepthStencilDescriptor::new();
    dsd.setDepthCompareFunction(map_compare_op(compare));
    dsd.setDepthWriteEnabled(depth_write);
    device
        .newDepthStencilStateWithDescriptor(&dsd)
        .ok_or(FfiError::Backend(
            "Metal scene3d depth-stencil state creation failed",
        ))
}

fn make_transient_attachment(
    device: &ProtocolObject<dyn MTLDevice>,
    w: u32,
    h: u32,
    fmt: MTLPixelFormat,
    samples: MsaaSamples,
    prefer_memoryless: bool,
    err_msg: &'static str,
) -> Result<MtlTex, FfiError> {
    // SAFETY: `w` and `h` were validated within `1..=MAX_SCENE3D_TARGET_DIM`.
    let td = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            fmt, w as usize, h as usize, false,
        )
    };
    if samples == MsaaSamples::X4 {
        td.setTextureType(MTLTextureType::Type2DMultisample);
        // SAFETY: `samples.count()` (`4`) was validated against `supportsTextureSampleCount(4)`.
        unsafe {
            td.setSampleCount(samples.count() as usize);
        }
    }
    td.setUsage(MTLTextureUsage::RenderTarget);
    if prefer_memoryless {
        td.setStorageMode(MTLStorageMode::Memoryless);
        if let Some(tex) = device.newTextureWithDescriptor(&td) {
            return Ok(tex);
        }
    }
    td.setStorageMode(MTLStorageMode::Private);
    device
        .newTextureWithDescriptor(&td)
        .ok_or(FfiError::Backend(err_msg))
}

#[allow(clippy::too_many_arguments)]
fn build_render_pso(
    device: &ProtocolObject<dyn MTLDevice>,
    vs_fn: &ProtocolObject<dyn MTLFunction>,
    fs_fn: &ProtocolObject<dyn MTLFunction>,
    vertex_desc: Option<&MTLVertexDescriptor>,
    color_format: Scene3dColorFormat,
    samples: MsaaSamples,
    with_depth: bool,
    blend_alpha: bool,
) -> Result<MtlPso, FfiError> {
    let rpd = MTLRenderPipelineDescriptor::new();
    rpd.setVertexFunction(Some(vs_fn));
    rpd.setFragmentFunction(Some(fs_fn));
    if let Some(vd) = vertex_desc {
        rpd.setVertexDescriptor(Some(vd));
    }
    rpd.setRasterSampleCount(samples.count() as usize);
    if with_depth {
        rpd.setDepthAttachmentPixelFormat(MTLPixelFormat::Depth32Float);
    }
    // SAFETY: color attachment index 0 is always valid on `MTLRenderPipelineDescriptor`.
    let att0 = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
    att0.setPixelFormat(map_color_format(color_format));
    att0.setWriteMask(MTLColorWriteMask::All);
    if blend_alpha {
        att0.setBlendingEnabled(true);
        att0.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
        att0.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        att0.setRgbBlendOperation(MTLBlendOperation::Add);
        att0.setSourceAlphaBlendFactor(MTLBlendFactor::One);
        att0.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        att0.setAlphaBlendOperation(MTLBlendOperation::Add);
    }
    device
        .newRenderPipelineStateWithDescriptor_error(&rpd)
        .map_err(|err| {
            log_ns_error(
                "scene3d newRenderPipelineStateWithDescriptor:error: failed",
                &err,
            );
            FfiError::Backend("Metal scene3d pipeline creation failed")
        })
}

/// Owned Metal attachments for a registered offscreen 3D render target.
#[derive(Debug)]
pub(crate) struct MetalScene3dTarget {
    pub(crate) desc: Scene3dTargetDesc,
    pub(crate) resolved_color: MtlTex,
    pub(crate) msaa_color: Option<MtlTex>,
    pub(crate) depth: Option<MtlTex>,
}

#[derive(Debug)]
struct MetalMeshBuffer {
    buf: MtlBuf,
    byte_len: u64,
    capacity: usize,
    usage: MeshBufferUsage,
}

#[derive(Debug)]
struct MetalScene3dPipeline {
    vs_fn: MtlFn,
    fs_fn: MtlFn,
    vertex_desc: Option<Retained<MTLVertexDescriptor>>,
    pso: MtlPso,
    pso_with_depth: Option<MtlPso>,
    depth_stencil: Option<MtlDepthStencil>,
    color_format: Scene3dColorFormat,
    samples: MsaaSamples,
    has_depth: bool,
    cull_mode: MTLCullMode,
    front_face: MTLWinding,
    blend_alpha: bool,
}

/// Owned Metal `scene3d` resource registry and command-buffer tracker.
#[derive(Debug)]
pub(crate) struct MetalScene3dState {
    cap: Scene3dCapability,
    prefer_memoryless: bool,
    sampler_linear_wrap: MtlSampler,
    sampler_linear_clamp: MtlSampler,
    depth_disabled: MtlDepthStencil,
    dummy_buf: Option<MtlBuf>,
    dummy_tex: Option<MtlTex>,
    targets: BTreeMap<Scene3dTargetId, MetalScene3dTarget>,
    buffers: BTreeMap<MeshBufferId, MetalMeshBuffer>,
    pipelines: BTreeMap<Scene3dPipelineId, MetalScene3dPipeline>,
    pending_cbs: Vec<MtlCmdBuf>,
}

impl MetalScene3dState {
    pub(crate) fn new(device: &ProtocolObject<dyn MTLDevice>) -> Result<Self, FfiError> {
        let cap = query_scene3d_capability(device);
        let prefer_memoryless = supports_memoryless_tbdr(device);
        let sampler_linear_wrap = make_sampler(device, MTLSamplerAddressMode::Repeat)?;
        let sampler_linear_clamp = make_sampler(device, MTLSamplerAddressMode::ClampToEdge)?;
        let depth_disabled = make_depth_stencil_state(device, CompareOp::Always, false)?;
        Ok(Self {
            cap,
            prefer_memoryless,
            sampler_linear_wrap,
            sampler_linear_clamp,
            depth_disabled,
            dummy_buf: None,
            dummy_tex: None,
            targets: BTreeMap::new(),
            buffers: BTreeMap::new(),
            pipelines: BTreeMap::new(),
            pending_cbs: Vec::new(),
        })
    }

    #[must_use]
    pub(crate) const fn capability(&self) -> Scene3dCapability {
        self.cap
    }

    /// Lazily allocates a 4 KiB zero-initialized dummy `MTLBuffer` and a 1×1 `RGBA8Unorm`
    /// (`ShaderRead`) zero-initialized dummy `MTLTexture` used to reset omitted draw slots.
    fn ensure_dummy_resources(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        queue: &ProtocolObject<dyn MTLCommandQueue>,
        device_lost: &mut bool,
    ) -> Result<(), FfiError> {
        if self.dummy_buf.is_none() {
            let buf = device
                .newBufferWithLength_options(
                    DUMMY_BUFFER_BYTES,
                    MTLResourceOptions::StorageModeShared,
                )
                .ok_or(FfiError::Backend(
                    "Metal scene3d dummy buffer allocation failed (out of memory)",
                ))?;
            let dst = buf.contents().as_ptr().cast::<u8>();
            // SAFETY: `buf` is a freshly allocated `StorageModeShared` buffer of `DUMMY_BUFFER_BYTES` writable bytes.
            unsafe {
                core::ptr::write_bytes(dst, 0, DUMMY_BUFFER_BYTES);
            }
            self.dummy_buf = Some(buf);
        }
        if self.dummy_tex.is_none() {
            let tex = make_tex_with_usage(
                device,
                1,
                1,
                MTLPixelFormat::RGBA8Unorm,
                MTLTextureUsage::ShaderRead,
            )?;
            let src = self
                .dummy_buf
                .as_deref()
                .ok_or(FfiError::Backend("Metal scene3d dummy buffer missing"))?;
            let Some(cb) = queue.commandBuffer() else {
                *device_lost = true;
                return Err(FfiError::Backend("Metal commandBuffer failed"));
            };
            let blit = ActiveBlitEnc::new(
                cb.blitCommandEncoder()
                    .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))?,
            );
            let sz = MetalSize {
                width: 1,
                height: 1,
                depth: 1,
            };
            let orig = MetalOrigin { x: 0, y: 0, z: 0 };
            // SAFETY: `src` contains 4096 zeroed bytes (>= 4 bytes for 1×1 RGBA8Unorm) and `tex` is 1×1 RGBA8Unorm.
            unsafe {
                blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    src, 0, 4, 4, sz, &tex, 0, 0, orig,
                );
            }
            blit.end();
            cb.commit();
            cb.waitUntilCompleted();
            if cb.status() == MTLCommandBufferStatus::Error {
                let (class, err) =
                    handle_cb_error("scene3d dummy texture initialization failed", &cb);
                if class == MetalCbErrorClass::DeviceLost {
                    *device_lost = true;
                }
                return Err(err);
            }
            self.dummy_tex = Some(tex);
        }
        Ok(())
    }

    /// Reaps finished command buffers without blocking, surfacing any prior GPU error immediately.
    /// Waits on the oldest in-flight command buffer when `pending_cbs` exceeds `max_inflight`.
    fn reap_pending(
        &mut self,
        max_inflight: usize,
        device_lost: &mut bool,
    ) -> Result<(), FfiError> {
        let mut i = 0;
        let mut first_err: Option<FfiError> = None;
        while i < self.pending_cbs.len() {
            match self.pending_cbs[i].status() {
                MTLCommandBufferStatus::Completed => {
                    self.pending_cbs.remove(i);
                }
                MTLCommandBufferStatus::Error => {
                    let cb = self.pending_cbs.remove(i);
                    let (class, err) = handle_cb_error("scene3d command buffer failed", &cb);
                    if class == MetalCbErrorClass::DeviceLost {
                        *device_lost = true;
                    }
                    if first_err.is_none() || class == MetalCbErrorClass::DeviceLost {
                        first_err = Some(err);
                    }
                }
                _ => {
                    i += 1;
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        while self.pending_cbs.len() > max_inflight {
            let oldest = self.pending_cbs.remove(0);
            if oldest.status() != MTLCommandBufferStatus::Completed
                && oldest.status() != MTLCommandBufferStatus::Error
            {
                oldest.waitUntilCompleted();
            }
            if oldest.status() == MTLCommandBufferStatus::Error {
                let (class, err) = handle_cb_error("scene3d command buffer failed", &oldest);
                if class == MetalCbErrorClass::DeviceLost {
                    *device_lost = true;
                }
                return Err(err);
            }
        }
        Ok(())
    }

    /// Waits for all committed `scene3d` command buffers (if still in flight) and checks error status.
    pub(crate) fn wait_pending(&mut self, device_lost: &mut bool) -> Result<(), FfiError> {
        let mut first_err: Option<FfiError> = None;
        for cb in self.pending_cbs.drain(..) {
            if cb.status() != MTLCommandBufferStatus::Completed
                && cb.status() != MTLCommandBufferStatus::Error
            {
                cb.waitUntilCompleted();
            }
            if cb.status() == MTLCommandBufferStatus::Error {
                let (class, err) = handle_cb_error("scene3d command buffer failed", &cb);
                if class == MetalCbErrorClass::DeviceLost {
                    *device_lost = true;
                }
                if first_err.is_none() || class == MetalCbErrorClass::DeviceLost {
                    first_err = Some(err);
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    /// Validates `desc` and allocates all textures for a new offscreen 3D render target without mutating state.
    pub(crate) fn allocate_target(
        &self,
        device: &ProtocolObject<dyn MTLDevice>,
        desc: Scene3dTargetDesc,
    ) -> Result<MetalScene3dTarget, FfiError> {
        desc.validate_against(&self.cap)?;
        let color_fmt = map_color_format(desc.color_format);
        let resolved_color = make_tex_with_usage(
            device,
            desc.width,
            desc.height,
            color_fmt,
            MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead,
        )?;
        let msaa_color = if desc.samples == MsaaSamples::X4 {
            Some(make_transient_attachment(
                device,
                desc.width,
                desc.height,
                color_fmt,
                MsaaSamples::X4,
                self.prefer_memoryless,
                "Metal scene3d MSAA texture allocation failed (out of memory)",
            )?)
        } else {
            None
        };
        let depth = if desc.depth {
            Some(make_transient_attachment(
                device,
                desc.width,
                desc.height,
                MTLPixelFormat::Depth32Float,
                desc.samples,
                self.prefer_memoryless,
                "Metal scene3d depth texture allocation failed (out of memory)",
            )?)
        } else {
            None
        };
        Ok(MetalScene3dTarget {
            desc,
            resolved_color,
            msaa_color,
            depth,
        })
    }

    /// Inserts a newly allocated target, returning any replaced target for deferred retirement.
    pub(crate) fn insert_target(
        &mut self,
        target: MetalScene3dTarget,
    ) -> Option<MetalScene3dTarget> {
        self.targets.insert(target.desc.id, target)
    }

    /// Removes and returns a registered target if present.
    pub(crate) fn remove_target(&mut self, id: Scene3dTargetId) -> Option<MetalScene3dTarget> {
        self.targets.remove(&id)
    }

    #[must_use]
    pub(crate) fn target_color_atlas_id(
        &self,
        id: Scene3dTargetId,
    ) -> Option<morf_hal_core::atlas::AtlasTextureId> {
        self.targets.get(&id).map(|t| t.desc.color_atlas_id)
    }

    pub(crate) fn create_mesh_buffer(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        desc: MeshBufferDesc,
    ) -> Result<(), FfiError> {
        autoreleasepool(|_| {
            desc.validate()?;
            let capacity = usize::try_from(desc.byte_len)
                .map_err(|_| FfiError::Backend("scene3d mesh buffer size overflow"))?;
            let buf = device
                .newBufferWithLength_options(capacity, MTLResourceOptions::StorageModeShared)
                .ok_or(FfiError::Backend(
                    "Metal scene3d mesh buffer allocation failed (out of memory)",
                ))?;
            self.buffers.insert(
                desc.id,
                MetalMeshBuffer {
                    buf,
                    byte_len: desc.byte_len,
                    capacity,
                    usage: desc.usage,
                },
            );
            Ok(())
        })
    }

    pub(crate) fn destroy_mesh_buffer(&mut self, id: MeshBufferId) {
        self.buffers.remove(&id);
    }

    pub(crate) fn upload_mesh_buffer(
        &mut self,
        upload: Scene3dBufferUpload<'_>,
    ) -> Result<(), FfiError> {
        // Ensure any in-flight 3D command buffer reading shared buffers finishes before CPU overwrite.
        let mut _lost = false;
        self.wait_pending(&mut _lost)?;
        let mb = self
            .buffers
            .get(&upload.buffer)
            .ok_or(FfiError::Backend("unknown scene3d mesh buffer"))?;
        upload.validate(mb.byte_len)?;
        if upload.bytes.is_empty() {
            return Ok(());
        }
        let offset = usize::try_from(upload.offset)
            .map_err(|_| FfiError::Backend("scene3d buffer upload offset overflow"))?;
        let end = offset
            .checked_add(upload.bytes.len())
            .ok_or(FfiError::Backend("scene3d buffer upload out of bounds"))?;
        if end > mb.capacity {
            return Err(FfiError::Backend("scene3d buffer upload out of bounds"));
        }
        let dst = mb.buf.contents().as_ptr().cast::<u8>();
        // SAFETY: `mb.buf` is `StorageModeShared` with `mb.capacity` writable bytes, `offset + bytes.len() <= mb.capacity`,
        // and `self.wait_pending()` above guaranteed no in-flight scene3d GPU command reads `mb.buf`.
        unsafe {
            core::ptr::copy_nonoverlapping(
                upload.bytes.as_ptr(),
                dst.add(offset),
                upload.bytes.len(),
            );
        }
        Ok(())
    }

    pub(crate) fn register_pipeline(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        desc: &Scene3dPipelineDesc,
    ) -> Result<(), FfiError> {
        autoreleasepool(|_| {
            desc.validate()?;
            if desc.samples.count() > self.cap.max_msaa_samples.count() {
                return Err(FfiError::Backend(
                    "scene3d pipeline MSAA sample count exceeds backend capability",
                ));
            }
            let msl = desc.msl.as_deref().ok_or(FfiError::Backend(
                "scene3d pipeline missing Metal MSL source",
            ))?;
            let lib = compile_lib(device, msl)?;
            let vs_fn = resolve_msl_function(
                &lib,
                &desc.vs_entry,
                "Metal scene3d vertex entry point missing in MSL library",
            )?;
            let fs_fn = resolve_msl_function(
                &lib,
                &desc.fs_entry,
                "Metal scene3d fragment entry point missing in MSL library",
            )?;

            let vertex_desc = if desc.vertex_layouts.is_empty() {
                None
            } else {
                let vd = MTLVertexDescriptor::vertexDescriptor();
                let layouts = vd.layouts();
                let attrs = vd.attributes();
                for layout in &desc.vertex_layouts {
                    let buf_idx = VERTEX_BUFFER_BASE_INDEX + layout.slot as usize;
                    // SAFETY: `desc.validate()` verified `layout.slot < MAX_SCENE3D_VERTEX_SLOTS` (4),
                    // so `buf_idx` is in `20..24`, within Metal's 31 buffer layout slots.
                    let ld = unsafe { layouts.objectAtIndexedSubscript(buf_idx) };
                    // SAFETY: `desc.validate()` verified `layout.stride > 0`.
                    unsafe {
                        ld.setStride(layout.stride as usize);
                    }
                    ld.setStepFunction(if layout.step_instance {
                        MTLVertexStepFunction::PerInstance
                    } else {
                        MTLVertexStepFunction::PerVertex
                    });
                    // SAFETY: step rate `1` is always valid for `PerVertex` and `PerInstance`.
                    unsafe {
                        ld.setStepRate(1);
                    }
                    for attr in &layout.attributes {
                        if attr.location >= MAX_METAL_VERTEX_ATTRIBUTE_LOCATIONS {
                            return Err(FfiError::Backend(
                                "scene3d vertex attribute location exceeds Metal limit",
                            ));
                        }
                        // SAFETY: `attr.location < 31` is within Metal's vertex attribute array.
                        let ad = unsafe { attrs.objectAtIndexedSubscript(attr.location as usize) };
                        ad.setFormat(map_vertex_format(attr.format));
                        // SAFETY: `attr.offset + format.byte_size() <= layout.stride` was validated above
                        // and `buf_idx` is in `20..24`.
                        unsafe {
                            ad.setOffset(attr.offset as usize);
                            ad.setBufferIndex(buf_idx);
                        }
                    }
                }
                Some(vd)
            };

            let has_depth = desc.depth_compare.is_some();
            let pso = build_render_pso(
                device,
                &vs_fn,
                &fs_fn,
                vertex_desc.as_deref(),
                desc.color_format,
                desc.samples,
                has_depth,
                desc.blend_alpha,
            )?;
            let depth_stencil = match desc.depth_compare {
                Some(compare) => Some(make_depth_stencil_state(device, compare, desc.depth_write)?),
                None => None,
            };

            self.pipelines.insert(
                desc.id,
                MetalScene3dPipeline {
                    vs_fn,
                    fs_fn,
                    vertex_desc,
                    pso,
                    pso_with_depth: None,
                    depth_stencil,
                    color_format: desc.color_format,
                    samples: desc.samples,
                    has_depth,
                    cull_mode: map_cull_mode(desc.cull_mode),
                    front_face: map_front_face(desc.front_face),
                    blend_alpha: desc.blend_alpha,
                },
            );
            Ok(())
        })
    }

    pub(crate) fn destroy_pipeline(&mut self, id: Scene3dPipelineId) {
        self.pipelines.remove(&id);
    }

    /// Executes an offscreen 3D render pass on `queue`, resolving MSAA directly into the target's
    /// registered atlas texture. Strict queue ordering guarantees the subsequent 2D pass on the
    /// same `MTLCommandQueue` reads the resolved atlas with zero CPU readback.
    pub(crate) fn execute_pass(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        queue: &ProtocolObject<dyn MTLCommandQueue>,
        atlases: &[(MtlTex, AtlasTextureDesc)],
        pass: &Scene3dPass<'_>,
        device_lost: &mut bool,
    ) -> Result<Scene3dReceipt, FfiError> {
        pass.validate()?;

        let target_desc = self
            .targets
            .get(&pass.target)
            .ok_or(FfiError::Backend("unknown scene3d render target"))?
            .desc;

        if target_desc.samples == MsaaSamples::X4 && pass.clear_color.is_none() {
            return Err(FfiError::Backend(
                "scene3d 4x MSAA target requires clear_color on every pass",
            ));
        }
        if target_desc.depth && pass.clear_depth.is_none() {
            return Err(FfiError::Backend(
                "scene3d depth target requires clear_depth on every pass",
            ));
        }

        // Pre-validate every draw call and prepare any depth-compatible pipeline variant before encoding.
        for draw in pass.draws {
            let pipe = self
                .pipelines
                .get_mut(&draw.pipeline)
                .ok_or(FfiError::Backend("unknown scene3d pipeline"))?;
            if pipe.color_format != target_desc.color_format {
                return Err(FfiError::Backend(
                    "scene3d pipeline color format does not match target",
                ));
            }
            if pipe.samples != target_desc.samples {
                return Err(FfiError::Backend(
                    "scene3d pipeline MSAA sample count does not match target",
                ));
            }
            if !target_desc.depth && pipe.has_depth {
                return Err(FfiError::Backend(
                    "scene3d pipeline requires depth attachment missing on target",
                ));
            }
            if target_desc.depth && !pipe.has_depth && pipe.pso_with_depth.is_none() {
                pipe.pso_with_depth = Some(build_render_pso(
                    device,
                    &pipe.vs_fn,
                    &pipe.fs_fn,
                    pipe.vertex_desc.as_deref(),
                    pipe.color_format,
                    pipe.samples,
                    true,
                    pipe.blend_alpha,
                )?);
            }

            for &(_, buf_id) in draw.vertex_buffers {
                let mb = self
                    .buffers
                    .get(&buf_id)
                    .ok_or(FfiError::Backend("unknown scene3d vertex buffer"))?;
                if mb.usage != MeshBufferUsage::Vertex {
                    return Err(FfiError::Backend(
                        "scene3d buffer bound to vertex slot was not created with Vertex usage",
                    ));
                }
            }
            if let Some((idx_id, idx_fmt)) = draw.index_buffer {
                let mb = self
                    .buffers
                    .get(&idx_id)
                    .ok_or(FfiError::Backend("unknown scene3d index buffer"))?;
                if mb.usage != MeshBufferUsage::Index {
                    return Err(FfiError::Backend(
                        "scene3d index buffer was not created with Index usage",
                    ));
                }
                let elem_bytes = u64::from(idx_fmt.byte_size());
                let byte_offset = u64::from(draw.first_vertex_or_index)
                    .checked_mul(elem_bytes)
                    .ok_or(FfiError::Backend("scene3d index buffer offset overflow"))?;
                let byte_size = u64::from(draw.vertex_or_index_count)
                    .checked_mul(elem_bytes)
                    .ok_or(FfiError::Backend("scene3d index buffer range overflow"))?;
                if byte_offset
                    .checked_add(byte_size)
                    .is_none_or(|end| end > mb.byte_len)
                {
                    return Err(FfiError::Backend(
                        "scene3d indexed draw range exceeds index buffer length",
                    ));
                }
            }
            if let Some(buf_id) = draw.frame_uniform {
                let mb = self
                    .buffers
                    .get(&buf_id)
                    .ok_or(FfiError::Backend("unknown scene3d frame uniform buffer"))?;
                if mb.usage != MeshBufferUsage::Uniform {
                    return Err(FfiError::Backend(
                        "scene3d frame uniform buffer was not created with Uniform usage",
                    ));
                }
            }
            if let Some(buf_id) = draw.material_uniform {
                let mb = self
                    .buffers
                    .get(&buf_id)
                    .ok_or(FfiError::Backend("unknown scene3d material uniform buffer"))?;
                if mb.usage != MeshBufferUsage::Uniform {
                    return Err(FfiError::Backend(
                        "scene3d material uniform buffer was not created with Uniform usage",
                    ));
                }
            }
            for &(_, buf_id) in draw.storage_buffers {
                let mb = self
                    .buffers
                    .get(&buf_id)
                    .ok_or(FfiError::Backend("unknown scene3d storage buffer"))?;
                if mb.usage != MeshBufferUsage::StorageRead {
                    return Err(FfiError::Backend(
                        "scene3d storage buffer was not created with StorageRead usage",
                    ));
                }
            }
            for &(_, atlas_id) in draw.textures {
                if atlas_id == target_desc.color_atlas_id {
                    return Err(FfiError::Backend(
                        "scene3d draw cannot sample active render target color atlas",
                    ));
                }
                if !atlases.iter().any(|(_, d)| d.id == atlas_id) {
                    return Err(FfiError::UnknownAtlas(atlas_id));
                }
            }
        }

        autoreleasepool(|_| {
            self.reap_pending(MAX_INFLIGHT_COMMAND_BUFFERS, device_lost)?;
            self.ensure_dummy_resources(device, queue, device_lost)?;

            let target = self
                .targets
                .get(&pass.target)
                .ok_or(FfiError::Backend("unknown scene3d render target"))?;
            let dummy_buf = self
                .dummy_buf
                .as_deref()
                .ok_or(FfiError::Backend("Metal scene3d dummy buffer missing"))?;
            let dummy_tex = self
                .dummy_tex
                .as_deref()
                .ok_or(FfiError::Backend("Metal scene3d dummy texture missing"))?;

            let Some(cb) = queue.commandBuffer() else {
                *device_lost = true;
                return Err(FfiError::Backend("Metal commandBuffer failed"));
            };

            let rpd = MTLRenderPassDescriptor::renderPassDescriptor();
            // SAFETY: color attachment index 0 is always valid on `MTLRenderPassDescriptor`.
            let att0 = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
            if target.desc.samples == MsaaSamples::X4 {
                let msaa_tex = target.msaa_color.as_deref().ok_or(FfiError::Backend(
                    "Metal scene3d MSAA target missing multisample texture",
                ))?;
                let c = pass.clear_color.ok_or(FfiError::Backend(
                    "scene3d 4x MSAA target requires clear_color on every pass",
                ))?;
                att0.setTexture(Some(msaa_tex));
                att0.setResolveTexture(Some(&target.resolved_color));
                att0.setStoreAction(MTLStoreAction::MultisampleResolve);
                att0.setLoadAction(MTLLoadAction::Clear);
                att0.setClearColor(MetalClearColor {
                    red: f64::from(c[0]),
                    green: f64::from(c[1]),
                    blue: f64::from(c[2]),
                    alpha: f64::from(c[3]),
                });
            } else {
                att0.setTexture(Some(&target.resolved_color));
                att0.setStoreAction(MTLStoreAction::Store);
                if let Some(c) = pass.clear_color {
                    att0.setLoadAction(MTLLoadAction::Clear);
                    att0.setClearColor(MetalClearColor {
                        red: f64::from(c[0]),
                        green: f64::from(c[1]),
                        blue: f64::from(c[2]),
                        alpha: f64::from(c[3]),
                    });
                } else {
                    att0.setLoadAction(MTLLoadAction::Load);
                }
            }

            if let Some(depth_tex) = target.depth.as_deref() {
                let d = pass.clear_depth.ok_or(FfiError::Backend(
                    "scene3d depth target requires clear_depth on every pass",
                ))?;
                let depth_att = rpd.depthAttachment();
                depth_att.setTexture(Some(depth_tex));
                depth_att.setStoreAction(MTLStoreAction::DontCare);
                depth_att.setLoadAction(MTLLoadAction::Clear);
                depth_att.setClearDepth(f64::from(d));
            }

            let enc = ActiveRenderEnc::new(cb.renderCommandEncoderWithDescriptor(&rpd).ok_or(
                FfiError::Backend("Metal scene3d renderCommandEncoderWithDescriptor failed"),
            )?);

            let [vx, vy, vw, vh] = pass.viewport.unwrap_or([
                0.0,
                0.0,
                target.desc.width as f32,
                target.desc.height as f32,
            ]);
            enc.setViewport(MetalViewport {
                originX: f64::from(vx),
                originY: f64::from(vy),
                width: f64::from(vw),
                height: f64::from(vh),
                znear: 0.0,
                zfar: 1.0,
            });

            // Bind cached linear-wrap (`sampler(0)`) and linear-clamp (`sampler(1)`) samplers once for the pass.
            // SAFETY: `sampler_linear_wrap` and `sampler_linear_clamp` outlive `cb` and indices `0..=1` are valid.
            unsafe {
                enc.setFragmentSamplerState_atIndex(Some(&self.sampler_linear_wrap), 0);
                enc.setFragmentSamplerState_atIndex(Some(&self.sampler_linear_clamp), 1);
                enc.setVertexSamplerState_atIndex(Some(&self.sampler_linear_wrap), 0);
                enc.setVertexSamplerState_atIndex(Some(&self.sampler_linear_clamp), 1);
            }

            let mut triangles_submitted = 0u64;
            for draw in pass.draws {
                let pipe = &self.pipelines[&draw.pipeline];
                let pso = if target.desc.depth && !pipe.has_depth {
                    pipe.pso_with_depth.as_deref().unwrap_or(&pipe.pso)
                } else {
                    &pipe.pso
                };
                enc.setRenderPipelineState(pso);
                enc.setCullMode(pipe.cull_mode);
                enc.setFrontFacingWinding(pipe.front_face);
                if target.desc.depth {
                    let dss = pipe
                        .depth_stencil
                        .as_deref()
                        .unwrap_or(&self.depth_disabled);
                    enc.setDepthStencilState(Some(dss));
                }

                for &(slot, buf_id) in draw.vertex_buffers {
                    let buf = &self.buffers[&buf_id].buf;
                    // SAFETY: `slot < 4`, so `20 + slot` is in `20..24`; `buf` outlives `cb`.
                    unsafe {
                        enc.setVertexBuffer_offset_atIndex(
                            Some(buf),
                            0,
                            VERTEX_BUFFER_BASE_INDEX + slot as usize,
                        );
                    }
                }

                // Always bind `buffer(0)` (frame uniform) and `buffer(1)` (material uniform) on VS + FS,
                // resetting omitted slots to `dummy_buf` so stale bindings never leak between draws.
                let frame_buf = draw
                    .frame_uniform
                    .map_or(dummy_buf, |id| &*self.buffers[&id].buf);
                let material_buf = draw
                    .material_uniform
                    .map_or(dummy_buf, |id| &*self.buffers[&id].buf);
                // SAFETY: `frame_buf` and `material_buf` outlive `cb` and indices `0..=1` are valid.
                unsafe {
                    enc.setVertexBuffer_offset_atIndex(
                        Some(frame_buf),
                        0,
                        FRAME_UNIFORM_BUFFER_INDEX,
                    );
                    enc.setFragmentBuffer_offset_atIndex(
                        Some(frame_buf),
                        0,
                        FRAME_UNIFORM_BUFFER_INDEX,
                    );
                    enc.setVertexBuffer_offset_atIndex(
                        Some(material_buf),
                        0,
                        MATERIAL_UNIFORM_BUFFER_INDEX,
                    );
                    enc.setFragmentBuffer_offset_atIndex(
                        Some(material_buf),
                        0,
                        MATERIAL_UNIFORM_BUFFER_INDEX,
                    );
                }

                // Always bind zero-padded 128-byte draw constants to `buffer(2)` on VS + FS.
                let mut draw_constants = [0u8; MAX_SCENE3D_DRAW_CONSTANTS];
                draw_constants[..draw.draw_constants.len()].copy_from_slice(draw.draw_constants);
                // SAFETY: `draw_constants` is a 128-byte stack array copied immediately by Metal.
                unsafe {
                    enc.setVertexBytes_length_atIndex(
                        NonNull::from(&draw_constants).cast(),
                        draw_constants.len(),
                        DRAW_CONSTANTS_BUFFER_INDEX,
                    );
                    enc.setFragmentBytes_length_atIndex(
                        NonNull::from(&draw_constants).cast(),
                        draw_constants.len(),
                        DRAW_CONSTANTS_BUFFER_INDEX,
                    );
                }

                // Always bind `buffer(8..=9)` (storage slots 0..=1 or `dummy_buf`) and `buffer(30)` (`_mslBufferSizes`).
                let mut storage_bufs = [dummy_buf; 2];
                let mut buffer_sizes = [0u32; 2];
                for &(slot, buf_id) in draw.storage_buffers {
                    let mb = &self.buffers[&buf_id];
                    let s = slot as usize;
                    storage_bufs[s] = &*mb.buf;
                    buffer_sizes[s] = mb.byte_len as u32;
                }
                for (slot, &buf) in storage_bufs.iter().enumerate() {
                    let idx = STORAGE_BUFFER_BASE_INDEX + slot;
                    // SAFETY: `slot` is `0` or `1`, so `idx` is `8` or `9`; `buf` outlives `cb`.
                    unsafe {
                        enc.setVertexBuffer_offset_atIndex(Some(buf), 0, idx);
                        enc.setFragmentBuffer_offset_atIndex(Some(buf), 0, idx);
                    }
                }
                // SAFETY: `buffer_sizes` is an 8-byte `[u32; 2]` copied immediately to `buffer(30)`
                // for Naga-emitted `_mslBufferSizes` runtime-array bounds checks.
                unsafe {
                    enc.setVertexBytes_length_atIndex(
                        NonNull::from(&buffer_sizes).cast(),
                        core::mem::size_of_val(&buffer_sizes),
                        METAL_BUFFER_SIZES_INDEX,
                    );
                    enc.setFragmentBytes_length_atIndex(
                        NonNull::from(&buffer_sizes).cast(),
                        core::mem::size_of_val(&buffer_sizes),
                        METAL_BUFFER_SIZES_INDEX,
                    );
                }

                // Always bind `texture(0..=2)` and `texture(4..=7)` on VS + FS, resetting omitted slots to `dummy_tex`.
                let mut bound_textures = [dummy_tex; 8];
                for &(slot, atlas_id) in draw.textures {
                    let Some((tex, _)) = atlases.iter().find(|(_, d)| d.id == atlas_id) else {
                        return Err(FfiError::UnknownAtlas(atlas_id));
                    };
                    bound_textures[slot as usize] = &**tex;
                }
                for slot in SCENE3D_TEXTURE_SLOTS {
                    let tex = bound_textures[slot];
                    // SAFETY: `slot` is in `0..=2` or `4..=7` and `tex` outlives `cb`.
                    unsafe {
                        enc.setFragmentTexture_atIndex(Some(tex), slot);
                        enc.setVertexTexture_atIndex(Some(tex), slot);
                    }
                }

                if let Some((idx_id, idx_fmt)) = draw.index_buffer {
                    let idx_buf = &self.buffers[&idx_id].buf;
                    let mtl_idx_type = match idx_fmt {
                        IndexFormat::Uint16 => MTLIndexType::UInt16,
                        IndexFormat::Uint32 => MTLIndexType::UInt32,
                    };
                    let byte_offset =
                        (draw.first_vertex_or_index as usize) * (idx_fmt.byte_size() as usize);
                    // SAFETY: index buffer range and non-zero counts were validated above and `idx_buf` outlives `cb`.
                    unsafe {
                        enc.drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount_baseVertex_baseInstance(
                            MTLPrimitiveType::Triangle,
                            draw.vertex_or_index_count as usize,
                            mtl_idx_type,
                            idx_buf,
                            byte_offset,
                            draw.instance_count as usize,
                            draw.vertex_offset as isize,
                            0,
                        );
                    }
                } else {
                    // SAFETY: non-zero vertex and instance counts were validated by `pass.validate()`.
                    unsafe {
                        enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                            MTLPrimitiveType::Triangle,
                            draw.first_vertex_or_index as usize,
                            draw.vertex_or_index_count as usize,
                            draw.instance_count as usize,
                            0,
                        );
                    }
                }

                triangles_submitted = triangles_submitted.saturating_add(draw.triangle_count());
            }

            enc.end();
            cb.commit();
            self.pending_cbs.push(cb);

            Ok(Scene3dReceipt {
                draw_calls: u32::try_from(pass.draws.len()).unwrap_or(u32::MAX),
                triangles_submitted,
                resolved_atlas_id: target_desc.color_atlas_id,
            })
        })
    }

    pub(crate) fn destroy(&mut self) {
        let mut _lost = false;
        let _ = self.wait_pending(&mut _lost);
        self.targets.clear();
        self.buffers.clear();
        self.pipelines.clear();
        self.dummy_buf = None;
        self.dummy_tex = None;
    }
}
