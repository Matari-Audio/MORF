//! Typed `objc2-metal` Metal backend (single unified `MetalTypedExecutor`, macOS `MetalDevice`, MSL shaders, and pooled RGBA16F layers & effects).

#![cfg_attr(not(feature = "metal-ffi"), forbid(unsafe_code))]
#![cfg_attr(feature = "metal-ffi", allow(unsafe_code))]
#![warn(clippy::undocumented_unsafe_blocks)]

pub const QUAD_MSL_SRC: &str = include_str!("../shaders/quad.metal");
pub const POST_MSL_SRC: &str = include_str!("../shaders/post.metal");
pub const STROKE_MSL_SRC: &str = include_str!("../shaders/stroke.metal");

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
