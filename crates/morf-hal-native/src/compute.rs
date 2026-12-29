//! Generic zero-readback GPU compute entry points on [`GpuPresenter`].
//!
//! Dispatches application-registered compute pipelines, persistent `DEVICE_LOCAL` storage buffers,
//! and storage-image atlas write targets natively across Linux Vulkan (`SPIR-V`), Windows
//! Direct3D 11 (`cs_5_0` DXBC/HLSL), and macOS Metal (`MTLComputeCommandEncoder` / MSL) via the
//! unified [`GpuDevice`] contract. Operations execute inline inside the next graphics submission
//! via [`GpuPresenter::queue_compute_op`] or synchronously via [`GpuPresenter::execute_compute_ops`];
//! CPU fallback reports `supports_compute() == false`.

use crate::{
    AtlasTextureId, ComputeBufferDesc, ComputeBufferId, ComputeCapability, ComputeOp,
    ComputePipelineDesc, ComputePipelineId, FfiError, GpuDevice, GpuPresenter,
};

const COMPUTE_BACKEND_ERR: FfiError =
    FfiError::Backend("GPU compute operations require a compute-capable native GPU backend");

impl GpuPresenter {
    fn compute_device(&mut self) -> Result<&mut dyn GpuDevice, FfiError> {
        self.gpu_device_mut().ok_or(COMPUTE_BACKEND_ERR)
    }
    /// Hardware compute capability of the active native GPU backend.
    #[must_use]
    pub fn compute_capability(&mut self) -> ComputeCapability {
        self.gpu_device().map_or_else(
            ComputeCapability::unsupported,
            GpuDevice::compute_capability,
        )
    }

    /// Whether generic zero-readback GPU compute dispatch is available on this presenter.
    #[must_use]
    pub fn supports_compute(&mut self) -> bool {
        self.compute_capability().supported
    }

    /// Registers (or replaces) an application-supplied cross-OS compute pipeline.
    pub fn register_compute_pipeline(&mut self, desc: ComputePipelineDesc) -> Result<(), FfiError> {
        self.compute_device()?.register_compute_pipeline(desc)
    }

    /// Destroys a registered compute pipeline if present.
    pub fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
        self.compute_device()?.destroy_compute_pipeline(id)
    }

    /// Allocates (or replaces) a persistent `DEVICE_LOCAL` compute storage buffer.
    pub fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
        self.compute_device()?.create_compute_buffer(desc)
    }

    /// Destroys a registered compute storage buffer if present.
    pub fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
        self.compute_device()?.destroy_compute_buffer(id)
    }

    /// Queues one generic [`ComputeOp`] to execute inline inside the next graphics command buffer
    /// with zero extra submits or fence stalls.
    pub fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        self.compute_device()?.queue_compute_op(op)
    }

    /// Discards any queued compute operations (used on editor compute error fallback).
    pub fn clear_queued_compute(&mut self) {
        if let Some(dev) = self.gpu_device_mut() {
            dev.clear_queued_compute();
        }
    }

    /// Executes a batch of generic [`ComputeOp`]s synchronously with hardware GPU timestamping
    /// (for oracle verification and benchmarks; returns total GPU time in nanoseconds).
    pub fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError> {
        self.compute_device()?.execute_compute_ops(ops)
    }

    /// Returns `(device_local_bytes, host_staging_bytes)` allocated by registered compute buffers and staging.
    #[must_use]
    pub fn compute_buffer_bytes(&mut self) -> (usize, usize) {
        self.gpu_device()
            .map_or((0, 0), GpuDevice::compute_buffer_bytes)
    }

    /// Reads back `[offset .. offset + size]` bytes from a registered [`ComputeBufferId`] (test/diagnostic only).
    pub fn read_compute_buffer(
        &mut self,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>, FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "compute buffer readback requires a compute-capable native GPU backend",
            ))?
            .read_compute_buffer(id, offset, size)
    }

    /// Reads back a registered `AtlasFormat::Rgba8Unorm` storage or `scene3d` atlas texture (test & diagnostic use only).
    pub fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "atlas readback requires a compute-capable native GPU backend",
            ))?
            .read_atlas_rgba8(id)
    }

    /// Reads back a registered `AtlasFormat::Rgba16Float` storage or `scene3d` atlas texture decoded to linear `f32` RGBA (test & diagnostic use only).
    pub fn read_atlas_rgba16f(&mut self, id: AtlasTextureId) -> Result<Vec<[f32; 4]>, FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "atlas readback requires a compute-capable native GPU backend",
            ))?
            .read_atlas_rgba16f(id)
    }
}
