//! Generic zero-readback GPU compute entry points on [`GpuPresenter`].
//!
//! Vulkan 1.3/1.4 supports application-registered SPIR-V compute pipelines, persistent
//! `DEVICE_LOCAL` storage buffers, and storage-image atlas write targets (pipelined inline
//! into the next graphics command buffer via [`GpuPresenter::queue_compute_op`] or executed
//! synchronously via [`GpuPresenter::execute_compute_ops`]); non-compute backends report
//! `supports_compute() == false`.

use crate::{
    AtlasTextureId, ComputeBufferDesc, ComputeBufferId, ComputeCapability, ComputeOp,
    ComputePipelineDesc, ComputePipelineId, FfiError, GpuPresenter,
};

impl GpuPresenter {
    /// Hardware compute capability of the active native GPU backend.
    #[must_use]
    pub fn compute_capability(&mut self) -> ComputeCapability {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.compute_capability();
        }
        ComputeCapability::unsupported()
    }

    /// Whether generic zero-readback GPU compute dispatch is available on this presenter.
    #[must_use]
    pub fn supports_compute(&mut self) -> bool {
        self.compute_capability().supported
    }

    /// Registers (or replaces) an application-supplied SPIR-V compute pipeline.
    pub fn register_compute_pipeline(
        &mut self,
        desc: ComputePipelineDesc,
    ) -> Result<(), FfiError> {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.register_compute_pipeline(desc);
        }
        let _ = desc;
        Err(FfiError::Backend(
            "GPU compute operations require a compute-capable Vulkan backend",
        ))
    }

    /// Destroys a registered compute pipeline if present.
    pub fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.destroy_compute_pipeline(id);
        }
        let _ = id;
        Err(FfiError::Backend(
            "GPU compute operations require a compute-capable Vulkan backend",
        ))
    }

    /// Allocates (or replaces) a persistent `DEVICE_LOCAL` compute storage buffer.
    pub fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.create_compute_buffer(desc);
        }
        let _ = desc;
        Err(FfiError::Backend(
            "GPU compute operations require a compute-capable Vulkan backend",
        ))
    }

    /// Destroys a registered compute storage buffer if present.
    pub fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.destroy_compute_buffer(id);
        }
        let _ = id;
        Err(FfiError::Backend(
            "GPU compute operations require a compute-capable Vulkan backend",
        ))
    }

    /// Queues one generic [`ComputeOp`] to execute inline inside the next graphics command buffer
    /// with zero extra submits or fence stalls.
    pub fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.queue_compute_op(op);
        }
        let _ = op;
        Err(FfiError::Backend(
            "GPU compute operations require a compute-capable Vulkan backend",
        ))
    }

    /// Discards any queued compute operations (used on editor compute error fallback).
    pub fn clear_queued_compute(&mut self) {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            dev.clear_queued_compute();
        }
    }

    /// Executes a batch of generic [`ComputeOp`]s synchronously with hardware GPU timestamping
    /// (for oracle verification and benchmarks; returns total GPU time in nanoseconds).
    pub fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError> {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.execute_compute_ops(ops);
        }
        let _ = ops;
        Err(FfiError::Backend(
            "GPU compute operations require a compute-capable Vulkan backend",
        ))
    }

    /// Returns `(device_local_bytes, host_staging_bytes)` allocated by registered compute buffers and staging.
    #[must_use]
    pub fn compute_buffer_bytes(&mut self) -> (usize, usize) {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.compute_buffer_bytes();
        }
        (0, 0)
    }

    /// Reads back `[offset .. offset + size]` bytes from a registered [`ComputeBufferId`] (test/diagnostic only).
    pub fn read_compute_buffer(
        &mut self,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>, FfiError> {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.read_compute_buffer(id, offset, size);
        }
        let _ = (id, offset, size);
        Err(FfiError::Backend(
            "compute buffer readback requires a compute-capable Vulkan backend",
        ))
    }

    /// Reads back a registered `AtlasFormat::Rgba8Unorm` storage atlas texture (test & diagnostic use only).
    pub fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        if let Some(dev) = self.vulkan_device_mut() {
            return dev.read_atlas_rgba8(id);
        }
        let _ = id;
        Err(FfiError::Backend(
            "atlas readback requires the Vulkan backend",
        ))
    }
}
