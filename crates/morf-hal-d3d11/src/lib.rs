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

/// One built-in shader permutation. See [`builtin_dxbc`].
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

/// SM 5.0 bytecode for `shader`, baked by `tools/bake_dxbc.c` with Microsoft's compiler.
///
/// Compiling these at runtime froze the first editor open for seconds.
#[must_use]
pub const fn builtin_dxbc(shader: BuiltinShader) -> &'static [u8] {
    macro_rules! dxbc {
        ($name:literal) => {
            include_bytes!(concat!("../shaders/dxbc/", $name, ".dxbc"))
        };
    }
    match shader {
        BuiltinShader::QuadVs => dxbc!("quad_vs"),
        BuiltinShader::QuadPsNoClip => dxbc!("quad_ps_clip0"),
        BuiltinShader::QuadPsClip => dxbc!("quad_ps_clip1"),
        BuiltinShader::StrokeVs => dxbc!("stroke_vs"),
        BuiltinShader::StrokePs { has_clip, has_grad } => match (has_clip, has_grad) {
            (false, false) => dxbc!("stroke_ps_clip0_grad0"),
            (true, false) => dxbc!("stroke_ps_clip1_grad0"),
            (false, true) => dxbc!("stroke_ps_clip0_grad1"),
            (true, true) => dxbc!("stroke_ps_clip1_grad1"),
        },
        BuiltinShader::PostVs => dxbc!("post_vs"),
        BuiltinShader::PostPs => dxbc!("post_ps"),
    }
}

pub mod abi;
pub mod cache;
#[cfg(any(all(target_os = "windows", feature = "d3d11-ffi"), test))]
mod compile_diag;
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
