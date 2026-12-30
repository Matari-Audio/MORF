//! Direct3D 11 (Feature Level 11_0) backend (`D3d11FfiExecutor`, Windows `D3d11Device`,
//! SM 5.0 HLSL shaders, shared per-DLL device/cache, dynamic constant buffer ring, DirectComposition +
//! `FLIP_SEQUENTIAL` + BitBlt swapchains, and pooled RGBA16F layers & effects).

#![cfg_attr(not(feature = "d3d11-ffi"), forbid(unsafe_code))]
#![cfg_attr(feature = "d3d11-ffi", allow(unsafe_code))]
#![warn(clippy::undocumented_unsafe_blocks)]

/// Built-in SM 5.0 HLSL uber quad shader (`VSMain` / `PSMain`), prefixed with shared pure math.
pub const QUAD_HLSL_SRC: &str = concat!(
    "#define MORF_SHADER_HLSL 1\n",
    include_str!("../../morf-hal-core/shaders/morf_math.h"),
    "\n",
    include_str!("../shaders/quad.hlsl"),
);
/// Built-in SM 5.0 HLSL post/bloom/effect shader (`PostVS` / `PostPS`), prefixed with shared pure math.
pub const POST_HLSL_SRC: &str = concat!(
    "#define MORF_SHADER_HLSL 1\n",
    include_str!("../../morf-hal-core/shaders/morf_math.h"),
    "\n",
    include_str!("../shaders/post.hlsl"),
);
/// Built-in SM 5.0 HLSL oriented stroke shader (`StrokeVS` / `StrokePS`), prefixed with shared pure math.
pub const STROKE_HLSL_SRC: &str = concat!(
    "#define MORF_SHADER_HLSL 1\n",
    include_str!("../../morf-hal-core/shaders/morf_math.h"),
    "\n",
    include_str!("../shaders/stroke.hlsl"),
);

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

#[cfg(any(test, all(target_os = "windows", feature = "d3d11-ffi")))]
fn needs_drain(swapchain: bool, pending_work: bool) -> bool {
    swapchain || pending_work
}

#[cfg(any(test, all(target_os = "windows", feature = "d3d11-ffi")))]
fn flush_for_report<T>(debug: Option<&T>) -> bool {
    debug.is_some()
}

/// Whether `D3d11Device::drop` should call `ClearState()` + `Flush()` on the shared immediate
/// context after dropping per-instance GPU resources.
///
/// Only needed when another live editor still shares `SharedD3d11` (`shared_strong_count > 1`)
/// and the device is not lost; when `shared_strong_count == 1`, `SharedD3d11::drop` immediately
/// tears down the whole device without a redundant flush.
#[cfg(any(test, all(target_os = "windows", feature = "d3d11-ffi")))]
const fn should_flush_on_device_drop(shared_strong_count: usize, device_lost: bool) -> bool {
    shared_strong_count > 1 && !device_lost
}

/// Whether `SharedState::shutdown_com` should call `ClearState()` before releasing shared COM
/// objects (skipped when the D3D11 device is already lost/removed).
#[cfg(any(test, all(target_os = "windows", feature = "d3d11-ffi")))]
const fn should_clear_state_on_shared_shutdown(device_lost: bool) -> bool {
    !device_lost
}

/// Whether `SharedState::shutdown_com` should invoke synchronous `ID3D11DeviceContext::Flush()`
/// before releasing shared COM objects.
///
/// Production builds (`report_live_objects == false`) skip synchronous `Flush()` on a dying
/// device to avoid host UI-thread driver stalls during close; debug validation builds
/// (`ID3D11Debug` attached) keep both flushes so `ReportLiveDeviceObjects` stays accurate.
#[cfg(any(test, all(target_os = "windows", feature = "d3d11-ffi")))]
const fn should_flush_on_shared_shutdown(report_live_objects: bool, device_lost: bool) -> bool {
    report_live_objects && !device_lost
}

/// Builds a typed D3D11 device-loss error carrying the `ID3D11Device::GetDeviceRemovedReason()`
/// `HRESULT` captured before the failed device is discarded.
#[cfg(any(test, all(target_os = "windows", feature = "d3d11-ffi")))]
const fn d3d11_device_lost_error(
    call: &'static str,
    hresult: i32,
    removed_reason: i32,
) -> morf_hal_core::ffi::FfiError {
    morf_hal_core::ffi::FfiError::D3d11DeviceRemoved {
        call,
        hresult,
        reason: removed_reason,
    }
}

#[cfg(all(target_os = "windows", feature = "d3d11-ffi"))]
fn elapsed_ms_u64(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(any(test, all(target_os = "windows", feature = "d3d11-ffi")))]
fn complete_detach_drain(pending: &mut bool, result: Result<(), morf_hal_core::ffi::FfiError>) {
    *pending = false;
    if let Err(error) = result {
        eprintln!("D3D11 detach fence failed: {error:?}");
    }
}

#[test]
fn timeout_during_detach_does_not_repeat_the_wait_on_drop() {
    let mut pending = true;
    assert!(needs_drain(true, pending));
    complete_detach_drain(
        &mut pending,
        Err(morf_hal_core::ffi::FfiError::Backend(
            "D3D11 event wait timed out",
        )),
    );
    assert!(!needs_drain(false, pending));
}

#[test]
fn teardown_only_drains_live_work_and_flushes_again_for_debug_reports() {
    assert!(!flush_for_report::<()>(None));
    assert!(flush_for_report(Some(&())));
    assert!(!needs_drain(false, false));
    assert!(needs_drain(false, true));
    assert!(needs_drain(true, false));
}

#[test]
fn teardown_flush_policy_avoids_redundant_and_lost_device_flushes() {
    // Sibling editor still alive on healthy shared device: flush to reclaim VRAM immediately.
    assert!(should_flush_on_device_drop(2, false));
    // Last owner of SharedD3d11: SharedD3d11::drop tears down the whole device directly.
    assert!(!should_flush_on_device_drop(1, false));
    // Lost device: never issue synchronous Flush() on a removed/hung D3D11 device.
    assert!(!should_flush_on_device_drop(2, true));
    assert!(!should_flush_on_device_drop(1, true));

    // Production SharedD3d11::drop (`report_live_objects == false`) clears CPU bindings without
    // forcing a synchronous KMD Flush(); debug live-object reporting keeps both flushes.
    assert!(should_clear_state_on_shared_shutdown(false));
    assert!(!should_clear_state_on_shared_shutdown(true));
    assert!(!should_flush_on_shared_shutdown(false, false));
    assert!(should_flush_on_shared_shutdown(true, false));
    assert!(!should_flush_on_shared_shutdown(true, true));
    assert!(!should_flush_on_shared_shutdown(false, true));
}

#[test]
fn d3d11_device_lost_error_preserves_removed_reason_and_classification() {
    let removed = 0x887A_0005_u32 as i32;
    let hung = 0x887A_0006_u32 as i32;
    let err = d3d11_device_lost_error("IDXGISwapChain::Present", removed, hung);
    assert_eq!(
        err.classify(),
        morf_hal_core::resilience::GpuErrorClass::DeviceLost
    );
    assert_eq!(err.d3d11_device_removed_reason(), Some(hung));
    assert_eq!(
        err.structured_parts(),
        ("IDXGISwapChain::Present", "HRESULT", i64::from(removed))
    );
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
