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
use crate::ffi::{DispatchStats, FfiError, GpuShader, NativeSurface, PresentConfig};

/// Per-frame submission arguments passed to [`GpuDevice::execute_frame`].
#[derive(Debug, Clone, Copy)]
pub struct FrameExecDesc<'a, 'b> {
    pub stream: &'a crate::CommandStream<'b>,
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
    fn is_fatal_error(&self, _err: &FfiError) -> bool {
        self.is_device_lost()
    }

    /// Whether an empty command stream with no record copies should still be reported as hardware-dispatched.
    fn mark_empty_frame_dispatched(&self) -> bool {
        false
    }

    /// Marks the active swapchain dirty so the next frame rebuilds it cleanly without retiring the device.
    fn invalidate_swapchain(&mut self);

    /// Evicts transient caches/pools under OOM pressure.
    fn shrink_caches_for_oom(&mut self);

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
    fn set_surface_transparent(&mut self, transparent: bool);

    /// Detaches and destroys any active swapchain/surface; rendering continues offscreen.
    fn detach_surface(&mut self);

    /// Pre-compiles custom fragment shaders into the backend's persistent pipeline cache.
    fn warm_shaders(&mut self, shaders: &[GpuShader<'_>]) -> Result<(), FfiError>;

    /// Registers (or replaces, by id) an atlas texture on this device.
    fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError>;

    /// Whether a `viewport` frame can reuse the existing render target for partial damage.
    fn keeps_target(&self, viewport: [u32; 2]) -> bool;

    /// Whether the last frame reached the window. `false` when the window system had no image to
    /// draw into, as for a hidden window; draw it again later.
    fn frame_was_shown(&self) -> bool {
        true
    }

    /// Whether the last present was skipped solely because the GPU queue was busy (e.g. D3D11
    /// `DXGI_ERROR_WAS_STILL_DRAWING` under `DXGI_PRESENT_DO_NOT_WAIT`) rather than the window
    /// being occluded or minimized. Callers should retry on the next refresh interval instead of
    /// pausing for the hidden-window backoff cadence.
    fn present_was_busy(&self) -> bool {
        false
    }

    /// Whether a partial-damage frame would switch between the 8-bit and HDR render targets.
    fn switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool;

    /// Stages the per-frame glyph bake request for the next [`Self::execute_frame`].
    fn set_glyph_bake(&mut self, bake: Option<(u32, u32, bool)>);

    /// Stages shader specialization hints for the next [`Self::execute_frame`].
    fn set_frame_spec(&mut self, has_clip: bool, has_stroke_grad: bool);

    /// Stages dirty tile rects for the next [`Self::execute_frame`].
    fn set_damage_tiles(&mut self, tiles: &[[u32; 4]]);

    /// Whether queued compute work should force frame execution even when the command stream is empty.
    fn has_pending_compute(&self) -> bool {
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

    /// Executes one encoded frame with optional persistent record copies, atlas uploads, shaders, and effects.
    fn execute_frame(&mut self, frame: &FrameExecDesc<'_, '_>) -> Result<DispatchStats, FfiError>;

    /// Waits until the GPU finishes all submitted frames.
    fn finish(&mut self) -> Result<(), FfiError>;

    /// Reads back the linear RGBA16F render target for test/oracle verification.
    fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError>;

    /// Reads back the RGBA8 offscreen present output for test/oracle verification.
    fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError>;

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

    /// Reads back a registered `Rgba8Unorm` storage atlas texture (test/diagnostic only).
    fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError>;

    // ---- Optional zero-copy scene3d bridge ----

    #[cfg(feature = "scene3d")]
    fn as_scene3d(&self) -> &dyn crate::scene3d::Scene3dExecutor;

    #[cfg(feature = "scene3d")]
    fn as_scene3d_mut(&mut self) -> &mut dyn crate::scene3d::Scene3dExecutor;
}
