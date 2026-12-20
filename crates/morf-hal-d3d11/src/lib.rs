//! Direct3D 11 (Feature Level 11_0) backend (`D3d11FfiExecutor`, Windows `D3d11Device`,
//! SM 5.0 HLSL shaders, shared per-DLL device/cache, dynamic constant buffer ring, DirectComposition +
//! `FLIP_SEQUENTIAL` + BitBlt swapchains, and pooled RGBA16F layers & effects).

#![cfg_attr(not(feature = "d3d11-ffi"), forbid(unsafe_code))]
#![cfg_attr(feature = "d3d11-ffi", allow(unsafe_code))]
#![warn(clippy::undocumented_unsafe_blocks)]

/// Built-in SM 5.0 HLSL uber quad shader (`VSMain` / `PSMain`).
pub const QUAD_HLSL_SRC: &str = include_str!("../shaders/quad.hlsl");
/// Built-in SM 5.0 HLSL post/bloom/effect shader (`PostVS` / `PostPS`).
pub const POST_HLSL_SRC: &str = include_str!("../shaders/post.hlsl");
/// Built-in SM 5.0 HLSL oriented stroke shader (`StrokeVS` / `StrokePS`).
pub const STROKE_HLSL_SRC: &str = include_str!("../shaders/stroke.hlsl");

/// Built-in shader identifier for offline precompiled SM 5.0 DXBC lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinShader {
    QuadVs,
    QuadPsNoClip,
    QuadPsClip,
    StrokeVs,
    StrokePs { has_clip: bool, has_grad: bool },
    PostVs,
    PostPs,
}

/// Optional offline-precompiled SM 5.0 DXBC bytecode hook.
///
/// Populated once Layer 4 CI runs official Microsoft FXC (`vs_5_0`/`ps_5_0`) and checks in
/// verified DXBC blobs; returns `None` until populated, triggering runtime `d3dcompiler_47.dll`
/// compilation (loaded strictly from `System32`) with on-disk DXBC caching.
#[must_use]
pub const fn precompiled_dxbc(shader: BuiltinShader) -> Option<&'static [u8]> {
    let _ = shader;
    None
}

pub mod abi;
pub mod cache;
#[cfg(all(target_os = "windows", feature = "d3d11-ffi"))]
mod compute;
#[cfg(all(target_os = "windows", feature = "d3d11-ffi"))]
mod device;
#[cfg(all(target_os = "windows", feature = "d3d11-ffi"))]
mod effects;
#[cfg(feature = "d3d11-ffi")]
mod executor;
#[cfg(all(target_os = "windows", feature = "d3d11-ffi", feature = "scene3d"))]
mod scene3d;
#[cfg(all(target_os = "windows", feature = "d3d11-ffi"))]
mod shared;

pub use abi::*;
pub use cache::*;
#[cfg(all(target_os = "windows", feature = "d3d11-ffi"))]
pub use device::D3d11Device;
#[cfg(feature = "d3d11-ffi")]
pub use executor::*;

/// Lightweight D3D11/DXGI hardware adapter fingerprint probe (`DXGI_ADAPTER_DESC1` on Windows).
#[must_use]
pub fn probe_driver_fingerprint() -> morf_hal_core::resilience::AdapterProbeInfo {
    #[cfg(all(target_os = "windows", feature = "d3d11-ffi"))]
    {
        shared::SharedD3d11::probe_d3d11_driver_fingerprint()
    }
    #[cfg(not(all(target_os = "windows", feature = "d3d11-ffi")))]
    {
        morf_hal_core::resilience::AdapterProbeInfo::no_hardware("d3d11")
    }
}
