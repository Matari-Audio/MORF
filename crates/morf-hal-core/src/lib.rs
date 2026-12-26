//! Shared zero-dependency HAL types, command streams, atlas/effect descriptors, and FFI contracts
//! shared by `morf-hal-native` (Vulkan), `morf-hal-metal` (Metal), and `morf-hal-d3d11` (Direct3D 11).

#![cfg_attr(not(feature = "ffi-staging"), forbid(unsafe_code))]
#![warn(clippy::undocumented_unsafe_blocks)]

pub mod arena;
pub mod atlas;
pub mod cache;
pub mod compute;
pub mod device;
pub mod effects;
pub mod ffi;
pub mod resilience;
#[cfg(feature = "scene3d")]
pub mod scene3d;
pub mod shared;

pub use arena::{RecordArena, RecordUpload};
pub use atlas::{
    AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, AtlasUploadRect, f32_to_f16,
    glyph_curve_uploads, pending_glyph_curve_uploads, pending_ramp_atlas_uploads,
    ramp_atlas_uploads,
};
pub use cache::{
    CacheSaveTracker, FNV1A_64_OFFSET_BASIS, commit_cache_file_if_changed, fnv1a_mix, fnv1a_mix_lf,
    unique_cache_tmp_path, write_cache_atomic_if_changed,
};
pub use compute::{
    ComputeAccess, ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc,
    ComputeBufferId, ComputeBufferUpload, ComputeCapability, ComputeDispatch, ComputeOp,
    ComputePipelineDesc, ComputePipelineId, ComputeReceipt, MAX_COMPUTE_BINDINGS,
    MAX_COMPUTE_PUSH_BYTES,
};
pub use device::{FrameExecDesc, GpuDevice, atlas_uploads_bytes};
pub use effects::{GpuBackdrop, GpuEffectOp, GpuFrameEffects, GpuLayer, intersect_parent_area};
pub use ffi::{
    CommandStream as FfiCommandStream, DispatchStats, DrawCall, FfiCommandExecutor, FfiError,
    FfiExecutor, GpuCommand as FfiGpuCommand, GpuFrame, GpuLimits, GpuShader, GpuSubmitError,
    LayerOrigin, MAX_AGE_RECTS, NativeSurface, PassPx, PipelineId, PresentAges, PresentConfig,
    PresentDamage, PresentOutcome, RenderPassDesc, RootPx, ScissorRect, StrokeStreamSummary,
    SurfaceId, ValidatedStrokeWindow, dispatch_stream, grow_stroke_scratch_extent,
    scan_stroke_requirements, stroke_window_for_rect, validate_stroke_window,
    validate_texture_extent_2d,
};
pub use morf_core::FrameDamage;
pub use morf_gpu::{
    BlendMode, ColorRampAtlas, ColorStop, GpuClip, GpuPrimitive, GpuStyle, PrimitiveKind,
};
#[cfg(feature = "scene3d")]
pub use scene3d::{
    CompareOp, CullMode, FrontFace, IndexFormat, MAX_SCENE3D_DRAW_CONSTANTS,
    MAX_SCENE3D_TARGET_DIM, MAX_SCENE3D_VERTEX_ATTRIBUTES, MAX_SCENE3D_VERTEX_SLOTS,
    MeshBufferDesc, MeshBufferId, MeshBufferUsage, MsaaSamples, Scene3dBufferUpload,
    Scene3dCapability, Scene3dColorFormat, Scene3dDraw, Scene3dExecutor, Scene3dPass,
    Scene3dPipelineDesc, Scene3dPipelineId, Scene3dReceipt, Scene3dTargetDesc, Scene3dTargetId,
    VertexAttribute, VertexBufferLayout, VertexFormat,
};
pub use shared::{SharedDeviceRegistry, SharedGpuPool};

use core::{fmt, mem::size_of};

pub const FRAMES_IN_FLIGHT: usize = 3;
pub const MAX_DIRTY_TILES: usize = FrameDamage::MAX_TILES;
const MICROSOFT_VENDOR_ID: u32 = 0x1414;
const MICROSOFT_WARP_DEVICE_ID: u32 = 0x008C;

const _: () = assert!(
    size_of::<GpuPrimitive>() == 32 && size_of::<GpuStyle>() == 48 && size_of::<GpuClip>() == 32
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HalError {
    ZeroCapacity,
    InvalidEpoch {
        requested: u64,
        current: u64,
    },
    RingSlotBusy {
        slot: usize,
        required_epoch: u64,
        completed_epoch: u64,
    },
    StaleRingHandle {
        expected_epoch: u64,
        handle_epoch: u64,
    },
    RingCapacityExceeded {
        requested: usize,
        available: usize,
    },
    RenderPassAlreadyActive,
    RenderPassNotActive,
    RenderPassStillActive,
    PipelineNotBound,
    TooManyDirtyTiles {
        requested: usize,
        max: usize,
    },
    InvalidScissorRect([u32; 4]),
    InvalidShaderMagic {
        program: ShaderProgram,
        format: ShaderFormat,
    },
    EmptyShaderEntryPoint {
        program: ShaderProgram,
        format: ShaderFormat,
    },
    InvalidBindingStride {
        program: ShaderProgram,
        binding: u32,
        expected: usize,
        actual: usize,
    },
    UnbalancedCommandStream,
}

impl fmt::Display for HalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl core::error::Error for HalError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderFormat {
    SpirV,
    Msl,
    Dxil,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderProgram {
    MorfQuad,
    WeldN,
    BlurDownsample,
    BlurUpsample,
    Present,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendDescriptor {
    pub api_name: &'static str,
    pub binding_crate: &'static str,
    pub shader_format: ShaderFormat,
    pub min_ssbo_alignment: usize,
    pub supports_push_constants: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmissionReceipt {
    pub frame_epoch: u64,
    pub submitted: bool,
    pub command_count: usize,
    pub draw_calls: usize,
    pub uploaded_bytes: usize,
}

impl SubmissionReceipt {
    #[must_use]
    pub const fn skipped(frame_epoch: u64) -> Self {
        Self {
            frame_epoch,
            submitted: false,
            command_count: 0,
            draw_calls: 0,
            uploaded_bytes: 0,
        }
    }
}

pub trait NativeBackend: Sized {
    const DESCRIPTOR: BackendDescriptor;
    fn submit_stream(
        &mut self,
        stream: &CommandStream<'_>,
        frame_epoch: u64,
    ) -> Result<SubmissionReceipt, HalError>;
    fn submission_count(&self) -> u64;
}

#[derive(Debug, Default, Clone)]
struct QueueTelemetry {
    submissions: u64,
    last_epoch: u64,
}

impl QueueTelemetry {
    fn record_stream(
        &mut self,
        stream: &CommandStream<'_>,
        frame_epoch: u64,
    ) -> Result<SubmissionReceipt, HalError> {
        if stream.is_empty() {
            return Ok(SubmissionReceipt::skipped(frame_epoch));
        }
        let (mut pass_depth, mut draw_calls, mut uploaded_bytes) = (0i32, 0usize, 0usize);
        for cmd in stream.commands() {
            match *cmd {
                GpuCommand::BeginRenderPass { .. } => pass_depth += 1,
                GpuCommand::EndRenderPass => {
                    pass_depth -= 1;
                    if pass_depth < 0 {
                        return Err(HalError::UnbalancedCommandStream);
                    }
                }
                GpuCommand::DrawInstanced { .. } => draw_calls += 1,
                GpuCommand::DrawStroke(s) => draw_calls += if s.union { 2 } else { 1 },
                GpuCommand::BackdropBlur(_) => draw_calls += 3,
                GpuCommand::PopLayer(_) => draw_calls += 1,
                GpuCommand::UploadSlice { len_bytes, .. } => uploaded_bytes += len_bytes,
                GpuCommand::BindPipeline(_)
                | GpuCommand::BindShader(_, _)
                | GpuCommand::PushLayer(_)
                | GpuCommand::SetScissor(_)
                | GpuCommand::UploadAtlasRect { .. }
                | GpuCommand::Present => {}
            }
        }
        if pass_depth != 0 {
            return Err(HalError::UnbalancedCommandStream);
        }
        self.submissions += 1;
        self.last_epoch = frame_epoch;
        Ok(SubmissionReceipt {
            frame_epoch,
            submitted: true,
            command_count: stream.len(),
            draw_calls,
            uploaded_bytes,
        })
    }
}

macro_rules! impl_native_backend {
    ($name:ident, $api:expr, $crate_name:expr, $fmt:expr, $align:expr) => {
        #[derive(Debug, Default, Clone)]
        pub struct $name {
            telemetry: QueueTelemetry,
        }
        impl NativeBackend for $name {
            const DESCRIPTOR: BackendDescriptor = BackendDescriptor {
                api_name: $api,
                binding_crate: $crate_name,
                shader_format: $fmt,
                min_ssbo_alignment: $align,
                supports_push_constants: true,
            };
            fn submit_stream(
                &mut self,
                stream: &CommandStream<'_>,
                frame_epoch: u64,
            ) -> Result<SubmissionReceipt, HalError> {
                self.telemetry.record_stream(stream, frame_epoch)
            }
            fn submission_count(&self) -> u64 {
                self.telemetry.submissions
            }
        }
    };
}
impl_native_backend!(VulkanBackend, "Vulkan 1.3", "ash", ShaderFormat::SpirV, 64);
impl_native_backend!(
    MetalBackend,
    "Metal 3",
    "objc2-metal",
    ShaderFormat::Msl,
    256
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceType {
    DiscreteGpu,
    IntegratedGpu,
    VirtualGpu,
    Cpu,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub device_type: DeviceType,
    pub driver_name: String,
    pub vram_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    NoAdaptersFound,
    OnlySoftwareAdapters,
    InsufficientVram,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardwareSelection<'a> {
    Hardware(&'a AdapterInfo),
    FallbackToCpu {
        reason: FallbackReason,
        rejected_count: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdapterFilter {
    pub prefer_discrete: bool,
    pub min_vram_bytes: u64,
    pub allow_virtual_gpu: bool,
    /// The window this device must be able to present to. Adapters that cannot are never chosen.
    pub present_to: Option<NativeSurface>,
}

impl Default for AdapterFilter {
    fn default() -> Self {
        Self {
            prefer_discrete: false,
            min_vram_bytes: 64 * 1024 * 1024,
            allow_virtual_gpu: false,
            present_to: None,
        }
    }
}

impl AdapterFilter {
    /// Effective adapter memory against `min_vram_bytes` and tie-breaking.
    ///
    /// Integrated GPUs (UMA APUs) may report a small BIOS-carved `vram_bytes` aperture (e.g. 64 MiB)
    /// while sharing multi-GiB host memory (`shared_bytes`), so integrated adapters count
    /// `vram_bytes.max(shared_bytes)`.
    #[must_use]
    pub const fn effective_vram_bytes(info: &AdapterInfo, shared_bytes: u64) -> u64 {
        match info.device_type {
            DeviceType::IntegratedGpu => {
                if shared_bytes > info.vram_bytes {
                    shared_bytes
                } else {
                    info.vram_bytes
                }
            }
            _ => info.vram_bytes,
        }
    }

    /// Classifies whether an adapter's name, driver string, or PCI `(vendor_id, device_id)`
    /// identifies a known CPU/software rasterizer (`lavapipe`, `SwiftShader`, `llvmpipe`,
    /// `softpipe`, `Microsoft Basic Render`, `WARP`, or PCI `0x1414:0x008C`).
    #[must_use]
    pub fn is_software_adapter_identity(
        name: &str,
        driver_name: &str,
        vendor_id: u32,
        device_id: u32,
    ) -> bool {
        if vendor_id == MICROSOFT_VENDOR_ID && device_id == MICROSOFT_WARP_DEVICE_ID {
            return true;
        }
        let (n, d) = (name.to_ascii_lowercase(), driver_name.to_ascii_lowercase());
        const BAD: &[&str] = &[
            "lavapipe",
            "swiftshader",
            "llvmpipe",
            "softpipe",
            "microsoft basic render",
        ];
        BAD.iter().any(|s| n.contains(s) || d.contains(s))
            || [n.as_str(), d.as_str()].iter().any(|s| {
                s.split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|w| w == "warp")
            })
    }

    #[must_use]
    pub fn is_software_adapter(info: &AdapterInfo) -> bool {
        info.device_type == DeviceType::Cpu
            || Self::is_software_adapter_identity(
                &info.name,
                &info.driver_name,
                info.vendor_id,
                info.device_id,
            )
    }

    #[must_use]
    pub fn select_hardware<'a>(&self, adapters: &'a [AdapterInfo]) -> HardwareSelection<'a> {
        self.select_hardware_slices(adapters, &[])
    }

    /// Selects a hardware adapter while supplying per-adapter shared system memory (`shared_bytes`)
    /// so integrated UMA GPUs with small dedicated apertures count `vram_bytes.max(shared_bytes)`.
    #[must_use]
    pub fn select_hardware_slices<'a>(
        &self,
        adapters: &'a [AdapterInfo],
        shared_bytes: &[u64],
    ) -> HardwareSelection<'a> {
        if adapters.is_empty() {
            return HardwareSelection::FallbackToCpu {
                reason: FallbackReason::NoAdaptersFound,
                rejected_count: 0,
            };
        }
        let (mut best, mut saw_hw): (Option<(&'a AdapterInfo, u8, u64)>, bool) = (None, false);
        for (idx, a) in adapters.iter().enumerate() {
            if Self::is_software_adapter(a)
                || (a.device_type == DeviceType::VirtualGpu && !self.allow_virtual_gpu)
            {
                continue;
            }
            saw_hw = true;
            let eff_vram =
                Self::effective_vram_bytes(a, shared_bytes.get(idx).copied().unwrap_or(0));
            if eff_vram < self.min_vram_bytes {
                continue;
            }
            let tier = match (a.device_type, self.prefer_discrete) {
                (DeviceType::DiscreteGpu, true) | (DeviceType::IntegratedGpu, false) => 4,
                (DeviceType::IntegratedGpu, true) | (DeviceType::DiscreteGpu, false) => 3,
                (DeviceType::VirtualGpu, _) => 2,
                _ => 1,
            };
            if best.is_none_or(|(_, ct, cv)| tier > ct || (tier == ct && eff_vram > cv)) {
                best = Some((a, tier, eff_vram));
            }
        }
        match best {
            Some((a, _, _)) => HardwareSelection::Hardware(a),
            None => HardwareSelection::FallbackToCpu {
                reason: if saw_hw {
                    FallbackReason::InsufficientVram
                } else {
                    FallbackReason::OnlySoftwareAdapters
                },
                rejected_count: adapters.len(),
            },
        }
    }

    /// Tuple-slice convenience wrapper around [`Self::select_hardware_slices`].
    #[must_use]
    pub fn select_hardware_with_shared<'a>(
        &self,
        adapters: &'a [(AdapterInfo, u64)],
    ) -> HardwareSelection<'a> {
        if adapters.is_empty() {
            return HardwareSelection::FallbackToCpu {
                reason: FallbackReason::NoAdaptersFound,
                rejected_count: 0,
            };
        }
        let (mut best, mut saw_hw): (Option<(&'a AdapterInfo, u8, u64)>, bool) = (None, false);
        for (a, shared) in adapters {
            if Self::is_software_adapter(a)
                || (a.device_type == DeviceType::VirtualGpu && !self.allow_virtual_gpu)
            {
                continue;
            }
            saw_hw = true;
            let eff_vram = Self::effective_vram_bytes(a, *shared);
            if eff_vram < self.min_vram_bytes {
                continue;
            }
            let tier = match (a.device_type, self.prefer_discrete) {
                (DeviceType::DiscreteGpu, true) | (DeviceType::IntegratedGpu, false) => 4,
                (DeviceType::IntegratedGpu, true) | (DeviceType::DiscreteGpu, false) => 3,
                (DeviceType::VirtualGpu, _) => 2,
                _ => 1,
            };
            if best.is_none_or(|(_, ct, cv)| tier > ct || (tier == ct && eff_vram > cv)) {
                best = Some((a, tier, eff_vram));
            }
        }
        match best {
            Some((a, _, _)) => HardwareSelection::Hardware(a),
            None => HardwareSelection::FallbackToCpu {
                reason: if saw_hw {
                    FallbackReason::InsufficientVram
                } else {
                    FallbackReason::OnlySoftwareAdapters
                },
                rejected_count: adapters.len(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct RingSlot {
    fence_epoch: u64,
    written_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingFrameHandle {
    pub slot_index: usize,
    pub epoch: u64,
    pub base_offset_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingSlice {
    pub slot_index: usize,
    pub epoch: u64,
    pub offset_bytes: usize,
    pub len_bytes: usize,
    pub element_count: usize,
}

/// Persistent 3-frame-in-flight mapped staging ring buffer with epoch fencing.
#[derive(Debug, Clone)]
pub struct TripleRingBuffer<T: Copy + Default> {
    backing: Box<[T]>,
    slot_capacity: usize,
    slots: [RingSlot; FRAMES_IN_FLIGHT],
    active_slot: usize,
    next_slot: usize,
    current_epoch: u64,
    completed_epoch: u64,
}

impl<T: Copy + Default> TripleRingBuffer<T> {
    pub fn new(slot_capacity: usize) -> Result<Self, HalError> {
        if slot_capacity == 0 {
            return Err(HalError::ZeroCapacity);
        }
        Ok(Self {
            backing: vec![T::default(); slot_capacity * FRAMES_IN_FLIGHT].into_boxed_slice(),
            slot_capacity,
            slots: [RingSlot::default(); FRAMES_IN_FLIGHT],
            active_slot: 0,
            next_slot: 0,
            current_epoch: 0,
            completed_epoch: 0,
        })
    }

    /// Whole 3-slot backing store; `RingSlice::offset_bytes` index into it.
    #[must_use]
    pub fn as_slice(&self) -> &[T] {
        &self.backing
    }
    #[must_use]
    pub const fn slot_capacity(&self) -> usize {
        self.slot_capacity
    }
    pub fn signal_gpu_completed(&mut self, epoch: u64) {
        self.completed_epoch = self.completed_epoch.max(epoch);
    }

    pub fn begin_frame(&mut self, next_epoch: u64) -> Result<RingFrameHandle, HalError> {
        if next_epoch <= self.current_epoch {
            return Err(HalError::InvalidEpoch {
                requested: next_epoch,
                current: self.current_epoch,
            });
        }
        let slot_index = self.next_slot;
        let prev = self.slots[slot_index].fence_epoch;
        if prev > self.completed_epoch {
            return Err(HalError::RingSlotBusy {
                slot: slot_index,
                required_epoch: prev,
                completed_epoch: self.completed_epoch,
            });
        }
        self.slots[slot_index] = RingSlot {
            fence_epoch: next_epoch,
            written_count: 0,
        };
        (self.active_slot, self.next_slot, self.current_epoch) =
            (slot_index, (slot_index + 1) % FRAMES_IN_FLIGHT, next_epoch);
        Ok(RingFrameHandle {
            slot_index,
            epoch: next_epoch,
            base_offset_bytes: slot_index * self.slot_capacity * size_of::<T>(),
        })
    }

    pub fn push_slice(
        &mut self,
        handle: &RingFrameHandle,
        items: &[T],
    ) -> Result<RingSlice, HalError> {
        let r = self.reserve(handle, items.len())?;
        let start = r.offset_bytes / size_of::<T>();
        self.backing[start..start + items.len()].copy_from_slice(items);
        Ok(r)
    }

    /// Claims `len` items of the active slot without writing them: the caller fills the same range of
    /// [`Self::as_mut_slice`] or of a mapped GPU buffer laid out like the backing.
    pub fn reserve(&mut self, handle: &RingFrameHandle, len: usize) -> Result<RingSlice, HalError> {
        if handle.epoch != self.current_epoch || handle.slot_index != self.active_slot {
            return Err(HalError::StaleRingHandle {
                expected_epoch: self.current_epoch,
                handle_epoch: handle.epoch,
            });
        }
        let slot = &mut self.slots[handle.slot_index];
        let available = self.slot_capacity - slot.written_count;
        if len > available {
            return Err(HalError::RingCapacityExceeded {
                requested: len,
                available,
            });
        }
        let start = handle.slot_index * self.slot_capacity + slot.written_count;
        slot.written_count += len;
        Ok(RingSlice {
            slot_index: handle.slot_index,
            epoch: handle.epoch,
            offset_bytes: start * size_of::<T>(),
            len_bytes: len * size_of::<T>(),
            element_count: len,
        })
    }

    /// Mutable whole backing, for ranges claimed with [`Self::reserve`].
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.backing
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineKind {
    Quad,
    WeldN,
    BlurDownsample,
    BlurUpsample,
    Present,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuCommand {
    BeginRenderPass {
        frame_epoch: u64,
        viewport: [u32; 2],
    },
    BindPipeline(PipelineKind),
    SetScissor([u32; 4]),
    UploadSlice {
        offset_bytes: usize,
        len_bytes: usize,
    },
    /// Uploads entry `index` of the frame's `AtlasUploadDesc` list (see `dispatch_stream`).
    UploadAtlasRect {
        index: u32,
    },
    DrawInstanced {
        vertices: u32,
        instances: u32,
        first_instance: u32,
    },
    /// Inside a render pass: blur the barrier's window along x into a scratch image, then draw primitive
    /// `prim` (a `PrimitiveKind::Backdrop`) over the target, and carry on with the pass.
    BackdropBlur(BackdropBarrier),
    /// Inside a render pass: draw a `PrimitiveKind::Stroke` primitive (`stroke.vert` / `stroke.frag`) as
    /// vertex-extruded oriented segment quads (single-pass Voronoi when `!union`, or `MAX`-blend coverage
    /// scratch + composite quad when `union`).
    DrawStroke(StrokeDraw),
    /// Binds the frame's custom fill shader `slot` (`None` = built-in quad shader) with `blend`.
    BindShader(Option<u32>, BlendMode),
    /// Pushes pooled RGBA16F layer `layer` (indexed in `GpuFrameEffects::layers`).
    PushLayer(u32),
    /// Pops layer `layer`, runs its effect chain, and composites it back onto the parent target.
    PopLayer(u32),
    EndRenderPass,
    Present,
}

/// One `PrimitiveKind::Stroke` draw (or a contiguous batch of direct strokes) cut out of the instanced quad stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StrokeDraw {
    pub prim: u32,
    pub end_prim: u32,
    pub target: u32,
    pub segs: u32,
    pub union: bool,
    pub batch: bool,
    pub window: [u32; 4],
}

/// Where a frame's instanced draw is cut: at a backdrop blur, a vertex-extruded stroke, or where the pipeline or
/// blend mode changes at primitive `prim` (`shader: None` is the quad pipeline, `Some(slot)` the custom shader).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    Backdrop(BackdropBarrier),
    Stroke(StrokeDraw),
    Pipeline {
        prim: u32,
        shader: Option<u32>,
        blend: BlendMode,
    },
    PushLayer {
        prim: u32,
        layer: u32,
    },
    PopLayer {
        prim: u32,
        layer: u32,
    },
}

impl Split {
    #[must_use]
    pub const fn prim(&self) -> u32 {
        match self {
            Self::Backdrop(b) => b.prim,
            Self::Stroke(s) => s.prim,
            Self::Pipeline { prim, .. }
            | Self::PushLayer { prim, .. }
            | Self::PopLayer { prim, .. } => *prim,
        }
    }
}

/// A backdrop blur primitive and the window it reads. Primitives before it must be drawn before its window
/// is read, so the frame's instanced draw is split at each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackdropBarrier {
    /// Index of the `Backdrop` primitive.
    pub prim: u32,
    /// Window `[sx0, sy0, sx1, sy1)` in target pixels (morf-gpu `BlurRegion::window`).
    pub window: [u32; 4],
    /// Box half-width in pixels.
    pub radius: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct CommandStream<'a> {
    commands: &'a [GpuCommand],
}
impl<'a> CommandStream<'a> {
    #[must_use]
    pub const fn commands(&self) -> &'a [GpuCommand] {
        self.commands
    }
    #[must_use]
    pub const fn len(&self) -> usize {
        self.commands.len()
    }
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct CommandEncoder {
    commands: Vec<GpuCommand>,
    in_render_pass: bool,
    bound_pipeline: Option<PipelineKind>,
}

impl CommandEncoder {
    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            commands: Vec::with_capacity(cap),
            in_render_pass: false,
            bound_pipeline: None,
        }
    }
    pub fn reset(&mut self) {
        self.commands.clear();
        self.in_render_pass = false;
        self.bound_pipeline = None;
    }

    pub fn upload_slice(&mut self, offset_bytes: usize, len_bytes: usize) -> Result<(), HalError> {
        if self.in_render_pass {
            return Err(HalError::RenderPassAlreadyActive);
        }
        if len_bytes > 0 {
            self.commands.push(GpuCommand::UploadSlice {
                offset_bytes,
                len_bytes,
            });
        }
        Ok(())
    }

    pub fn begin_render_pass(
        &mut self,
        frame_epoch: u64,
        viewport: [u32; 2],
    ) -> Result<RenderPassGuard<'_>, HalError> {
        if self.in_render_pass {
            return Err(HalError::RenderPassAlreadyActive);
        }
        (self.in_render_pass, self.bound_pipeline) = (true, None);
        self.commands.push(GpuCommand::BeginRenderPass {
            frame_epoch,
            viewport,
        });
        Ok(RenderPassGuard { enc: self })
    }

    pub fn present(&mut self) -> Result<(), HalError> {
        if self.in_render_pass {
            return Err(HalError::RenderPassStillActive);
        }
        self.commands.push(GpuCommand::Present);
        Ok(())
    }

    pub fn finish(&self) -> Result<CommandStream<'_>, HalError> {
        if self.in_render_pass {
            return Err(HalError::RenderPassStillActive);
        }
        Ok(CommandStream {
            commands: &self.commands,
        })
    }

    /// Encodes a complete damaged frame; emits zero commands on `FrameDamage::None`.
    pub fn encode_damaged_frame(
        &mut self,
        frame_epoch: u64,
        viewport: [u32; 2],
        damage: &FrameDamage,
        prim_slice: RingSlice,
        style_slice: RingSlice,
        instances: u32,
    ) -> Result<CommandStream<'_>, HalError> {
        self.encode_frame(
            frame_epoch,
            viewport,
            damage,
            &[prim_slice, style_slice],
            0,
            instances,
            &[],
        )
    }

    /// Encodes `atlas_uploads` atlas rects, the ring `slices`, then one scissored quad draw per
    /// damage tile (clamped to `viewport`). Emits zero commands for `FrameDamage::None` without uploads.
    /// `splits` (ascending `prim`) cut each draw: the primitives before a backdrop are drawn, then its
    /// blur, then the rest; a pipeline split binds its pipeline for the primitives from it on (each tile starts
    /// on the quad pipeline). A blur reads pixels outside the tile it is drawn in, so with backdrops the
    /// tiles are merged into their bounding box and drawn once.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_frame(
        &mut self,
        frame_epoch: u64,
        viewport: [u32; 2],
        damage: &FrameDamage,
        slices: &[RingSlice],
        atlas_uploads: u32,
        instances: u32,
        splits: &[Split],
    ) -> Result<CommandStream<'_>, HalError> {
        self.reset();
        if let FrameDamage::Tiles { len, .. } = *damage
            && len > MAX_DIRTY_TILES
        {
            return Err(HalError::TooManyDirtyTiles {
                requested: len,
                max: MAX_DIRTY_TILES,
            });
        }
        self.commands
            .extend((0..atlas_uploads).map(|index| GpuCommand::UploadAtlasRect { index }));
        if matches!(damage, FrameDamage::None) {
            return self.finish();
        }
        for s in slices {
            self.upload_slice(s.offset_bytes, s.len_bytes)?;
        }
        {
            let mut pass = self.begin_render_pass(frame_epoch, viewport)?;
            pass.bind_pipeline(PipelineKind::Quad);
            let full = [[0, 0, viewport[0], viewport[1]]];
            let mut tiles: &[[u32; 4]] = match damage {
                FrameDamage::Tiles { rects, len } => &rects[..*len],
                _ => &full,
            };
            let merged: [[u32; 4]; 1];
            if splits
                .iter()
                .any(|s| matches!(s, Split::Backdrop(_) | Split::PushLayer { .. }))
                && let Some(b) = damage.merged_bbox()
            {
                merged = [b];
                tiles = &merged;
            }
            let mut shader_bound = false;
            for &[x, y, w, h] in tiles {
                let (x0, y0) = (x.min(viewport[0]), y.min(viewport[1]));
                let (x1, y1) = (
                    x.saturating_add(w).min(viewport[0]),
                    y.saturating_add(h).min(viewport[1]),
                );
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                pass.set_scissor([x0, y0, x1 - x0, y1 - y0])?;
                if shader_bound {
                    pass.bind_pipeline(PipelineKind::Quad);
                    shader_bound = false;
                }
                let mut first = 0;
                for s in splits.iter().filter(|s| s.prim() <= instances) {
                    if s.prim() > first {
                        pass.draw_instanced(6, s.prim() - first, first)?;
                        first = s.prim();
                    }
                    match *s {
                        Split::Backdrop(b) if b.prim < instances => {
                            pass.backdrop_blur(b);
                            first = b.prim + 1;
                        }
                        Split::Backdrop(_) => {}
                        Split::Stroke(st) if st.prim < instances => {
                            pass.draw_stroke(st);
                            first = st.end_prim;
                        }
                        Split::Stroke(_) => {}
                        Split::Pipeline {
                            prim,
                            shader,
                            blend,
                        } if prim < instances => {
                            if shader.is_none() && blend == BlendMode::SrcOver {
                                pass.bind_pipeline(PipelineKind::Quad);
                                shader_bound = false;
                            } else {
                                pass.bind_shader(shader, blend);
                                shader_bound = true;
                            }
                            first = prim;
                        }
                        Split::Pipeline { .. } => {}
                        Split::PushLayer { layer, .. } => {
                            pass.push_layer(layer);
                            shader_bound = false;
                        }
                        Split::PopLayer { layer, .. } => {
                            pass.pop_layer(layer);
                            shader_bound = false;
                        }
                    }
                }
                if instances > first {
                    pass.draw_instanced(6, instances - first, first)?;
                }
            }
        }
        self.present()?;
        self.finish()
    }
}

/// RAII render pass scope guard — guarantees balanced `EndRenderPass` on drop.
#[derive(Debug)]
pub struct RenderPassGuard<'a> {
    enc: &'a mut CommandEncoder,
}

impl RenderPassGuard<'_> {
    pub fn bind_pipeline(&mut self, kind: PipelineKind) {
        self.enc.bound_pipeline = Some(kind);
        self.enc.commands.push(GpuCommand::BindPipeline(kind));
    }
    pub fn set_scissor(&mut self, rect: [u32; 4]) -> Result<(), HalError> {
        if rect[2] == 0 || rect[3] == 0 {
            return Err(HalError::InvalidScissorRect(rect));
        }
        self.enc.commands.push(GpuCommand::SetScissor(rect));
        Ok(())
    }
    pub fn backdrop_blur(&mut self, barrier: BackdropBarrier) {
        self.enc.commands.push(GpuCommand::BackdropBlur(barrier));
    }
    pub fn draw_stroke(&mut self, stroke: StrokeDraw) {
        self.enc.commands.push(GpuCommand::DrawStroke(stroke));
    }
    pub fn bind_shader(&mut self, slot: Option<u32>, blend: BlendMode) {
        self.enc.bound_pipeline = Some(PipelineKind::Quad);
        self.enc.commands.push(GpuCommand::BindShader(slot, blend));
    }
    pub fn push_layer(&mut self, layer: u32) {
        self.enc.commands.push(GpuCommand::PushLayer(layer));
    }
    pub fn pop_layer(&mut self, layer: u32) {
        self.enc.commands.push(GpuCommand::PopLayer(layer));
    }
    pub fn draw_instanced(
        &mut self,
        vertices: u32,
        instances: u32,
        first_instance: u32,
    ) -> Result<(), HalError> {
        if self.enc.bound_pipeline.is_none() {
            return Err(HalError::PipelineNotBound);
        }
        self.enc.commands.push(GpuCommand::DrawInstanced {
            vertices,
            instances,
            first_instance,
        });
        Ok(())
    }
}

impl Drop for RenderPassGuard<'_> {
    fn drop(&mut self) {
        self.enc.in_render_pass = false;
        self.enc.bound_pipeline = None;
        self.enc.commands.push(GpuCommand::EndRenderPass);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderBinaryDesc {
    pub program: ShaderProgram,
    pub format: ShaderFormat,
    pub entry_point: &'static str,
    pub prim_stride: usize,
    pub style_stride: usize,
    pub bytecode: &'static [u8],
}

impl ShaderBinaryDesc {
    pub fn validate(&self) -> Result<(), HalError> {
        if self.entry_point.is_empty() {
            return Err(HalError::EmptyShaderEntryPoint {
                program: self.program,
                format: self.format,
            });
        }
        if self.prim_stride != size_of::<GpuPrimitive>() {
            return Err(HalError::InvalidBindingStride {
                program: self.program,
                binding: 0,
                expected: size_of::<GpuPrimitive>(),
                actual: self.prim_stride,
            });
        }
        if self.style_stride != size_of::<GpuStyle>() {
            return Err(HalError::InvalidBindingStride {
                program: self.program,
                binding: 1,
                expected: size_of::<GpuStyle>(),
                actual: self.style_stride,
            });
        }
        let valid_magic = match self.format {
            ShaderFormat::SpirV => self.bytecode.starts_with(&[0x03, 0x02, 0x23, 0x07]),
            ShaderFormat::Dxil => self.bytecode.starts_with(b"DXBC"),
            ShaderFormat::Msl => self.bytecode.starts_with(b"MTLB"),
        };
        if !valid_magic {
            return Err(HalError::InvalidShaderMagic {
                program: self.program,
                format: self.format,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod adapter_filter_tests {
    use super::*;

    fn mk(name: &str, ty: DeviceType, vram_bytes: u64) -> AdapterInfo {
        AdapterInfo {
            name: name.to_owned(),
            vendor_id: 0x8086,
            device_id: 0x3E92,
            device_type: ty,
            driver_name: "24.0.0".to_owned(),
            vram_bytes,
        }
    }

    #[test]
    fn default_filter_prefers_integrated_over_discrete_and_accepts_64_mib_uma() {
        let filter = AdapterFilter::default();
        assert!(
            !filter.prefer_discrete,
            "2D UI plugins should prefer integrated/low-power GPUs by default"
        );
        assert!(!filter.allow_virtual_gpu);

        let dgpu = mk("Discrete GPU", DeviceType::DiscreteGpu, 8 << 30);
        let igpu = mk("Integrated APU", DeviceType::IntegratedGpu, 64 << 20);
        assert_eq!(
            filter.select_hardware(&[dgpu.clone(), igpu.clone()]),
            HardwareSelection::Hardware(&igpu),
            "default filter must prefer integrated GPU over discrete GPU and accept 64 MiB UMA"
        );

        let prefer_discrete = AdapterFilter {
            prefer_discrete: true,
            ..filter
        };
        assert_eq!(
            prefer_discrete.select_hardware(&[dgpu.clone(), igpu]),
            HardwareSelection::Hardware(&dgpu)
        );
    }

    #[test]
    fn integrated_gpu_counts_shared_system_memory_against_min_vram_bytes() {
        let filter = AdapterFilter {
            min_vram_bytes: 128 << 20,
            ..AdapterFilter::default()
        };
        let uma_apu = mk(
            "Small-Aperture UMA APU",
            DeviceType::IntegratedGpu,
            32 << 20,
        );
        let tiny_dgpu = mk("Tiny Discrete GPU", DeviceType::DiscreteGpu, 32 << 20);

        // Integrated GPU with 32 MiB BIOS aperture + 8 GiB GTT passes via shared_bytes.
        assert_eq!(
            filter.select_hardware_with_shared(&[(uma_apu.clone(), 8 << 30)]),
            HardwareSelection::Hardware(&uma_apu)
        );
        assert_eq!(
            filter.select_hardware_slices(core::slice::from_ref(&uma_apu), &[8 << 30]),
            HardwareSelection::Hardware(&uma_apu)
        );

        // Discrete GPU must NOT use shared system memory to bypass min_vram_bytes.
        assert_eq!(
            filter.select_hardware_with_shared(&[(tiny_dgpu, 8 << 30)]),
            HardwareSelection::FallbackToCpu {
                reason: FallbackReason::InsufficientVram,
                rejected_count: 1,
            }
        );

        // Software rasterizers remain rejected even with huge shared memory.
        let sw = AdapterInfo {
            name: "llvmpipe (LLVM 19)".to_owned(),
            vendor_id: 0x10005,
            device_id: 0,
            device_type: DeviceType::Cpu,
            driver_name: "lavapipe".to_owned(),
            vram_bytes: 16 << 30,
        };
        assert_eq!(
            filter.select_hardware_with_shared(&[(sw, 16 << 30)]),
            HardwareSelection::FallbackToCpu {
                reason: FallbackReason::OnlySoftwareAdapters,
                rejected_count: 1,
            }
        );
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves `TripleRingBuffer` epoch fencing, monotonic epoch validation, stale-handle rejection,
    /// and slot byte-range bounds across all symbolic slot capacities (`1..=4`), strictly-increasing
    /// epochs, reservation lengths, and GPU completion epochs (zero `kani::assume` traps).
    #[kani::proof]
    #[kani::unwind(16)]
    fn proof_triple_ring_buffer_epoch_fencing_never_overwrites_in_flight() {
        assert_eq!(
            TripleRingBuffer::<u32>::new(0).unwrap_err(),
            HalError::ZeroCapacity
        );

        let slot_cap = (kani::any::<u8>() % 4) as usize + 1;
        let mut ring = TripleRingBuffer::<u32>::new(slot_cap).unwrap();

        let e1 = u64::from(kani::any::<u32>()) + 1;
        let e2 = e1 + u64::from(kani::any::<u32>()) + 1;
        let e3 = e2 + u64::from(kani::any::<u32>()) + 1;
        let e4 = e3 + u64::from(kani::any::<u32>()) + 1;

        let h1 = ring.begin_frame(e1).unwrap();
        let h2 = ring.begin_frame(e2).unwrap();
        let h3 = ring.begin_frame(e3).unwrap();
        assert_eq!((h1.slot_index, h2.slot_index, h3.slot_index), (0, 1, 2));

        // Non-monotonic epoch must be rejected.
        assert_eq!(
            ring.begin_frame(e3).unwrap_err(),
            HalError::InvalidEpoch {
                requested: e3,
                current: e3,
            }
        );

        // Stale handle from an earlier epoch must be rejected.
        assert_eq!(
            ring.reserve(&h1, 1).unwrap_err(),
            HalError::StaleRingHandle {
                expected_epoch: e3,
                handle_epoch: e1,
            }
        );

        // Symbolic reservation on the active handle must enforce capacity and stay in-slot.
        let req_len = (kani::any::<u8>() % 6) as usize;
        match ring.reserve(&h3, req_len) {
            Ok(slice) => {
                assert!(req_len <= slot_cap);
                assert_eq!(slice.slot_index, h3.slot_index);
                assert_eq!(slice.epoch, e3);
                assert_eq!(slice.element_count, req_len);
                let slot_end = h3.base_offset_bytes + slot_cap * size_of::<u32>();
                let backing_bytes = ring.as_slice().len() * size_of::<u32>();
                assert!(slice.offset_bytes >= h3.base_offset_bytes);
                assert!(slice.offset_bytes + slice.len_bytes <= slot_end);
                assert!(slice.offset_bytes + slice.len_bytes <= backing_bytes);
            }
            Err(HalError::RingCapacityExceeded {
                requested,
                available,
            }) => {
                assert!(req_len > slot_cap);
                assert_eq!(requested, req_len);
                assert_eq!(available, slot_cap);
            }
            Err(_) => panic!("unexpected error variant from reserve"),
        }

        // Frame 4 must be rejected while slot 0 (epoch e1) is still in flight on the GPU.
        assert_eq!(
            ring.begin_frame(e4).unwrap_err(),
            HalError::RingSlotBusy {
                slot: 0,
                required_epoch: e1,
                completed_epoch: 0,
            }
        );

        // Signal an arbitrary GPU completion epoch: frame 4 succeeds iff `comp >= e1`.
        let comp: u64 = kani::any();
        ring.signal_gpu_completed(comp);
        if comp < e1 {
            assert_eq!(
                ring.begin_frame(e4).unwrap_err(),
                HalError::RingSlotBusy {
                    slot: 0,
                    required_epoch: e1,
                    completed_epoch: comp,
                }
            );
        } else {
            let h4 = ring.begin_frame(e4).unwrap();
            assert_eq!(h4.slot_index, 0);
            assert_eq!(h4.epoch, e4);
        }
    }
}
