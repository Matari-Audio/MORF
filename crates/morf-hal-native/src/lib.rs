//! Thin native GPU Hardware Abstraction Layer (HAL) for MORF Next.
//!
//! Static-dispatch native GPU facade combining shared core types (`morf-hal-core`),
//! Vulkan (`ffi_executors::vulkan`), Metal (`morf-hal-metal`), and Direct3D 11 (`morf-hal-d3d11`
//! via `windows` COM types + System32 dynamic loading) with zero `wgpu` dependency.

#![cfg_attr(
    not(any(feature = "vulkan-ffi", feature = "metal-ffi", feature = "d3d11-ffi")),
    forbid(unsafe_code)
)]
#![warn(clippy::undocumented_unsafe_blocks)]

pub mod compute;
pub mod ffi_executors;

pub use ffi_executors::{
    GpuActiveBackend, GpuCapabilities, GpuPresenter, GpuSubmitReceipt, POST_HLSL_SRC, POST_MSL_SRC,
    QUAD_HLSL_SRC, QUAD_MSL_SRC, ReadbackRegion, ReadbackSource, RecordingFfiExecutor,
    SPIRV_SHADERS, STROKE_HLSL_SRC, STROKE_MSL_SRC, assemble_spirv, gpu_required,
};
pub use morf_hal_core::*;
