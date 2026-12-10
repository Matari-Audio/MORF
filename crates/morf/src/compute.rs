#![forbid(unsafe_code)]
//! Safe, typed MORF 2 re-exports for the generic zero-readback GPU compute hook.

pub use morf_hal_core::atlas::{AtlasFormat, AtlasTextureDesc, AtlasTextureId};
pub use morf_hal_core::compute::{
    ComputeAccess, ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc,
    ComputeBufferId, ComputeBufferUpload, ComputeCapability, ComputeDispatch, ComputeOp,
    ComputePipelineDesc, ComputePipelineId, ComputeReceipt, MAX_COMPUTE_BINDINGS,
    MAX_COMPUTE_PUSH_BYTES,
};
pub use morf_hal_core::ffi::FfiError;
