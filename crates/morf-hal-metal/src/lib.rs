//! Typed `objc2-metal` Metal backend (single unified `MetalTypedExecutor`, macOS `MetalDevice`, MSL shaders, and pooled RGBA16F layers & effects).

#![cfg_attr(not(feature = "metal-ffi"), forbid(unsafe_code))]
#![cfg_attr(feature = "metal-ffi", allow(unsafe_code))]
#![warn(clippy::undocumented_unsafe_blocks)]

pub const QUAD_MSL_SRC: &str = concat!(
    "#include <metal_stdlib>\nusing namespace metal;\n#define MORF_SHADER_MSL 1\n",
    include_str!("../../morf-hal-core/shaders/morf_math.h"),
    "\n",
    include_str!("../shaders/quad.metal"),
);
pub const POST_MSL_SRC: &str = concat!(
    "#include <metal_stdlib>\nusing namespace metal;\n#define MORF_SHADER_MSL 1\n",
    include_str!("../../morf-hal-core/shaders/morf_math.h"),
    "\n",
    include_str!("../shaders/post.metal"),
);
pub const STROKE_MSL_SRC: &str = concat!(
    "#include <metal_stdlib>\nusing namespace metal;\n#define MORF_SHADER_MSL 1\n",
    include_str!("../../morf-hal-core/shaders/morf_math.h"),
    "\n",
    include_str!("../shaders/stroke.metal"),
);

pub mod drawable_request;
pub mod shared;

#[cfg(feature = "metal-ffi")]
mod backend;
#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
mod compute;
#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
mod effects;
#[cfg(all(target_os = "macos", feature = "metal-ffi", feature = "scene3d"))]
mod scene3d;

#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
pub(crate) use backend::device;
#[cfg(feature = "metal-ffi")]
pub use backend::*;
pub use drawable_request::{
    ASYNC_ACQUIRE_WAIT, DROP_JOIN_GRACE, DrawablePoll, DrawablePrefetcher, LayerInFlightState,
    LayerOpGuard, LayerQuiescenceRegistry, PARKED_DRAWABLE_TTL, SYNC_QUIESCE_WAIT,
    metal_sync_drawable_env_enabled, parse_sync_drawable_env, should_use_sync_drawable,
};
pub use shared::{
    BlendedPipeCacheKey, ComputePipeCacheKey, EffectPipeCacheKey, QuadPipeKey, ShaderContentHash,
    SharedMetalRegistry, SharedPipelineStore, StrokePipeKey,
};
