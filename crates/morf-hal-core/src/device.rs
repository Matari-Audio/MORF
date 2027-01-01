//! Unified native GPU device contract shared by Vulkan, Metal, and Direct3D 11 backends.
//!
//! `GpuPresenter` in `morf-hal-native` routes frame submission, surface lifecycle, adapter
//! telemetry, shader warming, readback, compute, and optional `scene3d` operations through this
//! trait so backend-specific glue lives solely inside each backend crate's implementation.

use crate::atlas::{AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc};
use crate::compute::{
    ComputeBufferDesc, ComputeBufferId, ComputeCapability, ComputeOp, ComputePipelineDesc,
    ComputePipelineId,
};
use crate::effects::GpuFrameEffects;
use crate::ffi::{
    DispatchStats, FfiError, GpuLimits, GpuShader, NativeSurface, PresentConfig,
    SurfaceVisibilitySnapshot,
};
use std::sync::Arc;

/// Fine-grained GPU HAL execution stages surfaced to optional watchdog/diagnostics hooks
/// without coupling HAL crates to `moose-core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HalWatchdogStage {
    NextDrawable,
    WaitCompleted,
    ShaderCompile,
    PsoCreate,
    Present,
    Map,
    FenceWait,
}

/// Optional scoped stage observer injected by higher-level runtimes (such as `moose-morf`).
pub trait HalStageHook: Send + Sync {
    /// Invokes `f` while marking `stage` active on the caller's watchdog probe.
    fn run_in_stage(&self, stage: HalWatchdogStage, f: &mut dyn FnMut());

    /// Records timing and stage metadata for a HAL teardown phase (no-op by default).
    fn record_teardown(&self, _phase: &'static str, _elapsed_ms: u64, _detail: &str) {}
}

/// Emits a teardown timing/stage breadcrumb through `hook` when installed.
#[inline]
pub fn record_hal_teardown(
    hook: Option<&dyn HalStageHook>,
    phase: &'static str,
    elapsed_ms: u64,
    detail: &str,
) {
    if let Some(hook) = hook {
        hook.record_teardown(phase, elapsed_ms, detail);
    }
}

/// Runs `f` inside `stage` when `hook` is installed, or calls `f` directly otherwise.
#[inline]
pub fn with_hal_stage<R>(
    hook: Option<&dyn HalStageHook>,
    stage: HalWatchdogStage,
    f: impl FnOnce() -> R,
) -> R {
    let Some(hook) = hook else {
        return f();
    };
    let mut f = Some(f);
    let mut out = None;
    hook.run_in_stage(stage, &mut || {
        if let Some(func) = f.take() {
            out = Some(func());
        }
    });
    match out {
        Some(value) => value,
        None => unreachable!("HalStageHook::run_in_stage must invoke its closure once"),
    }
}

/// Optional lock-free wake callback invoked from asynchronous GPU completion threads (e.g. Metal
/// `addCompletedHandler:`) on error or first eligible presentation.
pub type HalAsyncErrorWake = Arc<dyn Fn() + Send + Sync>;

/// Per-frame submission arguments passed to [`GpuDevice::execute_frame`].
#[derive(Debug, Clone, Copy)]
pub struct FrameExecDesc<'a, 'b> {
    pub stream: &'a crate::CommandStream<'b>,
    pub glyph_bake: Option<(u32, u32, bool)>,
    pub frame_spec: u32,
    pub damage_tiles: &'a [[u32; 4]],
    pub ssbo: [(usize, usize); 2],
    pub record_copies: &'a [(usize, usize, usize)],
    pub atlas: &'a [AtlasUploadDesc<'a>],
    pub clear_color: Option<[f32; 4]>,
    pub viewport: [u32; 2],
    pub hdr_peak: f32,
    pub damage: Option<[u32; 4]>,
    pub shaders: &'a [GpuShader<'a>],
    pub fx: &'a GpuFrameEffects<'a>,
}

/// Byte envelope of the actual reads submitted to a staging buffer. Slot
/// numbers alone cannot identify overlaps after a change in ring stride.
#[derive(Debug, Default, Clone, Copy)]
pub struct StagingReads {
    start: usize,
    end: usize,
}
impl StagingReads {
    pub fn overlaps(self, write: &core::ops::Range<usize>) -> bool {
        self.end > write.start && self.start < write.end
    }
    pub fn end(self) -> usize {
        self.end
    }
}

impl FrameExecDesc<'_, '_> {
    /// Check both source and destination arithmetic before recording GPU copies.
    pub fn upload_bounds(&self) -> Result<(StagingReads, usize), FfiError> {
        let overflow = FfiError::Backend("frame upload offset overflow");
        let mut reads = StagingReads {
            start: usize::MAX,
            end: 0,
        };
        let mut records = 0;
        for (src, len) in self
            .ssbo
            .into_iter()
            .chain(self.record_copies.iter().map(|&(src, _, len)| (src, len)))
        {
            if len == 0 {
                continue;
            }
            reads.start = reads.start.min(src);
            reads.end = reads.end.max(src.checked_add(len).ok_or(overflow)?);
        }
        for &(_, dst, len) in self.record_copies {
            records = records.max(dst.checked_add(len).ok_or(overflow)?);
        }
        Ok((reads, records))
    }
}

/// Retained per-device scratch for per-frame pipeline resolution. The default pipeline
/// lives on the stack, while blend and effect lists reuse their allocations.
#[derive(Debug)]
pub struct FramePipelines<P> {
    pub blends: Vec<BlendEntry<P>>,
    pub effects: Vec<P>,
}
impl<P> FramePipelines<P> {
    /// Effect indices are local to each frame, including after a failed resolution.
    pub fn prepare_effects(
        &mut self,
        shaders: &[GpuShader<'_>],
        mut resolve: impl FnMut(&GpuShader<'_>) -> Result<P, FfiError>,
    ) -> Result<(), FfiError> {
        self.effects.clear();
        for shader in shaders {
            self.effects.push(resolve(shader)?);
        }
        Ok(())
    }
}
impl<P> Default for FramePipelines<P> {
    fn default() -> Self {
        Self {
            blends: Vec::new(),
            effects: Vec::new(),
        }
    }
}

/// Preserve the positional execution API for clients that do not need per-frame hints.
#[macro_export]
macro_rules! direct_frame_method {
    ($method:ident) => {
        #[allow(clippy::too_many_arguments)]
        pub fn $method(
            &mut self,
            stream: &$crate::CommandStream<'_>,
            ssbo: [(usize, usize); 2],
            record_copies: &[(usize, usize, usize)],
            atlas: &[$crate::atlas::AtlasUploadDesc<'_>],
            clear_color: Option<[f32; 4]>,
            viewport: [u32; 2],
            hdr_peak: f32,
            damage: Option<[u32; 4]>,
            shaders: &[$crate::GpuShader<'_>],
            fx: &$crate::GpuFrameEffects<'_>,
        ) -> Result<$crate::DispatchStats, $crate::FfiError> {
            $crate::GpuDevice::execute_frame(
                self,
                &$crate::FrameExecDesc {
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
                    glyph_bake: None,
                    frame_spec: 6,
                    damage_tiles: &[],
                },
            )
        }
    };
}

/// One deduplicated `(shader_slot, blend_mode)` pipeline entry prepared for a frame.
///
/// The second pipeline is populated only for [`crate::BlendMode::Multiply`], which renders
/// an uncovered pass-2 blend.
pub type BlendEntry<P> = (Option<u32>, crate::BlendMode, P, Option<P>);

/// Scans `stream` for [`crate::GpuCommand::BindShader`] commands, deduplicates `(slot, blend)`
/// pairs in encounter order, validates shader indices against `shaders`, and resolves the
/// primary (and, for [`crate::BlendMode::Multiply`], second uncovered) pipeline into `out`.
///
/// Reuses `out`'s existing allocation in place so steady-state frames perform zero allocations.
pub fn prepare_blends<P>(
    stream: &crate::CommandStream<'_>,
    shaders: &[GpuShader<'_>],
    out: &mut Vec<BlendEntry<P>>,
    mut resolve: impl FnMut(Option<&GpuShader<'_>>, crate::BlendMode, bool) -> Result<P, FfiError>,
) -> Result<(), FfiError> {
    out.clear();
    for &cmd in stream.commands() {
        let crate::GpuCommand::BindShader(slot, blend) = cmd else {
            continue;
        };
        if out.iter().any(|e| e.0 == slot && e.1 == blend) {
            continue;
        }
        let shader = match slot {
            None => None,
            Some(s) => Some(
                shaders
                    .get(s as usize)
                    .ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?,
            ),
        };
        let primary = resolve(shader, blend, false)?;
        let second = if blend == crate::BlendMode::Multiply {
            Some(resolve(shader, blend, true)?)
        } else {
            None
        };
        out.push((slot, blend, primary, second));
    }
    Ok(())
}

/// Computes the exact 16-byte-aligned staging byte footprint required by `uploads` in one frame slot.
#[must_use]
pub fn atlas_uploads_bytes(uploads: &[AtlasUploadDesc<'_>]) -> usize {
    let mut cursor = 0usize;
    for up in uploads {
        cursor = cursor.next_multiple_of(16);
        let row_bytes =
            (up.rect.width as usize).saturating_mul(up.format.bytes_per_texel() as usize);
        let total = row_bytes.saturating_mul(up.rect.height as usize);
        cursor = cursor.saturating_add(total);
    }
    cursor
}

/// Cross-OS native GPU device contract implemented by `VulkanDevice`, `MetalDevice`, and `D3d11Device`.
pub trait GpuDevice {
    /// Static human-readable backend tier label (e.g. `"Vulkan 1.3"`, `"Metal 3"`, `"Direct3D 11"`).
    fn tier_label(&self) -> &'static str;

    /// OS-reported GPU adapter name.
    fn adapter_name(&self) -> &str;

    /// OS-reported GPU driver version string.
    fn adapter_driver_version(&self) -> &str;

    /// `(dedicated_vram_mb, shared_system_mem_mb)` reported by the adapter.
    fn adapter_memory_mb(&self) -> (u64, u64);

    /// Estimated bytes available for one new local texture, when reported by the driver.
    fn local_budget_remaining(&self) -> Option<u64>;

    /// `(pci_vendor_id, pci_device_id)` reported by the adapter.
    fn adapter_pci_ids(&self) -> (u32, u32);

    /// Active swapchain presentation mode label.
    fn swapchain_mode_name(&self) -> &'static str;

    /// Most recent completed GPU frame duration in nanoseconds, when timestamp queries are active.
    fn last_gpu_ns(&self) -> Option<u64>;

    /// Whether the most recent frame rendered directly into the 8-bit target without the HDR present pass.
    fn direct(&self) -> bool;

    /// Whether the backend has latched a fatal device-loss state.
    fn is_device_lost(&self) -> bool;

    /// Whether `err` (or latched device state) requires retiring and rebuilding this backend device.
    fn is_fatal_error(&self, err: &FfiError) -> bool {
        self.is_device_lost() || err.classify() == crate::resilience::GpuErrorClass::DeviceLost
    }

    /// Hardware resource limits reported by this backend device.
    fn limits(&self) -> GpuLimits {
        GpuLimits::default()
    }

    /// Marks the active swapchain dirty so the next frame rebuilds it cleanly without retiring the device.
    fn invalidate_swapchain(&mut self);

    /// Evicts transient caches/pools under OOM pressure.
    fn shrink_caches_for_oom(&mut self);

    /// Immediately drops all idle cached off-screen FX targets (e.g. on hide/occluded or 0-Hz idle).
    fn trim_fx_pools(&mut self) {}

    /// Resident bytes currently held in off-screen FX target pools.
    fn fx_pool_resident_bytes(&self) -> u64 {
        0
    }

    /// Configures (or disables with `None`) offscreen HDR present processing.
    fn set_present_config(&mut self, config: Option<PresentConfig>);

    /// Attaches a native window surface with optional transparent/premultiplied compositing.
    fn attach_surface_with_alpha(
        &mut self,
        surface: NativeSurface,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(), FfiError>;

    /// Updates swapchain transparency on an already-attached surface.
    fn set_surface_transparent(&mut self, transparent: bool) -> Result<(), FfiError>;

    /// Detaches and destroys any active swapchain/surface; rendering continues offscreen.
    fn detach_surface(&mut self);

    /// Pre-compiles custom fragment shaders into the backend's persistent pipeline cache.
    fn warm_shaders(&mut self, shaders: &[GpuShader<'_>]) -> Result<(), FfiError>;

    /// Work that builds every built-in pipeline of the shared device, or `None` once they exist.
    fn core_warmer(&self) -> Option<crate::shared::CoreWarmer> {
        None
    }

    /// Registers (or replaces, by id) an atlas texture on this device.
    fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError>;

    /// Whether a `viewport` frame can reuse the existing render target for partial damage.
    fn keeps_target(&self, viewport: [u32; 2]) -> bool;

    /// Whether a partial-damage frame would switch between the 8-bit and HDR render targets.
    fn switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool;

    /// Whether queued compute work should force frame execution even when the command stream is empty.
    fn has_pending_compute(&self) -> bool {
        false
    }

    /// Non-blocking preflight check: returns `true` iff `slot`'s previous GPU submission is still
    /// executing on a live surface and calling [`Self::ring_slot_mut`] would stall the caller
    /// thread waiting for GPU completion.
    fn ring_slot_is_busy(&self, _slot: usize) -> bool {
        false
    }

    /// Returns a point-in-time visibility/geometry snapshot of the attached native surface, if supported.
    fn surface_visibility_snapshot(&self) -> Option<SurfaceVisibilitySnapshot> {
        None
    }

    /// Installs an optional lock-free wake callback triggered if an async GPU command buffer
    /// fails or the first eligible drawable completes. Check the HAL error latch on wake.
    fn set_async_error_wake(&mut self, _wake: Option<HalAsyncErrorWake>) {}

    /// Returns `true` when an asynchronous GPU command buffer error is latched and awaiting
    /// recovery on the next frame/tick.
    fn has_pending_async_error(&self) -> bool {
        false
    }

    /// Total submitted drawables and covered probes on the current surface, when tracked.
    fn drawable_submissions(&self) -> Option<(u64, u64)> {
        None
    }

    /// Returns the monotonic count of non-occluded, GPU-completed presented frames when the
    /// backend presents asynchronously (e.g. Metal `addCompletedHandler:`), or `None` when
    /// submit-time `PresentOutcome::Shown` is already synchronous.
    fn confirmed_present_frames(&self) -> Option<u64> {
        None
    }

    /// Installs an optional fine-grained HAL watchdog stage hook.
    fn set_stage_hook(&mut self, _hook: Option<Arc<dyn HalStageHook>>) {}

    /// Takes and clears optional `(domain, frame_no)` metadata for the most recent backend error.
    fn take_last_error_domain_and_frame(&mut self) -> Option<(&'static str, Option<u64>)> {
        None
    }

    /// Returns `true` (and clears the latched flag) if the backend dropped or invalidated its
    /// GPU-side glyph atlas since the last check (for example, an async command-buffer error
    /// observed during `detach_surface`, `shrink_caches_for_oom`, or `finish`).
    fn take_glyph_atlas_invalidated(&mut self) -> bool {
        false
    }

    /// Maps a writable staging ring slice of at least `len` bytes for frame slot `slot`.
    /// `atlas_bytes` is the aligned staging footprint required by the frame's atlas uploads.
    fn ring_slot_mut(
        &mut self,
        len: usize,
        slot: usize,
        atlas_bytes: usize,
    ) -> Result<&mut [u8], FfiError>;

    /// Lease only the fenced slot. Offsets in GPU commands remain ring-relative.
    fn lease_slot(
        &mut self,
        len: usize,
        slot: usize,
        atlas_bytes: usize,
    ) -> Result<&mut [u8], FfiError> {
        let range = slot_range(len, slot)?;
        self.ring_slot_mut(len, slot, atlas_bytes)?
            .get_mut(range)
            .ok_or(FfiError::Backend("short staging ring"))
    }

    /// Executes one encoded frame with optional persistent record copies, atlas uploads, shaders, and effects.
    fn execute_frame(&mut self, frame: &FrameExecDesc<'_, '_>) -> Result<DispatchStats, FfiError>;

    /// Waits until the GPU finishes all submitted frames.
    fn finish(&mut self) -> Result<(), FfiError>;

    /// Reads back the linear RGBA16F render target for test/oracle verification.
    fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError>;

    /// Reads back the RGBA8 offscreen present output for test/oracle verification.
    fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError>;

    /// Reads back a tight rectangle `[x, y, width, height]` from the internal linear premultiplied
    /// `RGBA16F` render target directly into `dst` (8 bytes/pixel, little-endian IEEE 754 f16).
    fn read_target_rgba16f_rect(
        &mut self,
        rect: [u32; 4],
        dst: &mut Vec<u8>,
    ) -> Result<(), FfiError>;

    /// Reads back a tight rectangle `[x, y, width, height]` from the offscreen `RGBA8` present
    /// output directly into `dst` (4 bytes/pixel, sRGB straight alpha).
    fn read_present_rgba8_rect(
        &mut self,
        rect: [u32; 4],
        dst: &mut Vec<u8>,
    ) -> Result<(), FfiError>;

    // ---- Generic zero-readback GPU compute ----

    /// Hardware compute capability reported by this device.
    fn compute_capability(&self) -> ComputeCapability;

    /// Registers (or replaces) an application-supplied compute pipeline.
    fn register_compute_pipeline(&mut self, desc: ComputePipelineDesc) -> Result<(), FfiError>;

    /// Destroys a registered compute pipeline if present.
    fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError>;

    /// Allocates (or replaces) a persistent `DEVICE_LOCAL` compute storage buffer.
    fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError>;

    /// Destroys a registered compute storage buffer if present.
    fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError>;

    /// Queues one [`ComputeOp`] to execute inline inside the next graphics submission.
    fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError>;

    /// Discards any queued compute operations.
    fn clear_queued_compute(&mut self);

    /// Executes a batch of [`ComputeOp`]s synchronously, returning total GPU time in ns when available.
    fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError>;

    /// Returns `(device_local_bytes, host_staging_bytes)` allocated for compute buffers and staging.
    fn compute_buffer_bytes(&self) -> (usize, usize);

    /// Reads back `[offset .. offset + size]` bytes from a registered compute buffer (test/diagnostic only).
    fn read_compute_buffer(
        &mut self,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>, FfiError>;

    /// Reads back a registered `Rgba8Unorm` storage or `scene3d` atlas texture (test/diagnostic only).
    fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError>;

    /// Reads back a registered `Rgba16Float` storage or `scene3d` atlas texture decoded to linear `f32` RGBA (test/diagnostic only).
    fn read_atlas_rgba16f(&mut self, _id: AtlasTextureId) -> Result<Vec<[f32; 4]>, FfiError> {
        Err(FfiError::Backend("Rgba16Float atlas readback unsupported"))
    }

    // ---- Optional zero-copy scene3d bridge ----

    #[cfg(feature = "scene3d")]
    fn as_scene3d(&self) -> &dyn crate::scene3d::Scene3dExecutor;

    #[cfg(feature = "scene3d")]
    fn as_scene3d_mut(&mut self) -> &mut dyn crate::scene3d::Scene3dExecutor;
}

/// Generates the mechanically identical [`GpuDevice`] trait forwarding methods that delegate
/// directly to identically named inherent methods on `Self`.
///
/// Backends keep platform-specific methods (`limits`,
/// `execute_frame`, `read_target_linear`, `register_compute_pipeline`,
/// `queue_compute_op`, `execute_compute_ops`, and any custom `is_fatal_error`) explicit in
/// their `impl GpuDevice` block.
#[doc(hidden)]
#[macro_export]
macro_rules! forward_device_methods {
    (@delegate $($name:ident(&$($receiver:ident)+ $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?; )*) => {
        $(fn $name(&$($receiver)+ $(,$arg:$ty)*) $(-> $ret)? {
            Self::$name($crate::forward_device_methods!(@receiver $($receiver)+) $(,$arg)*)
        })*
    };
    (@receiver mut $this:ident) => {$this};
    (@receiver $this:ident) => {$this};
    ($source:ident) => {
        $crate::forward_device_methods!();
        fn warm_shaders(
            &mut self,
            shaders: &[$crate::ffi::GpuShader<'_>],
        ) -> Result<(), $crate::ffi::FfiError> {
            let pairs: Vec<_> = shaders
                .iter()
                .filter(|s| !s.$source.is_empty())
                .map(|s| (s.id, s.$source))
                .collect();
            Self::warm_shaders(self, &pairs)
        }
    };
    (mapped, $source:ident) => {
        $crate::forward_device_methods!($source);
        fn lease_slot(
            &mut self,
            len: usize,
            slot: usize,
            atlas_bytes: usize,
        ) -> Result<&mut [u8], $crate::ffi::FfiError> {
            Self::lease_slot(self, len, slot, atlas_bytes)
        }
        fn ring_slot_mut(
            &mut self,
            len: usize,
            slot: usize,
            atlas_bytes: usize,
        ) -> Result<&mut [u8], $crate::ffi::FfiError> {
            Self::ring_slot_mut_with_atlas(self, len, slot, atlas_bytes)
        }
    };
    () => {
        $crate::forward_device_methods!(@delegate
            tier_label(&self) -> &'static str;
            core_warmer(&self) -> Option<$crate::shared::CoreWarmer>;
            adapter_name(&self) -> &str;
            adapter_driver_version(&self) -> &str;
            adapter_memory_mb(&self) -> (u64, u64);
            local_budget_remaining(&self) -> Option<u64>;
            adapter_pci_ids(&self) -> (u32, u32);
            swapchain_mode_name(&self) -> &'static str;
            last_gpu_ns(&self) -> Option<u64>;
            direct(&self) -> bool;
            is_device_lost(&self) -> bool;
            invalidate_swapchain(&mut self);
            shrink_caches_for_oom(&mut self);
            trim_fx_pools(&mut self);
            fx_pool_resident_bytes(&self) -> u64;
            set_present_config(&mut self, config: Option<$crate::ffi::PresentConfig>);
            attach_surface_with_alpha(&mut self, surface: $crate::ffi::NativeSurface, width: u32, height: u32, transparent: bool) -> Result<(), $crate::ffi::FfiError>;
            set_surface_transparent(&mut self, transparent: bool) -> Result<(), $crate::ffi::FfiError>;
            detach_surface(&mut self);
            register_atlas(&mut self, desc: $crate::atlas::AtlasTextureDesc) -> Result<(), $crate::ffi::FfiError>;
            keeps_target(&self, viewport: [u32; 2]) -> bool;
            switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool;
            has_pending_compute(&self) -> bool;
            finish(&mut self) -> Result<(), $crate::ffi::FfiError>;
            read_present_rgba8(&mut self) -> Result<Vec<u8>, $crate::ffi::FfiError>;
            read_target_rgba16f_rect(&mut self, rect: [u32; 4], dst: &mut Vec<u8>) -> Result<(), $crate::ffi::FfiError>;
            read_present_rgba8_rect(&mut self, rect: [u32; 4], dst: &mut Vec<u8>) -> Result<(), $crate::ffi::FfiError>;
            compute_capability(&self) -> $crate::compute::ComputeCapability;
            destroy_compute_pipeline(&mut self, id: $crate::compute::ComputePipelineId) -> Result<(), $crate::ffi::FfiError>;
            create_compute_buffer(&mut self, desc: $crate::compute::ComputeBufferDesc) -> Result<(), $crate::ffi::FfiError>;
            destroy_compute_buffer(&mut self, id: $crate::compute::ComputeBufferId) -> Result<(), $crate::ffi::FfiError>;
            clear_queued_compute(&mut self);
            compute_buffer_bytes(&self) -> (usize, usize);
            read_compute_buffer(&mut self, id: $crate::compute::ComputeBufferId, offset: u64, size: usize) -> Result<Vec<u8>, $crate::ffi::FfiError>;
            read_atlas_rgba8(&mut self, id: $crate::atlas::AtlasTextureId) -> Result<Vec<u8>, $crate::ffi::FfiError>;
            read_atlas_rgba16f(&mut self, id: $crate::atlas::AtlasTextureId) -> Result<Vec<[f32; 4]>, $crate::ffi::FfiError>;
        );
        #[cfg(feature = "scene3d")]
        fn as_scene3d(&self) -> &dyn $crate::scene3d::Scene3dExecutor {
            self
        }

        #[cfg(feature = "scene3d")]
        fn as_scene3d_mut(&mut self) -> &mut dyn $crate::scene3d::Scene3dExecutor {
            self
        }
    };
}

/// Disjoint byte ranges for a fixed-size frame ring.
pub fn slot_range(len: usize, slot: usize) -> Result<core::ops::Range<usize>, FfiError> {
    let size = len / crate::FRAMES_IN_FLIGHT;
    if slot >= crate::FRAMES_IN_FLIGHT || size == 0 || !len.is_multiple_of(crate::FRAMES_IN_FLIGHT)
    {
        return Err(FfiError::Backend("invalid staging slot"));
    }
    Ok(slot * size..(slot + 1) * size)
}

/// Crops a tightly packed rectangle `[x, y, width, height]` (in pixels, `bpp` bytes per pixel)
/// from a row-major full-extent image buffer into `dst`.
pub fn crop_packed_rect(
    full: &[u8],
    extent: [u32; 2],
    rect: [u32; 4],
    bpp: usize,
    dst: &mut Vec<u8>,
) -> Result<(), FfiError> {
    let [x, y, rw, rh] = rect;
    if x.checked_add(rw).is_none_or(|end| end > extent[0])
        || y.checked_add(rh).is_none_or(|end| end > extent[1])
    {
        return Err(FfiError::Backend("readback rect out of bounds"));
    }
    dst.clear();
    if rw == 0 || rh == 0 {
        return Ok(());
    }
    let src_row_bytes = (extent[0] as usize)
        .checked_mul(bpp)
        .ok_or(FfiError::Backend("readback row size overflow"))?;
    let required_src = src_row_bytes
        .checked_mul(extent[1] as usize)
        .ok_or(FfiError::Backend("readback image size overflow"))?;
    if full.len() < required_src {
        return Err(FfiError::Backend("short readback image buffer"));
    }
    let dst_row_bytes = (rw as usize)
        .checked_mul(bpp)
        .ok_or(FfiError::Backend("readback rect row size overflow"))?;
    let dst_total = dst_row_bytes
        .checked_mul(rh as usize)
        .ok_or(FfiError::Backend("readback rect byte size overflow"))?;
    dst.reserve(dst_total);
    let x_bytes = (x as usize)
        .checked_mul(bpp)
        .ok_or(FfiError::Backend("readback rect x offset overflow"))?;
    for row in 0..rh as usize {
        let start = (y as usize + row) * src_row_bytes + x_bytes;
        dst.extend_from_slice(&full[start..start + dst_row_bytes]);
    }
    Ok(())
}

#[test]
fn staging_ranges_are_disjoint_and_reject_invalid_layouts() {
    assert_eq!(slot_range(768, 0).expect("valid slot"), 0..256);
    assert_eq!(slot_range(768, 1).expect("valid slot"), 256..512);
    assert_eq!(slot_range(768, 2).expect("valid slot"), 512..768);
    let reads = StagingReads {
        start: 256,
        end: 512,
    };
    assert!(!reads.overlaps(&(0..256)));
    assert!(!reads.overlaps(&(512..768)));
    assert!(reads.overlaps(&slot_range(1536, 0).expect("grown ring")));
    assert!(slot_range(768, 3).is_err());
    assert!(slot_range(769, 0).is_err());
    assert!(slot_range(0, 0).is_err());
    assert!(
        NativeSurface::Xlib {
            display: 1,
            window: u64::MAX
        }
        .validate()
        .is_err()
    );
    assert!(
        NativeSurface::Wayland {
            display: 1,
            surface: 0
        }
        .validate()
        .is_err()
    );
    assert!(
        NativeSurface::Win32 {
            hinstance: 0,
            hwnd: 1
        }
        .validate()
        .is_ok()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlendMode, CommandEncoder, PipelineKind};

    #[test]
    fn effect_slot_zero_is_replaced_each_frame() {
        let mut scratch = FramePipelines::default();
        for id in [1, 2] {
            let shader = GpuShader {
                id,
                spirv: &[],
                msl: "",
                hlsl: "",
            };
            scratch.prepare_effects(&[shader], |sh| Ok(sh.id)).unwrap();
            assert_eq!(scratch.effects, [id]);
        }
    }

    #[test]
    fn prepare_blends_dedups_resolves_multiply_second_pass_and_reuses_buffer() {
        let mut enc = CommandEncoder::with_capacity(16);
        {
            let mut pass = enc.begin_render_pass(1, [64, 64]).expect("pass");
            pass.bind_pipeline(PipelineKind::Quad);
            pass.bind_shader(None, BlendMode::SrcOver);
            pass.bind_shader(Some(0), BlendMode::Multiply);
            pass.bind_shader(None, BlendMode::SrcOver); // duplicate
            pass.bind_shader(Some(0), BlendMode::Multiply); // duplicate
            pass.bind_shader(Some(0), BlendMode::Add);
        }
        let stream = enc.finish().expect("stream");
        let shaders = [GpuShader {
            id: 42,
            spirv: &[],
            msl: "",
            hlsl: "",
        }];

        let mut out = Vec::with_capacity(8);
        let ptr_before = out.as_ptr();
        let mut calls = Vec::new();
        prepare_blends(&stream, &shaders, &mut out, |sh, blend, uncovered| {
            let id = sh.map(|s| s.id);
            calls.push((id, blend, uncovered));
            Ok((id, blend, uncovered))
        })
        .expect("prepare_blends");

        assert_eq!(out.as_ptr(), ptr_before, "must reuse existing Vec buffer");
        assert_eq!(out.len(), 3);
        assert_eq!(
            out[0],
            (
                None,
                BlendMode::SrcOver,
                (None, BlendMode::SrcOver, false),
                None
            )
        );
        assert_eq!(
            out[1],
            (
                Some(0),
                BlendMode::Multiply,
                (Some(42), BlendMode::Multiply, false),
                Some((Some(42), BlendMode::Multiply, true)),
            )
        );
        assert_eq!(
            out[2],
            (
                Some(0),
                BlendMode::Add,
                (Some(42), BlendMode::Add, false),
                None
            )
        );
        assert_eq!(calls.len(), 4);

        // Out-of-bounds shader slot must return an error without invoking resolver.
        let mut bad_enc = CommandEncoder::with_capacity(8);
        {
            let mut pass = bad_enc.begin_render_pass(2, [64, 64]).expect("pass");
            pass.bind_pipeline(PipelineKind::Quad);
            pass.bind_shader(Some(3), BlendMode::SrcOver);
        }
        let bad_stream = bad_enc.finish().expect("bad stream");
        let err = prepare_blends(&bad_stream, &shaders, &mut out, |_, _, _| {
            Ok((None, BlendMode::SrcOver, false))
        });
        assert_eq!(
            err,
            Err(FfiError::Backend("shader slot outside the frame's shaders"))
        );
        assert!(out.is_empty());
    }
}
