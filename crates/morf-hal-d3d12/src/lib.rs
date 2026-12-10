//! Zero-dependency Direct3D 12 backend (`D3d12FfiExecutor`, Windows `D3d12Device`, HLSL shaders, and pooled RGBA16F layers & effects).

#![cfg_attr(not(feature = "d3d12-ffi"), forbid(unsafe_code))]
#![cfg_attr(feature = "d3d12-ffi", allow(unsafe_code))]
#![warn(clippy::undocumented_unsafe_blocks)]

pub const QUAD_HLSL_SRC: &str = include_str!("../shaders/quad.hlsl");
pub const POST_HLSL_SRC: &str = include_str!("../shaders/post.hlsl");
pub const STROKE_HLSL_SRC: &str = include_str!("../shaders/stroke.hlsl");

#[cfg(feature = "d3d12-ffi")]
mod backend;
#[cfg(all(target_os = "windows", feature = "d3d12-ffi"))]
mod effects;

#[cfg(feature = "d3d12-ffi")]
pub use backend::*;
#[cfg(all(target_os = "windows", feature = "d3d12-ffi"))]
pub(crate) use backend::device;
