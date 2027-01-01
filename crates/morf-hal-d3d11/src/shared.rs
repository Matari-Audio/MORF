//! Shared per-DLL `ID3D11Device`, serialized `ID3D11DeviceContext`, SM 5.0 shader/DXBC cache,
//! DirectComposition factory, and D3D11/DXGI Debug Layer diagnostics.
//!
//! All five DirectX/DComp/FXC system DLLs (`d3d11.dll`, `dxgi.dll`, `dcomp.dll`,
//! `d3dcompiler_47.dll`, `dxgidebug.dll`) are loaded dynamically from `System32` via
//! `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` + `GetProcAddress` with zero static IAT
//! imports, and every COM object is managed by Microsoft's `windows` smart pointers.

#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]

use core::ffi::{CStr, c_void};
use core::ptr::{null, null_mut};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use morf_hal_core::atlas::AtlasFormat;
use morf_hal_core::compute::ComputePipelineDesc;
use morf_hal_core::ffi::FfiError;
use morf_hal_core::{AdapterFilter, BlendMode, DeviceType, FallbackReason, SharedDeviceRegistry};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL1,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_11_0, D3D_SHADER_MACRO, D3D_SRV_DIMENSION_BUFFER, D3D_SRV_DIMENSION_BUFFEREX,
    D3D_SRV_DIMENSION_TEXTURE2D, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC, D3D11_BLEND_DEST_COLOR,
    D3D11_BLEND_INV_DEST_ALPHA, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_INV_SRC_COLOR,
    D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_OP_MAX, D3D11_BLEND_OP_REV_SUBTRACT,
    D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ZERO, D3D11_BUFFER_DESC, D3D11_BUFFER_SRV,
    D3D11_BUFFER_SRV_0, D3D11_BUFFER_SRV_1, D3D11_BUFFER_UAV, D3D11_BUFFER_UAV_FLAG_RAW,
    D3D11_BUFFEREX_SRV, D3D11_BUFFEREX_SRV_FLAG_RAW, D3D11_COLOR_WRITE_ENABLE_ALL,
    D3D11_COLOR_WRITE_ENABLE_ALPHA, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_DEBUG, D3D11_CREATE_DEVICE_FLAG,
    D3D11_CULL_NONE, D3D11_FEATURE_D3D11_OPTIONS, D3D11_FEATURE_DATA_D3D11_OPTIONS,
    D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MESSAGE, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC_0,
    D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS, D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
    D3D11_RLDO_DETAIL, D3D11_RLDO_IGNORE_INTERNAL, D3D11_RTV_DIMENSION_TEXTURE2D,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_RTV, D3D11_TEX2D_SRV, D3D11_TEX2D_UAV,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_UAV_DIMENSION_BUFFER,
    D3D11_UAV_DIMENSION_TEXTURE2D, D3D11_UNORDERED_ACCESS_VIEW_DESC,
    D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    ID3D11BlendState, ID3D11Buffer, ID3D11ComputeShader, ID3D11Debug, ID3D11Device,
    ID3D11DeviceContext, ID3D11InfoQueue, ID3D11PixelShader, ID3D11RasterizerState,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11UnorderedAccessView, ID3D11VertexShader,
};
use windows::Win32::Graphics::DirectComposition::IDCompositionDevice;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G32B32A32_FLOAT,
    DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_DEBUG_ALL, DXGI_DEBUG_RLO_DETAIL,
    DXGI_DEBUG_RLO_IGNORE_INTERNAL, DXGI_ERROR_SDK_COMPONENT_MISSING,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, DXGI_GPU_PREFERENCE_MINIMUM_POWER, IDXGIAdapter1,
    IDXGIDebug, IDXGIDevice, IDXGIFactory1, IDXGIFactory2, IDXGIFactory6,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_core::{BOOL, GUID, HRESULT, Interface, PCSTR, PCWSTR};

use crate::abi::{CB_RING_LEN, PUSH_CB_BYTES};
use crate::cache::*;
use crate::executor::{D3d11CbRing, D3d11Pipe};
use crate::{BuiltinShader, builtin_dxbc};

const CACHE_TAG_DXBC: u8 = 1;

/// Controls whether a DXBC cache insertion flushes to disk immediately or defers to a batch flush.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheFlush {
    Immediate,
    Defer,
}

type RawProc = unsafe extern "system" fn() -> isize;
type PfnCreateFactory1 = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
type PfnD3d11CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    D3D_DRIVER_TYPE,
    HMODULE,
    D3D11_CREATE_DEVICE_FLAG,
    *const D3D_FEATURE_LEVEL,
    u32,
    u32,
    *mut *mut c_void,
    *mut D3D_FEATURE_LEVEL,
    *mut *mut c_void,
) -> HRESULT;
type PfnD3dCompile = unsafe extern "system" fn(
    *const c_void,
    usize,
    PCSTR,
    *const D3D_SHADER_MACRO,
    *mut c_void,
    PCSTR,
    PCSTR,
    u32,
    u32,
    *mut *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type PfnDCompCreateDevice =
    unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type PfnDxgiGetDebugInterface = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;

/// RAII wrapper around a dynamically loaded System32 `HMODULE` calling `FreeLibrary` on `Drop`.
///
/// Always declare `OwnedHModule` fields **last** in structs holding COM smart pointers so every
/// COM object releases before its backing DLL unloads.
#[derive(Debug)]
pub(crate) struct OwnedHModule(HMODULE);

// SAFETY: Win32 `HMODULE` is a process-wide DLL handle valid across threads until `FreeLibrary`.
unsafe impl Send for OwnedHModule {}
// SAFETY: `HMODULE` is immutable after load and safe to share across threads.
unsafe impl Sync for OwnedHModule {}

impl OwnedHModule {
    pub(crate) fn load_system(name: &str) -> Option<Self> {
        let wide: Vec<u16> = name.encode_utf16().chain(core::iter::once(0)).collect();
        // SAFETY: loads a Windows system DLL strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`).
        unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .ok()
            .filter(|h| !h.is_invalid())
            .map(Self)
    }

    pub(crate) fn get_proc(&self, name: &CStr) -> Option<RawProc> {
        // SAFETY: `self.0` is a live `HMODULE` and `name` is NUL-terminated ASCII.
        unsafe { GetProcAddress(self.0, PCSTR(name.as_ptr().cast())) }
    }
}

impl Drop for OwnedHModule {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` came from `LoadLibraryExW` and drops after all backing COM objects.
            let _ = unsafe { FreeLibrary(self.0) };
        }
    }
}

pub(crate) fn hr(call: &'static str, code: HRESULT) -> Result<(), FfiError> {
    if code.is_ok() {
        Ok(())
    } else {
        eprintln!(
            "[morf-hal-d3d11] {call} failed: HRESULT=0x{:08X}",
            code.0 as u32
        );
        Err(FfiError::D3d11 {
            call,
            hresult: code.0,
        })
    }
}

pub(crate) fn hr_err(call: &'static str, err: windows_core::Error) -> FfiError {
    let hresult = err.code().0;
    eprintln!(
        "[morf-hal-d3d11] {call} failed: HRESULT=0x{:08X}",
        hresult as u32
    );
    FfiError::D3d11 { call, hresult }
}

pub(crate) fn env_truthy(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}

fn blob_bytes(blob: Option<&ID3DBlob>) -> Vec<u8> {
    let Some(b) = blob else {
        return Vec::new();
    };
    // SAFETY: `ID3DBlob` is a live COM object owning `GetBufferSize()` bytes at `GetBufferPointer()`.
    let (ptr, len) = unsafe { (b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()) };
    if ptr.is_null() || len == 0 {
        return Vec::new();
    }
    // SAFETY: `ptr` points to `len` readable bytes owned by `b` for the duration of this slice.
    unsafe { core::slice::from_raw_parts(ptr, len) }.to_vec()
}

/// System32 `d3dcompiler_47.dll` wrapper shared by 2D/compute and `scene3d` SM 5.0 shader compilation.
///
/// `_module` is kept alive for the lifetime of `compile` and any returned COM blobs.
#[derive(Debug)]
pub(crate) struct D3dCompiler {
    compile: PfnD3dCompile,
    _module: OwnedHModule,
}

impl D3dCompiler {
    pub(crate) fn load() -> Result<Self, FfiError> {
        let module = OwnedHModule::load_system("d3dcompiler_47.dll").ok_or(FfiError::Backend(
            "d3dcompiler_47.dll missing from System32",
        ))?;
        let proc = module.get_proc(c"D3DCompile").ok_or(FfiError::Backend(
            "D3DCompile missing in d3dcompiler_47.dll",
        ))?;
        // SAFETY: exported symbol signature matches `d3dcompiler.h::D3DCompile`.
        let compile = unsafe { core::mem::transmute::<RawProc, PfnD3dCompile>(proc) };
        Ok(Self {
            compile,
            _module: module,
        })
    }

    pub(crate) fn compile_sm5(
        &self,
        source: &str,
        filename: &CStr,
        entry: &CStr,
        target: &CStr,
    ) -> Result<Vec<u8>, FfiError> {
        let (mut blob_raw, mut err_raw) = (null_mut(), null_mut());
        // Raymarched `morf-shade` shaders can stall the compiler for minutes unrolling loops at `/O3`.
        let flags = D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL1;
        // SAFETY: `self.compile` comes from `self._module`, and `source`, `filename`, `entry`, and
        // `target` are valid readable buffers / NUL-terminated C strings for the duration of the call.
        let code = unsafe {
            (self.compile)(
                source.as_ptr().cast(),
                source.len(),
                PCSTR(filename.as_ptr().cast()),
                null(),
                null_mut(),
                PCSTR(entry.as_ptr().cast()),
                PCSTR(target.as_ptr().cast()),
                flags,
                0,
                &mut blob_raw,
                &mut err_raw,
            )
        };
        // SAFETY: non-null `blob_raw` from `D3DCompile` is an owning `ID3DBlob` (+1 refcount).
        let blob = (!blob_raw.is_null()).then(|| unsafe { ID3DBlob::from_raw(blob_raw) });
        // SAFETY: non-null `err_raw` from `D3DCompile` is an owning `ID3DBlob` (+1 refcount).
        let err = (!err_raw.is_null()).then(|| unsafe { ID3DBlob::from_raw(err_raw) });
        let err_bytes = blob_bytes(err.as_ref());
        if code.is_err() {
            eprintln!(
                "{}",
                crate::compile_diag::format_d3dcompile_error(
                    &entry.to_string_lossy(),
                    &target.to_string_lossy(),
                    code.0,
                    &err_bytes,
                )
            );
            return Err(FfiError::D3d11 {
                call: "D3DCompile",
                hresult: code.0,
            });
        }
        if !err_bytes.is_empty() && env_truthy("MORF_D3D_VALIDATE") {
            let warn = crate::compile_diag::sanitize_d3dcompile_error_blob(&err_bytes);
            if !warn.is_empty() {
                eprintln!(
                    "[morf-hal-d3d11] D3DCompile({}, {}) warnings: {warn}",
                    entry.to_string_lossy(),
                    target.to_string_lossy(),
                );
            }
        }
        let bytes = blob_bytes(blob.as_ref());
        if bytes.is_empty() {
            return Err(FfiError::Backend("D3DCompile returned empty DXBC"));
        }
        Ok(bytes)
    }
}

pub(crate) fn atlas_dxgi(f: AtlasFormat) -> DXGI_FORMAT {
    match f {
        AtlasFormat::R8Unorm => DXGI_FORMAT_R8_UNORM,
        AtlasFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        AtlasFormat::R32Float => DXGI_FORMAT_R32_FLOAT,
        AtlasFormat::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
        AtlasFormat::Rgba32Float => DXGI_FORMAT_R32G32B32A32_FLOAT,
    }
}

/// Owned D3D11 2D render-target texture paired with its RTV and SRV (views drop before texture).
#[derive(Debug, Clone)]
pub(crate) struct TexRtvSrv {
    pub srv: ID3D11ShaderResourceView,
    pub rtv: ID3D11RenderTargetView,
    pub tex: ID3D11Texture2D,
}

pub(crate) struct Mapping<'a> {
    dc: &'a ID3D11DeviceContext,
    resource: &'a windows::Win32::Graphics::Direct3D11::ID3D11Resource,
    pub data: windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE,
}
impl Drop for Mapping<'_> {
    fn drop(&mut self) {
        // SAFETY: only a successful Map constructs this guard, and it owns the single Unmap.
        unsafe {
            self.dc.Unmap(self.resource, 0);
        }
    }
}
impl<'a> Mapping<'a> {
    pub(crate) fn new(
        dc: &'a ID3D11DeviceContext,
        resource: &'a windows::Win32::Graphics::Direct3D11::ID3D11Resource,
        mode: windows::Win32::Graphics::Direct3D11::D3D11_MAP,
    ) -> Result<Self, FfiError> {
        let mut data = Default::default();
        // SAFETY: both COM objects remain live through Drop. Map validates usage and access.
        unsafe { dc.Map(resource, 0, mode, 0, Some(&mut data)) }
            .map_err(|e| hr_err("ID3D11DeviceContext::Map", e))?;
        let guard = Self { dc, resource, data };
        if guard.data.pData.is_null() {
            return Err(FfiError::Backend("D3D11 Map returned null"));
        }
        Ok(guard)
    }
}
pub(crate) fn write_dynamic(
    dc: &ID3D11DeviceContext,
    buf: &ID3D11Buffer,
    bytes: &[u8],
) -> Result<(), FfiError> {
    use windows::Win32::Graphics::Direct3D11::{D3D11_BUFFER_DESC, D3D11_MAP_WRITE_DISCARD};
    let mut desc = D3D11_BUFFER_DESC::default();
    // SAFETY: live buffer and initialized output descriptor.
    unsafe {
        buf.GetDesc(&mut desc);
    }
    if bytes.len() > desc.ByteWidth as usize {
        return Err(FfiError::Backend("D3D11 upload exceeds buffer"));
    }
    let mapped = Mapping::new(dc, buf, D3D11_MAP_WRITE_DISCARD)?;
    // SAFETY: WRITE_DISCARD returns fresh storage of ByteWidth bytes, checked above.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.data.pData.cast(), bytes.len());
    }
    Ok(())
}

pub(crate) fn create_tex2d(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    fmt: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D, FfiError> {
    morf_hal_core::validate_texture_extent_2d(w, h, D3D11_MAX_TEXTURE_DIM_2D)?;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut tex = None;
    // SAFETY: `device` is a live `ID3D11Device` and `desc` is valid.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
        .map_err(|e| hr_err("ID3D11Device::CreateTexture2D", e))?;
    tex.ok_or(FfiError::Backend(
        "ID3D11Device::CreateTexture2D returned null",
    ))
}

pub(crate) fn create_tex_srv(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
    fmt: DXGI_FORMAT,
) -> Result<ID3D11ShaderResourceView, FfiError> {
    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
            },
        },
    };
    let mut srv = None;
    // SAFETY: `device` and `tex` are live D3D11 COM objects and `desc` matches `TEXTURE2D`.
    unsafe { device.CreateShaderResourceView(tex, Some(&desc), Some(&mut srv)) }
        .map_err(|e| hr_err("ID3D11Device::CreateShaderResourceView(tex)", e))?;
    srv.ok_or(FfiError::Backend(
        "ID3D11Device::CreateShaderResourceView(tex) returned null",
    ))
}

pub(crate) fn create_tex_rtv(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
    fmt: DXGI_FORMAT,
) -> Result<ID3D11RenderTargetView, FfiError> {
    let desc = D3D11_RENDER_TARGET_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 },
        },
    };
    let mut rtv = None;
    // SAFETY: `device` and `tex` are live D3D11 COM objects and `desc` matches `TEXTURE2D`.
    unsafe { device.CreateRenderTargetView(tex, Some(&desc), Some(&mut rtv)) }
        .map_err(|e| hr_err("ID3D11Device::CreateRenderTargetView", e))?;
    rtv.ok_or(FfiError::Backend(
        "ID3D11Device::CreateRenderTargetView returned null",
    ))
}

pub(crate) fn create_tex_uav(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
    fmt: DXGI_FORMAT,
) -> Result<ID3D11UnorderedAccessView, FfiError> {
    let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 },
        },
    };
    let mut uav = None;
    // SAFETY: `device` and `tex` are live D3D11 COM objects and `desc` matches `TEXTURE2D`.
    unsafe { device.CreateUnorderedAccessView(tex, Some(&desc), Some(&mut uav)) }
        .map_err(|e| hr_err("ID3D11Device::CreateUnorderedAccessView(tex)", e))?;
    uav.ok_or(FfiError::Backend(
        "ID3D11Device::CreateUnorderedAccessView(tex) returned null",
    ))
}

pub(crate) fn create_raw_buf(
    device: &ID3D11Device,
    bytes: u32,
    bind_flags: u32,
) -> Result<ID3D11Buffer, FfiError> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes.max(4),
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS.0 as u32,
        StructureByteStride: 0,
    };
    let mut buf = None;
    // SAFETY: `device` is a live `ID3D11Device` and `desc` is valid.
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buf)) }
        .map_err(|e| hr_err("ID3D11Device::CreateBuffer(raw)", e))?;
    buf.ok_or(FfiError::Backend(
        "ID3D11Device::CreateBuffer(raw) returned null",
    ))
}

pub(crate) fn create_raw_buf_srv(
    device: &ID3D11Device,
    buf: &ID3D11Buffer,
    first_word: u32,
    num_words: u32,
) -> Result<ID3D11ShaderResourceView, FfiError> {
    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D_SRV_DIMENSION_BUFFEREX,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            BufferEx: D3D11_BUFFEREX_SRV {
                FirstElement: first_word,
                NumElements: num_words.max(1),
                Flags: D3D11_BUFFEREX_SRV_FLAG_RAW.0 as u32,
            },
        },
    };
    let mut srv = None;
    // SAFETY: `device` and `buf` are live D3D11 COM objects and `desc` matches raw `BUFFEREX`.
    unsafe { device.CreateShaderResourceView(buf, Some(&desc), Some(&mut srv)) }
        .map_err(|e| hr_err("ID3D11Device::CreateShaderResourceView(raw_buf)", e))?;
    srv.ok_or(FfiError::Backend(
        "ID3D11Device::CreateShaderResourceView(raw_buf) returned null",
    ))
}

pub(crate) fn create_raw_buf_uav(
    device: &ID3D11Device,
    buf: &ID3D11Buffer,
    first_word: u32,
    num_words: u32,
) -> Result<ID3D11UnorderedAccessView, FfiError> {
    let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D11_BUFFER_UAV {
                FirstElement: first_word,
                NumElements: num_words.max(1),
                Flags: D3D11_BUFFER_UAV_FLAG_RAW.0 as u32,
            },
        },
    };
    let mut uav = None;
    // SAFETY: `device` and `buf` are live D3D11 COM objects and `desc` matches raw `BUFFER`.
    unsafe { device.CreateUnorderedAccessView(buf, Some(&desc), Some(&mut uav)) }
        .map_err(|e| hr_err("ID3D11Device::CreateUnorderedAccessView(raw_buf)", e))?;
    uav.ok_or(FfiError::Backend(
        "ID3D11Device::CreateUnorderedAccessView(raw_buf) returned null",
    ))
}

pub(crate) fn create_dynamic_cb_sized(
    device: &ID3D11Device,
    bytes: u32,
) -> Result<ID3D11Buffer, FfiError> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut cb = None;
    // SAFETY: `device` is a live `ID3D11Device` and `desc` is valid.
    unsafe { device.CreateBuffer(&desc, None, Some(&mut cb)) }
        .map_err(|e| hr_err("ID3D11Device::CreateBuffer(cb)", e))?;
    cb.ok_or(FfiError::Backend(
        "ID3D11Device::CreateBuffer(cb) returned null",
    ))
}

pub(crate) fn create_tex_rtv_srv(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    fmt: DXGI_FORMAT,
) -> Result<TexRtvSrv, FfiError> {
    let tex = create_tex2d(
        device,
        w,
        h,
        fmt,
        D3D11_USAGE_DEFAULT,
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        0,
    )?;
    let rtv = create_tex_rtv(device, &tex, fmt)?;
    let srv = create_tex_srv(device, &tex, fmt)?;
    Ok(TexRtvSrv { srv, rtv, tex })
}

pub(crate) fn create_structured_buf(
    device: &ID3D11Device,
    bytes: u32,
    stride: u32,
    dynamic: bool,
) -> Result<(ID3D11Buffer, ID3D11ShaderResourceView), FfiError> {
    let bw = bytes.max(stride);
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bw,
        Usage: if dynamic {
            D3D11_USAGE_DYNAMIC
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: if dynamic {
            D3D11_CPU_ACCESS_WRITE.0 as u32
        } else {
            0
        },
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
        StructureByteStride: stride,
    };
    let mut buf = None;
    // SAFETY: `device` is a live `ID3D11Device` and `desc` is valid.
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buf)) }
        .map_err(|e| hr_err("ID3D11Device::CreateBuffer(structured)", e))?;
    let buf = buf.ok_or(FfiError::Backend(
        "ID3D11Device::CreateBuffer(structured) returned null",
    ))?;
    let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D_SRV_DIMENSION_BUFFER,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D11_BUFFER_SRV {
                Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 },
                Anonymous2: D3D11_BUFFER_SRV_1 {
                    NumElements: (bw / stride).max(1),
                },
            },
        },
    };
    let mut srv = None;
    // SAFETY: `device` and `buf` are live D3D11 COM objects and `srv_desc` matches structured buffer.
    unsafe { device.CreateShaderResourceView(&buf, Some(&srv_desc), Some(&mut srv)) }
        .map_err(|e| hr_err("ID3D11Device::CreateShaderResourceView(buf)", e))?;
    let srv = srv.ok_or(FfiError::Backend(
        "ID3D11Device::CreateShaderResourceView(buf) returned null",
    ))?;
    Ok((buf, srv))
}

fn create_dynamic_cb(device: &ID3D11Device) -> Result<ID3D11Buffer, FfiError> {
    create_dynamic_cb_sized(device, PUSH_CB_BYTES)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlendKey {
    Mode(BlendMode, bool),
    StrokeCov,
}

fn rt_blend_desc(key: BlendKey) -> D3D11_RENDER_TARGET_BLEND_DESC {
    let all = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    let alpha = D3D11_COLOR_WRITE_ENABLE_ALPHA.0 as u8;
    let (en, sc, dc, oc, sa, da, oa, mask) = match key {
        BlendKey::StrokeCov => (
            true,
            D3D11_BLEND_ONE,
            D3D11_BLEND_ONE,
            D3D11_BLEND_OP_MAX,
            D3D11_BLEND_ONE,
            D3D11_BLEND_ONE,
            D3D11_BLEND_OP_MAX,
            all,
        ),
        BlendKey::Mode(blend, uncovered) => morf_hal_core::frame::BlendFactors {
            zero: D3D11_BLEND_ZERO,
            one: D3D11_BLEND_ONE,
            src_alpha: D3D11_BLEND_SRC_ALPHA,
            inv_src_alpha: D3D11_BLEND_INV_SRC_ALPHA,
            inv_dst_alpha: D3D11_BLEND_INV_DEST_ALPHA,
            dst_color: D3D11_BLEND_DEST_COLOR,
            inv_src_color: D3D11_BLEND_INV_SRC_COLOR,
            add: D3D11_BLEND_OP_ADD,
            rev_sub: D3D11_BLEND_OP_REV_SUBTRACT,
            rgba: all,
            alpha,
        }
        .resolve(blend, uncovered),
    };
    D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: BOOL::from(en),
        SrcBlend: sc,
        DestBlend: dc,
        BlendOp: oc,
        SrcBlendAlpha: sa,
        DestBlendAlpha: da,
        BlendOpAlpha: oa,
        RenderTargetWriteMask: mask,
    }
}

const fn builtin_slot(b: BuiltinShader) -> usize {
    match b {
        BuiltinShader::QuadVs => 0,
        BuiltinShader::QuadPsNoClip => 1,
        BuiltinShader::QuadPsClip => 2,
        BuiltinShader::StrokeVs => 3,
        BuiltinShader::StrokePs { has_clip, has_grad } => {
            4 + has_clip as usize + ((has_grad as usize) << 1)
        }
        BuiltinShader::PostVs => 8,
        BuiltinShader::PostPs => 9,
    }
}

#[derive(Debug)]
enum BuiltinSlot {
    Vs(ID3D11VertexShader),
    Ps(ID3D11PixelShader),
}

/// Serialized immediate context + compiled shader/state/DXBC cache shared across editor instances.
///
/// Field declaration order guarantees every COM smart pointer releases *before* its backing
/// `OwnedHModule` (`_dll_dcomp`, `compiler`) calls `FreeLibrary`.
#[derive(Debug)]
pub(crate) struct SharedState {
    pub dc: Option<ID3D11DeviceContext>,
    pub cb_ring: Option<D3d11CbRing<ID3D11Buffer>>,
    pub rasterizer: Option<ID3D11RasterizerState>,
    pub sampler: Option<ID3D11SamplerState>,
    pub dummy_srv: Option<ID3D11ShaderResourceView>,
    pub dummy_tex: Option<ID3D11Texture2D>,
    pub dcomp_dev: Option<IDCompositionDevice>,
    builtins: [Option<BuiltinSlot>; 10],
    custom_ps: Vec<(morf_hal_core::frame::ShaderKey, ID3D11PixelShader)>,
    fallback_effect_ps: Option<ID3D11PixelShader>,
    failed_custom_shaders: FailedShaderCache,
    blend_states: Vec<(BlendKey, ID3D11BlendState)>,
    cache_path: Option<PathBuf>,
    cache_entries: Vec<(u8, u64, Vec<u8>)>,
    pub cache_loaded_bytes: usize,
    cache_tracker: CacheSaveTracker,
    // Backing System32 DLLs MUST stay LAST so all COM objects above release before `FreeLibrary`.
    _dll_dcomp: Option<OwnedHModule>,
    compiler: Option<Arc<D3dCompiler>>,
}

// SAFETY: `SharedState` is exclusively mutated while holding `SharedD3d11::state: Mutex<SharedState>`;
// `IDCompositionDevice` is cloned out under the lock for off-lock composition swapchain setup and
// its COM methods are thread-safe per MSDN.
unsafe impl Send for SharedState {}

impl SharedState {
    #[inline]
    pub(crate) fn dc(&self) -> Result<&ID3D11DeviceContext, FfiError> {
        self.dc.as_ref().ok_or(FfiError::Backend(
            "D3D11 immediate context already shut down",
        ))
    }

    #[inline]
    pub(crate) fn dummy_srv(&self) -> Result<&ID3D11ShaderResourceView, FfiError> {
        self.dummy_srv
            .as_ref()
            .ok_or(FfiError::Backend("D3D11 dummy SRV unavailable"))
    }

    #[inline]
    pub(crate) fn rasterizer(&self) -> Result<&ID3D11RasterizerState, FfiError> {
        self.rasterizer
            .as_ref()
            .ok_or(FfiError::Backend("D3D11 rasterizer unavailable"))
    }

    #[inline]
    pub(crate) fn sampler(&self) -> Result<&ID3D11SamplerState, FfiError> {
        self.sampler
            .as_ref()
            .ok_or(FfiError::Backend("D3D11 sampler unavailable"))
    }

    fn load_d3dcompiler(&mut self) -> Result<Arc<D3dCompiler>, FfiError> {
        if let Some(c) = self.compiler.as_ref() {
            return Ok(Arc::clone(c));
        }
        let c = Arc::new(D3dCompiler::load()?);
        self.compiler = Some(Arc::clone(&c));
        Ok(c)
    }

    pub(crate) fn ensure_dcomp_device(
        &mut self,
        device: &ID3D11Device,
    ) -> Result<IDCompositionDevice, FfiError> {
        if let Some(dcomp) = self.dcomp_dev.as_ref() {
            return Ok(dcomp.clone());
        }
        let dll = OwnedHModule::load_system("dcomp.dll")
            .ok_or(FfiError::Backend("dcomp.dll missing from System32"))?;
        let proc = dll
            .get_proc(c"DCompositionCreateDevice")
            .ok_or(FfiError::Backend(
                "DCompositionCreateDevice missing in dcomp.dll",
            ))?;
        // SAFETY: signature matches `dcomp.h::DCompositionCreateDevice`.
        let create_fn = unsafe { core::mem::transmute::<RawProc, PfnDCompCreateDevice>(proc) };
        let dxgi_dev: IDXGIDevice = device.cast().map_err(|e| hr_err("QI(IDXGIDevice)", e))?;
        let mut raw = null_mut();
        // SAFETY: `dxgi_dev` is a live `IDXGIDevice` and `raw` receives an owning `IDCompositionDevice`.
        hr("DCompositionCreateDevice", unsafe {
            create_fn(dxgi_dev.as_raw(), &IDCompositionDevice::IID, &mut raw)
        })?;
        if raw.is_null() {
            return Err(FfiError::Backend("DCompositionCreateDevice returned null"));
        }
        // SAFETY: `raw` is a newly created non-null `IDCompositionDevice` (+1 refcount).
        let dcomp = unsafe { IDCompositionDevice::from_raw(raw) };
        self._dll_dcomp = Some(dll);
        self.dcomp_dev = Some(dcomp.clone());
        Ok(dcomp)
    }

    fn create_vs(device: &ID3D11Device, dxbc: &[u8]) -> Result<ID3D11VertexShader, FfiError> {
        let mut vs = None;
        // SAFETY: `device` is a live `ID3D11Device` and `dxbc` is valid SM 5.0 bytecode.
        unsafe { device.CreateVertexShader(dxbc, None, Some(&mut vs)) }
            .map_err(|e| hr_err("CreateVertexShader", e))?;
        vs.ok_or(FfiError::Backend("CreateVertexShader returned null"))
    }

    fn create_ps(device: &ID3D11Device, dxbc: &[u8]) -> Result<ID3D11PixelShader, FfiError> {
        let mut ps = None;
        // SAFETY: `device` is a live `ID3D11Device` and `dxbc` is valid SM 5.0 bytecode.
        unsafe { device.CreatePixelShader(dxbc, None, Some(&mut ps)) }
            .map_err(|e| hr_err("CreatePixelShader", e))?;
        ps.ok_or(FfiError::Backend("CreatePixelShader returned null"))
    }

    fn builtin_vs(
        &mut self,
        device: &ID3D11Device,
        b: BuiltinShader,
    ) -> Result<ID3D11VertexShader, FfiError> {
        let idx = builtin_slot(b);
        if let Some(BuiltinSlot::Vs(vs)) = self.builtins[idx].as_ref() {
            return Ok(vs.clone());
        }
        let vs = Self::create_vs(device, builtin_dxbc(b))?;
        self.builtins[idx] = Some(BuiltinSlot::Vs(vs.clone()));
        Ok(vs)
    }

    fn builtin_ps(
        &mut self,
        device: &ID3D11Device,
        b: BuiltinShader,
    ) -> Result<ID3D11PixelShader, FfiError> {
        let idx = builtin_slot(b);
        if let Some(BuiltinSlot::Ps(ps)) = self.builtins[idx].as_ref() {
            return Ok(ps.clone());
        }
        let ps = Self::create_ps(device, builtin_dxbc(b))?;
        self.builtins[idx] = Some(BuiltinSlot::Ps(ps.clone()));
        Ok(ps)
    }

    fn blend_state(
        &mut self,
        device: &ID3D11Device,
        key: BlendKey,
    ) -> Result<ID3D11BlendState, FfiError> {
        if let Some((_, bs)) = self.blend_states.iter().find(|(k, _)| *k == key) {
            return Ok(bs.clone());
        }
        let mut arr = [rt_blend_desc(BlendKey::Mode(BlendMode::Opaque, false)); 8];
        arr[0] = rt_blend_desc(key);
        let desc = D3D11_BLEND_DESC {
            AlphaToCoverageEnable: BOOL(0),
            IndependentBlendEnable: BOOL(0),
            RenderTarget: arr,
        };
        let mut bs = None;
        // SAFETY: `device` is a live `ID3D11Device` and `desc` is valid.
        unsafe { device.CreateBlendState(&desc, Some(&mut bs)) }
            .map_err(|e| hr_err("ID3D11Device::CreateBlendState", e))?;
        let bs = bs.ok_or(FfiError::Backend(
            "ID3D11Device::CreateBlendState returned null",
        ))?;
        self.blend_states.push((key, bs.clone()));
        Ok(bs)
    }

    pub(crate) fn quad_pipe(
        &mut self,
        dev: &ID3D11Device,
        has_clip: bool,
        blend: BlendMode,
        uncovered: bool,
    ) -> Result<D3d11Pipe<ID3D11DeviceContext>, FfiError> {
        let vs = self.builtin_vs(dev, BuiltinShader::QuadVs)?;
        let ps = self.builtin_ps(
            dev,
            if has_clip {
                BuiltinShader::QuadPsClip
            } else {
                BuiltinShader::QuadPsNoClip
            },
        )?;
        Ok(D3d11Pipe {
            vs,
            ps,
            blend: self.blend_state(dev, BlendKey::Mode(blend, uncovered))?,
        })
    }

    pub(crate) fn stroke_pipe(
        &mut self,
        dev: &ID3D11Device,
        has_clip: bool,
        has_grad: bool,
        cov: bool,
    ) -> Result<D3d11Pipe<ID3D11DeviceContext>, FfiError> {
        let vs = self.builtin_vs(dev, BuiltinShader::StrokeVs)?;
        let ps = self.builtin_ps(
            dev,
            BuiltinShader::StrokePs {
                has_clip: !cov && has_clip,
                has_grad: !cov && has_grad,
            },
        )?;
        let key = if cov {
            BlendKey::StrokeCov
        } else {
            BlendKey::Mode(BlendMode::SrcOver, false)
        };
        Ok(D3d11Pipe {
            vs,
            ps,
            blend: self.blend_state(dev, key)?,
        })
    }

    pub(crate) fn post_pipes(
        &mut self,
        dev: &ID3D11Device,
    ) -> Result<[D3d11Pipe<ID3D11DeviceContext>; 3], FfiError> {
        let (vs, ps) = (
            self.builtin_vs(dev, BuiltinShader::PostVs)?,
            self.builtin_ps(dev, BuiltinShader::PostPs)?,
        );
        let b0 = self.blend_state(dev, BlendKey::Mode(BlendMode::Opaque, false))?;
        let b1 = self.blend_state(dev, BlendKey::Mode(BlendMode::Add, false))?;
        let b2 = self.blend_state(dev, BlendKey::Mode(BlendMode::SrcOver, false))?;
        Ok([
            D3d11Pipe {
                vs: vs.clone(),
                ps: ps.clone(),
                blend: b0,
            },
            D3d11Pipe {
                vs: vs.clone(),
                ps: ps.clone(),
                blend: b1,
            },
            D3d11Pipe { vs, ps, blend: b2 },
        ])
    }

    pub(crate) fn compiled_shader_count(&self) -> usize {
        self.builtins.iter().filter(|s| s.is_some()).count() + self.custom_ps.len()
    }

    /// Unbinds pipeline slots and drops every COM object held by `SharedState` before
    /// `ID3D11Debug::ReportLiveDeviceObjects` runs. Backing DLL handles drop afterward.
    ///
    /// Synchronous `ID3D11DeviceContext::Flush()` is skipped in production builds
    /// (`!report_live_objects`) and whenever `device_lost` is true so closing an editor does not
    /// stall the host UI thread inside the driver right before destroying the device.
    ///
    /// Returns `(clear_flush_ms, child_release_ms)` for teardown diagnostics.
    fn shutdown_com(&mut self, report_live_objects: bool, device_lost: bool) -> (u64, u64) {
        let flush = crate::should_flush_on_shared_shutdown(report_live_objects, device_lost);
        let clear_start = Instant::now();
        if let Some(dc) = self.dc.as_ref()
            && crate::should_clear_state_on_shared_shutdown(device_lost)
        {
            // SAFETY: clear CPU-side pipeline bindings before releasing child objects;
            // only flush synchronously when debug live-object reporting is active.
            unsafe {
                dc.ClearState();
                if flush {
                    dc.Flush();
                }
            }
        }
        let clear_flush_ms = crate::elapsed_ms_u64(clear_start.elapsed());
        let release_start = Instant::now();
        self.custom_ps.clear();
        self.fallback_effect_ps = None;
        self.failed_custom_shaders.clear();
        self.blend_states.clear();
        for slot in &mut self.builtins {
            *slot = None;
        }
        self.cb_ring = None;
        self.dummy_srv = None;
        self.dummy_tex = None;
        self.sampler = None;
        self.rasterizer = None;
        self.dcomp_dev = None;
        if let Some(dc) = self.dc.take()
            && flush
        {
            // SAFETY: second flush drains deferred destruction queue before `ReportLiveDeviceObjects`.
            unsafe { dc.Flush() };
        }
        let child_release_ms = crate::elapsed_ms_u64(release_start.elapsed());
        (clear_flush_ms, child_release_ms)
    }
}

#[derive(Clone, Default)]
struct DebugTeardownHook(Option<Arc<dyn morf_hal_core::HalStageHook>>);

impl core::fmt::Debug for DebugTeardownHook {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Some(<teardown_hook>)"
        } else {
            "None"
        })
    }
}

/// Hardware adapter metadata captured during `SharedD3d11::select_and_create` for diagnostics.
#[derive(Clone, Debug, Default)]
pub(crate) struct D3d11AdapterTelemetry {
    pub driver_version: String,
    pub dedicated_vram_mb: u64,
    pub shared_mem_mb: u64,
    pub vendor_id: u32,
    pub device_id: u32,
}

/// Process-local shared `ID3D11Device` + serialized `ID3D11DeviceContext` across open editor instances.
///
/// Lock order: `cache_io_lock` -> `state` (never reversed).
///
/// Field declaration order guarantees every COM smart pointer releases *before* `_dll_dxgi` and
/// `_dll_d3d11` call `FreeLibrary`.
#[derive(Debug)]
pub(crate) struct SharedD3d11 {
    /// Serializes DXBC disk cache read/merge/atomic-write outside `state` so concurrent threads
    /// cannot overwrite newer cache entries or collide on Windows rename (`ERROR_SHARING_VIOLATION`).
    cache_io_lock: Mutex<()>,
    pub core_warm: morf_hal_core::CoreWarm,
    pub state: Mutex<SharedState>,
    info_queue: Mutex<Option<ID3D11InfoQueue>>,
    debug: Option<ID3D11Debug>,
    device: Option<ID3D11Device>,
    factory2: Option<IDXGIFactory2>,
    factory1: Option<IDXGIFactory1>,
    pub validate_strict: bool,
    pub supports_clear_view: bool,
    pub tier_label: &'static str,
    pub adapter_name: String,
    pub adapter_telemetry: D3d11AdapterTelemetry,
    pub device_lost: AtomicBool,
    /// First non-zero `HRESULT` observed from `ID3D11Device::GetDeviceRemovedReason()`, captured
    /// before the failed device is dropped (`0` while healthy or when `S_OK` was returned).
    device_removed_reason: AtomicI32,
    teardown_hook: Mutex<DebugTeardownHook>,
    // Backing System32 DLLs MUST stay LAST so all COM objects above release before `FreeLibrary`.
    _dll_dxgi: OwnedHModule,
    _dll_d3d11: OwnedHModule,
}

static SHARED_SINGLETON: SharedDeviceRegistry<SharedD3d11, (bool, bool, Option<PathBuf>)> =
    SharedDeviceRegistry::new();
/// Serializes process-wide DXGI/D3D11 device creation, DXGI adapter probing, and debug-layer
/// teardown (`ReportLiveDeviceObjects` + `dxgidebug.dll::ReportLiveObjects` + `FreeLibrary`).
///
/// Lock order: `SHARED_SINGLETON` -> `DXGI_LIFECYCLE_LOCK`. `SharedD3d11::drop` acquires ONLY
/// `DXGI_LIFECYCLE_LOCK` (never `SHARED_SINGLETON`), and [`SharedDeviceRegistry`] defers dropping
/// retired device-lost `Arc`s until after releasing its internal locks.
static DXGI_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

/// RAII guard that flushes newly compiled DXBC cache entries on scope exit (including early `?`
/// error returns) so already-compiled shaders in a batch are persisted to disk.
pub(crate) struct CacheFlushGuard<'a>(&'a SharedD3d11);

impl Drop for CacheFlushGuard<'_> {
    fn drop(&mut self) {
        self.0.save_cache();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveCacheMode {
    /// Non-blocking per-frame/compile flush: skips if `cache_io_lock` is contended and honors
    /// `CacheSaveTracker::pending_generation()`.
    NonBlocking,
    /// Blocking teardown flush: waits for `cache_io_lock` and retries any unsaved generation via
    /// `CacheSaveTracker::pending_generation_force()`.
    BlockingForce,
}

impl SharedD3d11 {
    pub(crate) fn lock_state(&self) -> Result<MutexGuard<'_, SharedState>, FfiError> {
        self.state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))
    }

    /// Returns a scope guard that flushes any newly compiled DXBC cache entries when dropped.
    #[inline]
    pub(crate) fn defer_cache_flush(&self) -> CacheFlushGuard<'_> {
        CacheFlushGuard(self)
    }

    #[inline]
    pub(crate) fn device(&self) -> &ID3D11Device {
        self.device
            .as_ref()
            .expect("SharedD3d11::device alive until Drop")
    }

    #[inline]
    pub(crate) fn factory1(&self) -> &IDXGIFactory1 {
        self.factory1
            .as_ref()
            .expect("SharedD3d11::factory1 alive until Drop")
    }

    #[inline]
    pub(crate) fn factory2(&self) -> Option<&IDXGIFactory2> {
        self.factory2.as_ref()
    }

    /// Snapshots dirty DXBC cache entries under `self.state` and performs all filesystem I/O
    /// (`fs::read`, merge, atomic write/rename) strictly outside `self.state`, serialized by
    /// `self.cache_io_lock` (strict lock order: `cache_io_lock` -> `state`).
    ///
    /// Non-blocking on `self.cache_io_lock`: if another thread is already writing the cache file,
    /// returns immediately so sibling editors never stall on disk I/O during frame prep; pending
    /// entries remain dirty and flush on a later frame or teardown.
    pub(crate) fn save_cache(&self) {
        self.save_cache_with(SaveCacheMode::NonBlocking);
    }

    /// Blocking final cache flush used during [`SharedD3d11`] teardown, forcing one last attempt
    /// for any unsaved generation even if an earlier transient I/O error failed.
    pub(crate) fn save_cache_blocking(&self) {
        self.save_cache_with(SaveCacheMode::BlockingForce);
    }

    fn save_cache_with(&self, mode: SaveCacheMode) {
        let pending_of = |st: &SharedState| match mode {
            SaveCacheMode::NonBlocking => st.cache_tracker.pending_generation(),
            SaveCacheMode::BlockingForce => st.cache_tracker.pending_generation_force(),
        };
        // Fast-path check without contending on `cache_io_lock` when no new generation is pending.
        {
            let Ok(st) = self.state.lock() else {
                return;
            };
            if pending_of(&st).is_none() || st.cache_path.is_none() {
                return;
            }
        }
        let _io_guard = match mode {
            SaveCacheMode::NonBlocking => match self.cache_io_lock.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            },
            SaveCacheMode::BlockingForce => {
                self.cache_io_lock.lock().unwrap_or_else(|e| e.into_inner())
            }
        };
        let (path, mut merged, generation) = {
            let Ok(st) = self.state.lock() else {
                return;
            };
            let Some(pending_gen) = pending_of(&st) else {
                return;
            };
            let Some(path) = st.cache_path.clone() else {
                return;
            };
            (path, st.cache_entries.clone(), pending_gen)
        };
        // Every plugin shares this file: keep what sibling instances wrote since it was read.
        let on_disk = std::fs::read(&path)
            .ok()
            .and_then(|raw| decode_pipeline_cache(&raw))
            .unwrap_or_default();
        let mut added_from_disk = Vec::new();
        for entry in on_disk {
            if !merged.iter().any(|e| (e.0, e.1) == (entry.0, entry.1)) {
                added_from_disk.push(entry.clone());
                merged.push(entry);
            }
        }
        let wrote_ok =
            write_cache_atomic_if_changed(&path, &encode_pipeline_cache(&merged)).is_ok();
        if let Ok(mut st) = self.state.lock() {
            for entry in added_from_disk {
                if !st
                    .cache_entries
                    .iter()
                    .any(|e| (e.0, e.1) == (entry.0, entry.1))
                {
                    st.cache_entries.push(entry);
                }
            }
            st.cache_tracker.finish_attempt(generation, wrote_ok);
        }
    }

    #[cfg(feature = "scene3d")]
    pub(crate) fn load_d3dcompiler(&self) -> Result<Arc<D3dCompiler>, FfiError> {
        let mut st = self.lock_state()?;
        st.load_d3dcompiler()
    }

    fn compile_dxbc(
        &self,
        key: u64,
        src: &str,
        entry: &CStr,
        target: &CStr,
        flush: CacheFlush,
    ) -> Result<Vec<u8>, FfiError> {
        let compiler = {
            let mut st = self.lock_state()?;
            if let Some((_, _, hit)) = st
                .cache_entries
                .iter()
                .find(|&&(t, k, _)| t == CACHE_TAG_DXBC && k == key)
            {
                return Ok(hit.clone());
            }
            st.load_d3dcompiler()?
        };
        // Run CPU-only FXC compilation outside `SharedD3d11::state` so sibling instances are never
        // blocked from drawing while a custom shader compiles.
        let bytes = compiler.compile_sm5(src, c"morf_d3d11.hlsl", entry, target)?;
        {
            let mut st = self.lock_state()?;
            if let Some(e) = st
                .cache_entries
                .iter_mut()
                .find(|e| e.0 == CACHE_TAG_DXBC && e.1 == key)
            {
                e.2 = bytes.clone();
            } else {
                st.cache_entries.push((CACHE_TAG_DXBC, key, bytes.clone()));
            }
            st.cache_tracker.mark_dirty();
        }
        if flush == CacheFlush::Immediate {
            self.save_cache();
        }
        Ok(bytes)
    }

    pub(crate) fn create_compute_shader(
        &self,
        desc: &ComputePipelineDesc,
        flush: CacheFlush,
    ) -> Result<ID3D11ComputeShader, FfiError> {
        let owned_dxbc;
        let dxbc: &[u8] = if let Some(bytes) = desc.dxbc_cs50.as_deref() {
            bytes
        } else if let Some(hlsl) = desc.hlsl_cs50.as_deref() {
            let entry = CString::new(desc.entry_point.as_str())
                .map_err(|_| FfiError::Backend("invalid compute shader entry point"))?;
            let key = hash_u64(&[
                20u64,
                u64::from(desc.id.0),
                fnv1a_mix(0xcbf2_9ce4_8422_2325, desc.entry_point.as_bytes()),
                fnv1a_mix(0xcbf2_9ce4_8422_2325, hlsl.as_bytes()),
            ]);
            owned_dxbc = self.compile_dxbc(key, hlsl, &entry, c"cs_5_0", flush)?;
            &owned_dxbc
        } else {
            return Err(FfiError::Backend(
                "compute pipeline missing D3D11 cs_5_0 DXBC or HLSL payload",
            ));
        };
        let mut cs = None;
        // SAFETY: `ID3D11Device::CreateComputeShader` is thread-safe and `dxbc` is valid SM 5.0 bytecode.
        unsafe { self.device().CreateComputeShader(dxbc, None, Some(&mut cs)) }
            .map_err(|e| hr_err("ID3D11Device::CreateComputeShader", e))?;
        cs.ok_or(FfiError::Backend(
            "ID3D11Device::CreateComputeShader returned null",
        ))
    }

    pub(crate) fn custom_ps(
        &self,
        is_effect: bool,
        id: u64,
        hlsl: &str,
        flush: CacheFlush,
    ) -> Result<ID3D11PixelShader, FfiError> {
        use morf_hal_core::frame::{ShaderKey, lookup};
        let shader = if is_effect {
            ShaderKey::Effect(id)
        } else {
            ShaderKey::Fill(id)
        };
        let src_hash = fnv1a_mix(0xcbf2_9ce4_8422_2325, hlsl.as_bytes());
        {
            let st = self.lock_state()?;
            if let Some(ps) = lookup(&st.custom_ps, shader) {
                return Ok(ps);
            }
            if st.failed_custom_shaders.contains(is_effect, id, src_hash) {
                return Err(FfiError::Backend(
                    "custom D3D11 shader compilation failed (cached)",
                ));
            }
        }
        let (tag, entry) = if is_effect {
            (11u64, c"EffectPS")
        } else {
            (10u64, c"PSMain")
        };
        let key = hash_u64(&[tag, id, src_hash]);
        let compiled = self
            .compile_dxbc(key, hlsl, entry, c"ps_5_0", flush)
            .and_then(|dxbc| SharedState::create_ps(self.device(), &dxbc));
        let ps = match compiled {
            Ok(ps) => ps,
            Err(err) => {
                if crate::cache::shader_source_rejected(&err)
                    && !self.is_device_lost()
                    && let Ok(mut st) = self.state.lock()
                {
                    st.failed_custom_shaders.record(is_effect, id, src_hash);
                }
                return Err(err);
            }
        };
        let mut st = self.lock_state()?;
        if let Some(existing) = lookup(&st.custom_ps, shader) {
            return Ok(existing);
        }
        st.custom_ps.push((shader, ps.clone()));
        Ok(ps)
    }

    /// Time-independent passthrough pixel shader used when a custom effect shader fails
    /// `D3DCompile` (unlike built-in `PostPS`, this ignores `PostPush::a.z`, which carries
    /// custom-effect `time`).
    pub(crate) fn fallback_effect_pipe(
        &self,
        flush: CacheFlush,
    ) -> Result<D3d11Pipe<ID3D11DeviceContext>, FfiError> {
        const FALLBACK_EFFECT_PASSTHROUGH_HLSL: &str = "\
Texture2D<float4> src : register(t0);\n\
struct PostVsOut { float4 pos : SV_POSITION; };\n\
float4 EffectPS(PostVsOut input) : SV_TARGET { return src.Load(int3((int2)floor(input.pos.xy), 0)); }\n";
        let ps = {
            let existing = {
                let st = self.lock_state()?;
                st.fallback_effect_ps.clone()
            };
            if let Some(ps) = existing {
                ps
            } else {
                let src_hash = fnv1a_mix(
                    0xcbf2_9ce4_8422_2325,
                    FALLBACK_EFFECT_PASSTHROUGH_HLSL.as_bytes(),
                );
                let key = hash_u64(&[12u64, 0u64, src_hash]);
                let dxbc = self.compile_dxbc(
                    key,
                    FALLBACK_EFFECT_PASSTHROUGH_HLSL,
                    c"EffectPS",
                    c"ps_5_0",
                    flush,
                )?;
                let created = SharedState::create_ps(self.device(), &dxbc)?;
                let mut st = self.lock_state()?;
                st.fallback_effect_ps.get_or_insert(created).clone()
            }
        };
        let dev = self.device();
        let mut st = self.lock_state()?;
        let vs = st.builtin_vs(dev, BuiltinShader::PostVs)?;
        let blend = st.blend_state(dev, BlendKey::Mode(BlendMode::Opaque, false))?;
        Ok(D3d11Pipe { vs, ps, blend })
    }

    pub(crate) fn quad_pipe(
        &self,
        has_clip: bool,
        blend: BlendMode,
        uncovered: bool,
    ) -> Result<D3d11Pipe<ID3D11DeviceContext>, FfiError> {
        let mut st = self.lock_state()?;
        st.quad_pipe(self.device(), has_clip, blend, uncovered)
    }

    /// Creates every built-in shader and blend state, so the driver compiles them before a frame
    /// needs them. The lock is released between shaders.
    pub(crate) fn warm_core(&self) -> Result<(), FfiError> {
        let dev = self.device();
        for has_clip in [true, false] {
            for has_grad in [true, false] {
                self.lock_state()?
                    .stroke_pipe(dev, has_clip, has_grad, false)?;
            }
            self.quad_pipe(has_clip, BlendMode::SrcOver, false)?;
        }
        self.lock_state()?.stroke_pipe(dev, false, false, true)?;
        self.quad_pipe(false, BlendMode::Opaque, false)?;
        self.lock_state()?.post_pipes(dev)?;
        Ok(())
    }

    pub(crate) fn custom_pipe(
        &self,
        id: u64,
        hlsl: &str,
        blend: BlendMode,
        uncovered: bool,
        flush: CacheFlush,
    ) -> Result<D3d11Pipe<ID3D11DeviceContext>, FfiError> {
        let ps = self.custom_ps(false, id, hlsl, flush)?;
        let dev = self.device();
        let mut st = self.lock_state()?;
        let vs = st.builtin_vs(dev, BuiltinShader::QuadVs)?;
        let blend = st.blend_state(dev, BlendKey::Mode(blend, uncovered))?;
        Ok(D3d11Pipe { vs, ps, blend })
    }

    pub(crate) fn effect_pipe(
        &self,
        id: u64,
        hlsl: &str,
        flush: CacheFlush,
    ) -> Result<D3d11Pipe<ID3D11DeviceContext>, FfiError> {
        let ps = self.custom_ps(true, id, hlsl, flush)?;
        let dev = self.device();
        let mut st = self.lock_state()?;
        let vs = st.builtin_vs(dev, BuiltinShader::PostVs)?;
        let blend = st.blend_state(dev, BlendKey::Mode(BlendMode::Opaque, false))?;
        Ok(D3d11Pipe { vs, ps, blend })
    }

    pub(crate) fn acquire(filter: &AdapterFilter) -> Result<Arc<Self>, FfiError> {
        if filter.min_vram_bytes == u64::MAX {
            return Err(FfiError::NoHardwareAdapter(
                FallbackReason::InsufficientVram,
            ));
        }
        let force_warp = env_truthy("MORF_FORCE_WARP");
        let allow_warp = env_truthy("MORF_ALLOW_WARP") || env_truthy("MORF_ALLOW_SOFTWARE_GPU");
        let cache_probe = pipeline_cache_path();
        SHARED_SINGLETON.acquire_if(
            (force_warp, allow_warp, cache_probe),
            |arc| !arc.is_device_lost(),
            || {
                let _dxgi_guard = DXGI_LIFECYCLE_LOCK
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                Self::create(filter, force_warp, allow_warp)
            },
        )
    }

    pub(crate) fn set_teardown_hook(&self, hook: Option<Arc<dyn morf_hal_core::HalStageHook>>) {
        let mut slot = self.teardown_hook.lock().unwrap_or_else(|e| e.into_inner());
        *slot = DebugTeardownHook(hook);
    }

    /// Queries and latches `ID3D11Device::GetDeviceRemovedReason()` before the failed device is
    /// discarded, returning the raw `HRESULT` (`0` / `S_OK` if none reported).
    pub(crate) fn capture_device_removed_reason(&self) -> i32 {
        let cached = self.device_removed_reason.load(Ordering::Acquire);
        if cached != 0 {
            return cached;
        }
        let Some(dev) = self.device.as_ref() else {
            return 0;
        };
        // SAFETY: `GetDeviceRemovedReason` is thread-safe on a live `ID3D11Device`.
        match unsafe { dev.GetDeviceRemovedReason() } {
            Ok(()) => 0,
            Err(err) => {
                let code = err.code().0;
                self.device_lost.store(true, Ordering::Relaxed);
                let _ = self.device_removed_reason.compare_exchange(
                    0,
                    code,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                self.device_removed_reason.load(Ordering::Acquire)
            }
        }
    }

    pub(crate) fn is_device_lost(&self) -> bool {
        if self.device_lost.load(Ordering::Relaxed) {
            return true;
        }
        let Some(dev) = self.device.as_ref() else {
            return true;
        };
        // SAFETY: `GetDeviceRemovedReason` is thread-safe on a live `ID3D11Device`.
        if let Err(err) = unsafe { dev.GetDeviceRemovedReason() } {
            let code = err.code().0;
            let _ = self.device_removed_reason.compare_exchange(
                0,
                code,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            self.device_lost.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Drains `ID3D11InfoQueue`; returns `Err` on Error/Corruption when `MORF_D3D_VALIDATE=1`.
    pub(crate) fn drain_debug_messages(&self) -> Result<(), FfiError> {
        // Serialize the entire `GetNumStoredMessages -> GetMessage -> ClearStoredMessages`
        // sequence so concurrent threads sharing `SharedD3d11` cannot corrupt `d3d11sdklayers.dll`.
        let iq_guard = self.info_queue.lock().unwrap_or_else(|e| e.into_inner());
        let Some(iq) = iq_guard.as_ref() else {
            return Ok(());
        };
        // SAFETY: `iq` is a live `ID3D11InfoQueue`.
        let count = unsafe { iq.GetNumStoredMessages() };
        if count == 0 {
            return Ok(());
        }
        let (mut saw_err, mut buf) = (false, Vec::new());
        for i in 0..count.min(256) {
            let mut len = 0usize;
            // SAFETY: two-step `ID3D11InfoQueue::GetMessage` query per MSDN.
            if unsafe { iq.GetMessage(i, None, &mut len) }.is_err()
                || len < core::mem::size_of::<D3D11_MESSAGE>()
            {
                continue;
            }
            buf.resize(len, 0);
            // SAFETY: `buf` has at least `len` writable bytes.
            if unsafe { iq.GetMessage(i, Some(buf.as_mut_ptr().cast()), &mut len) }.is_err() {
                continue;
            }
            // SAFETY: `D3D11_MESSAGE` was written at `buf[0..]`.
            let msg = unsafe { core::ptr::read_unaligned(buf.as_ptr().cast::<D3D11_MESSAGE>()) };
            if msg.Severity.0 <= 2 {
                let text = if !msg.pDescription.is_null() && msg.DescriptionByteLength > 0 {
                    // SAFETY: `pDescription` points into `buf` for `DescriptionByteLength` bytes.
                    let s = unsafe {
                        core::slice::from_raw_parts(msg.pDescription, msg.DescriptionByteLength)
                    };
                    String::from_utf8_lossy(s)
                        .trim_end_matches('\0')
                        .to_string()
                } else {
                    String::new()
                };
                eprintln!(
                    "[morf-hal-d3d11][InfoQueue sev={} id={}] {text}",
                    msg.Severity.0, msg.ID.0
                );
            }
            if msg.Severity.0 <= 1 {
                saw_err = true;
            }
        }
        // SAFETY: `iq` is a live `ID3D11InfoQueue`.
        unsafe { iq.ClearStoredMessages() };
        if saw_err && self.validate_strict {
            Err(FfiError::Backend(
                "D3D11 Debug Layer reported validation error",
            ))
        } else {
            Ok(())
        }
    }

    /// Lightweight DXGI adapter fingerprint probe using `CreateDXGIFactory1` +
    /// `IDXGIFactory6::EnumAdapterByGpuPreference` (falling back to `EnumAdapters1`) + `GetDesc1`.
    /// Populates real `VendorId`, `DeviceId`, and UMD driver version without creating a D3D11 device,
    /// honoring `MORF_FORCE_WARP`, `MORF_ALLOW_WARP`, and `MORF_ALLOW_SOFTWARE_GPU` identically to
    /// `SharedD3d11::select_and_create`.
    #[must_use]
    pub(crate) fn probe_d3d11_driver_fingerprint() -> morf_hal_core::resilience::AdapterProbeInfo {
        use morf_hal_core::resilience::AdapterProbeInfo;
        let force_warp = env_truthy("MORF_FORCE_WARP");
        if force_warp {
            return warp_probe_info();
        }
        let allow_warp = env_truthy("MORF_ALLOW_WARP") || env_truthy("MORF_ALLOW_SOFTWARE_GPU");
        let _dxgi_guard = DXGI_LIFECYCLE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(dll_dxgi) = OwnedHModule::load_system("dxgi.dll") else {
            return if allow_warp {
                warp_probe_info()
            } else {
                AdapterProbeInfo::no_hardware("d3d11")
            };
        };
        let Some(p_fac) = dll_dxgi.get_proc(c"CreateDXGIFactory1") else {
            return if allow_warp {
                warp_probe_info()
            } else {
                AdapterProbeInfo::no_hardware("d3d11")
            };
        };
        // SAFETY: signature matches `dxgi.h::CreateDXGIFactory1`.
        let create_fac: PfnCreateFactory1 = unsafe { core::mem::transmute(p_fac) };
        let mut fac_raw = null_mut();
        // SAFETY: stack out-pointer for `IDXGIFactory1`.
        if unsafe { create_fac(&IDXGIFactory1::IID, &mut fac_raw) }.is_err() || fac_raw.is_null() {
            return if allow_warp {
                warp_probe_info()
            } else {
                AdapterProbeInfo::no_hardware("d3d11")
            };
        }
        // SAFETY: `fac_raw` is an owning `IDXGIFactory1` (+1 refcount) dropped before `dll_dxgi`.
        let factory1 = unsafe { IDXGIFactory1::from_raw(fac_raw) };
        let (mut infos, mut versions) = (Vec::new(), Vec::new());
        let (enumerated, order) =
            Self::enumerate_dxgi_adapters(&factory1, AdapterFilter::default().prefer_discrete);
        for (ad, d) in enumerated {
            // SAFETY: queries UMD driver version from DXGI adapter.
            let umd_ver = unsafe { ad.CheckInterfaceSupport(&IDXGIDevice::IID) }.unwrap_or(0);
            infos.push(dxgi_adapter_info(
                &d.Description,
                (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0,
                d.VendorId,
                d.DeviceId,
                d.DedicatedVideoMemory as u64,
                d.SharedSystemMemory as u64,
            ));
            versions.push(format_umd_driver_version(umd_ver));
        }
        select_d3d11_probe_fingerprint_ordered(&infos, &versions, order, false, allow_warp)
    }

    /// Enumerates DXGI adapters via `IDXGIFactory6::EnumAdapterByGpuPreference` (honoring hybrid
    /// Optimus / switchable graphics policy) when available, falling back to `EnumAdapters1`, and
    /// deduplicating repeated LUIDs and headless dual-WARP entries.
    fn enumerate_dxgi_adapters(
        factory1: &IDXGIFactory1,
        prefer_discrete: bool,
    ) -> (Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)>, DxgiAdapterOrder) {
        let mut raw_adapters = Vec::new();
        let mut order = DxgiAdapterOrder::LegacyEnumAdapters1;
        if let Ok(factory6) = factory1.cast::<IDXGIFactory6>() {
            let pref = match select_dxgi_gpu_preference(prefer_discrete) {
                DxgiGpuPreference::MinimumPower => DXGI_GPU_PREFERENCE_MINIMUM_POWER,
                DxgiGpuPreference::HighPerformance => DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            };
            for idx in 0..16u32 {
                // SAFETY: `factory6` is a live `IDXGIFactory6` queried from `factory1`.
                let Ok(ad) =
                    (unsafe { factory6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(idx, pref) })
                else {
                    break;
                };
                // SAFETY: `ad` is a live `IDXGIAdapter1`.
                let Ok(desc) = (unsafe { ad.GetDesc1() }) else {
                    continue;
                };
                raw_adapters.push((ad, desc));
            }
            if !raw_adapters.is_empty() {
                order = DxgiAdapterOrder::OsGpuPreference;
            }
        }
        if raw_adapters.is_empty() {
            for idx in 0..16u32 {
                // SAFETY: `factory1` is a live `IDXGIFactory1`.
                let Ok(ad) = (unsafe { factory1.EnumAdapters1(idx) }) else {
                    break;
                };
                // SAFETY: `ad` is a live `IDXGIAdapter1`.
                let Ok(desc) = (unsafe { ad.GetDesc1() }) else {
                    continue;
                };
                raw_adapters.push((ad, desc));
            }
        }
        let identities: Vec<DxgiAdapterIdentity> = raw_adapters
            .iter()
            .map(|(_, d)| DxgiAdapterIdentity {
                luid_high: d.AdapterLuid.HighPart,
                luid_low: d.AdapterLuid.LowPart,
                vendor_id: d.VendorId,
                device_id: d.DeviceId,
                is_software: (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0,
            })
            .collect();
        let keep = dedup_dxgi_adapter_indices(&identities);
        let mut out = Vec::with_capacity(keep.len());
        let mut keep_iter = keep.into_iter().peekable();
        for (idx, item) in raw_adapters.into_iter().enumerate() {
            if keep_iter.peek() == Some(&idx) {
                keep_iter.next();
                out.push(item);
            }
        }
        (out, order)
    }

    fn create(
        filter: &AdapterFilter,
        force_warp: bool,
        allow_warp: bool,
    ) -> Result<Self, FfiError> {
        // Locals drop in reverse order: declaring DLL handles first guarantees any early `?`
        // error return drops every COM smart pointer *before* `FreeLibrary` runs.
        let dll_d3d11 = OwnedHModule::load_system("d3d11.dll")
            .ok_or(FfiError::Backend("d3d11.dll missing from System32"))?;
        let dll_dxgi = OwnedHModule::load_system("dxgi.dll")
            .ok_or(FfiError::Backend("dxgi.dll missing from System32"))?;
        let p_fac = dll_dxgi
            .get_proc(c"CreateDXGIFactory1")
            .ok_or(FfiError::Backend("CreateDXGIFactory1 missing in dxgi.dll"))?;
        let p_dev = dll_d3d11
            .get_proc(c"D3D11CreateDevice")
            .ok_or(FfiError::Backend("D3D11CreateDevice missing in d3d11.dll"))?;
        // SAFETY: signatures match `dxgi.h::CreateDXGIFactory1` and `d3d11.h::D3D11CreateDevice`.
        let (create_fac, create_dev) = unsafe {
            (
                core::mem::transmute::<RawProc, PfnCreateFactory1>(p_fac),
                core::mem::transmute::<RawProc, PfnD3d11CreateDevice>(p_dev),
            )
        };
        let mut fac_raw = null_mut();
        // SAFETY: stack out-pointer for `IDXGIFactory1`.
        hr("CreateDXGIFactory1", unsafe {
            create_fac(&IDXGIFactory1::IID, &mut fac_raw)
        })?;
        if fac_raw.is_null() {
            return Err(FfiError::Backend("CreateDXGIFactory1 returned null"));
        }
        // SAFETY: `fac_raw` is a newly created owning `IDXGIFactory1` (+1 refcount).
        let factory1 = unsafe { IDXGIFactory1::from_raw(fac_raw) };
        let factory2: Option<IDXGIFactory2> = factory1.cast().ok();
        let validate_strict = env_truthy("MORF_D3D_VALIDATE");
        let want_debug = validate_strict || env_truthy("MORF_D3D_DEBUG") || cfg!(debug_assertions);
        let fl = [D3D_FEATURE_LEVEL_11_0];

        let try_create = |adapter: Option<&IDXGIAdapter1>,
                          driver_ty: D3D_DRIVER_TYPE|
         -> Result<(ID3D11Device, ID3D11DeviceContext), HRESULT> {
            let adapter_raw = adapter.map_or(null_mut(), Interface::as_raw);
            let call_create = |flags: D3D11_CREATE_DEVICE_FLAG| {
                let (mut dev_raw, mut dc_raw, mut got_fl) =
                    (null_mut(), null_mut(), D3D_FEATURE_LEVEL::default());
                // SAFETY: invokes `D3D11CreateDevice` loaded from System32 `d3d11.dll`.
                let code = unsafe {
                    create_dev(
                        adapter_raw,
                        driver_ty,
                        HMODULE::default(),
                        flags,
                        fl.as_ptr(),
                        1,
                        D3D11_SDK_VERSION,
                        &mut dev_raw,
                        &mut got_fl,
                        &mut dc_raw,
                    )
                };
                // SAFETY: non-null `dev_raw` from `D3D11CreateDevice` is an owning `ID3D11Device` (+1 ref).
                let dev = (!dev_raw.is_null()).then(|| unsafe { ID3D11Device::from_raw(dev_raw) });
                // SAFETY: non-null `dc_raw` from `D3D11CreateDevice` is an owning `ID3D11DeviceContext` (+1 ref).
                let dc =
                    (!dc_raw.is_null()).then(|| unsafe { ID3D11DeviceContext::from_raw(dc_raw) });
                (code, dev, dc)
            };
            if want_debug {
                let (code, dev, dc) =
                    call_create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_DEBUG);
                if code.is_ok()
                    && let (Some(d), Some(c)) = (dev, dc)
                {
                    return Ok((d, c));
                }
                if code == DXGI_ERROR_SDK_COMPONENT_MISSING && validate_strict {
                    eprintln!(
                        "[morf-hal-d3d11] D3D11 SDK Debug Layer unavailable (DXGI_ERROR_SDK_COMPONENT_MISSING); falling back without debug"
                    );
                } else if validate_strict {
                    return Err(code);
                }
            }
            let (code, dev, dc) = call_create(D3D11_CREATE_DEVICE_BGRA_SUPPORT);
            if code.is_ok()
                && let (Some(d), Some(c)) = (dev, dc)
            {
                Ok((d, c))
            } else {
                Err(code)
            }
        };

        let (device, dc, tier_label, adapter_name, adapter_telemetry) =
            Self::select_and_create(&factory1, filter, force_warp, allow_warp, &try_create)?;
        // Enable D3D11 immediate-context multithread protection so `IDXGISwapChain::Present`
        // (invoked after unlocking `SharedState` to prevent Win32 re-entrant lock deadlocks)
        // stays sound across multiple plugin instances / threads sharing this device.
        if let Ok(mt) = dc
            .cast::<ID3D10Multithread>()
            .or_else(|_| device.cast::<ID3D10Multithread>())
        {
            // SAFETY: `mt` is a live `ID3D10Multithread` bound to `dc`/`device`.
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        let debug: Option<ID3D11Debug> = want_debug.then(|| device.cast().ok()).flatten();
        let info_queue: Option<ID3D11InfoQueue> = want_debug.then(|| device.cast().ok()).flatten();
        let mut d3d11_opts = D3D11_FEATURE_DATA_D3D11_OPTIONS::default();
        // SAFETY: `device` is a live `ID3D11Device` and `d3d11_opts` matches `D3D11_FEATURE_D3D11_OPTIONS`.
        let supports_clear_view = unsafe {
            device.CheckFeatureSupport(
                D3D11_FEATURE_D3D11_OPTIONS,
                core::ptr::from_mut(&mut d3d11_opts).cast(),
                size_of::<D3D11_FEATURE_DATA_D3D11_OPTIONS>() as u32,
            )
        }
        .is_ok()
            && d3d11_opts.ClearView.as_bool();
        let state = Self::init_shared_state(&device, dc)?;
        Ok(Self {
            cache_io_lock: Mutex::new(()),
            core_warm: morf_hal_core::CoreWarm::new(),
            state: Mutex::new(state),
            info_queue: Mutex::new(info_queue),
            debug,
            device: Some(device),
            factory2,
            factory1: Some(factory1),
            validate_strict,
            supports_clear_view,
            tier_label,
            adapter_name,
            adapter_telemetry,
            device_lost: AtomicBool::new(false),
            device_removed_reason: AtomicI32::new(0),
            teardown_hook: Mutex::new(DebugTeardownHook::default()),
            _dll_dxgi: dll_dxgi,
            _dll_d3d11: dll_d3d11,
        })
    }

    fn select_and_create<
        F: Fn(
            Option<&IDXGIAdapter1>,
            D3D_DRIVER_TYPE,
        ) -> Result<(ID3D11Device, ID3D11DeviceContext), HRESULT>,
    >(
        factory1: &IDXGIFactory1,
        filter: &AdapterFilter,
        force_warp: bool,
        allow_warp: bool,
        try_create: &F,
    ) -> Result<
        (
            ID3D11Device,
            ID3D11DeviceContext,
            &'static str,
            String,
            D3d11AdapterTelemetry,
        ),
        FfiError,
    > {
        let mut try_warp = force_warp;
        if !force_warp {
            let (mut adapters, mut infos, mut telems) = (Vec::new(), Vec::new(), Vec::new());
            let (enumerated, order) =
                Self::enumerate_dxgi_adapters(factory1, filter.prefer_discrete);
            for (ad, d) in enumerated {
                // SAFETY: queries the UMD driver version for diagnostics.
                let umd_ver = unsafe { ad.CheckInterfaceSupport(&IDXGIDevice::IID) }.unwrap_or(0);
                infos.push(dxgi_adapter_info(
                    &d.Description,
                    (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0,
                    d.VendorId,
                    d.DeviceId,
                    d.DedicatedVideoMemory as u64,
                    d.SharedSystemMemory as u64,
                ));
                telems.push(D3d11AdapterTelemetry {
                    driver_version: format_umd_driver_version(umd_ver),
                    dedicated_vram_mb: (d.DedicatedVideoMemory as u64) / (1024 * 1024),
                    shared_mem_mb: (d.SharedSystemMemory as u64) / (1024 * 1024),
                    vendor_id: d.VendorId,
                    device_id: d.DeviceId,
                });
                adapters.push(ad);
            }
            match plan_d3d11_adapters_ordered(&infos, filter, order, force_warp, allow_warp) {
                D3d11AdapterPlan::Hardware {
                    ranked_indices,
                    allow_warp_fallback,
                } => {
                    for i in ranked_indices {
                        let label = if infos[i].device_type == DeviceType::DiscreteGpu {
                            "Direct3D 11 (Discrete GPU)"
                        } else {
                            "Direct3D 11 (Integrated GPU)"
                        };
                        let name = infos[i].name.clone();
                        let telem = telems[i].clone();
                        if let Ok((dev, dc)) =
                            try_create(Some(&adapters[i]), D3D_DRIVER_TYPE_UNKNOWN)
                        {
                            return Ok((dev, dc, label, name, telem));
                        }
                    }
                    if !allow_warp_fallback {
                        let reason = if infos.iter().any(AdapterFilter::is_software_adapter) {
                            FallbackReason::OnlySoftwareAdapters
                        } else {
                            FallbackReason::NoAdaptersFound
                        };
                        return Err(FfiError::NoHardwareAdapter(reason));
                    }
                    try_warp = true;
                }
                D3d11AdapterPlan::Warp => {
                    try_warp = true;
                }
                D3d11AdapterPlan::FallbackToCpu(reason) => {
                    return Err(FfiError::NoHardwareAdapter(reason));
                }
            }
        }
        debug_assert!(try_warp);
        // Opted-in `D3D_DRIVER_TYPE_WARP` FL 11_0 path (`MORF_FORCE_WARP` / `MORF_ALLOW_WARP` / `MORF_ALLOW_SOFTWARE_GPU`).
        match try_create(None, D3D_DRIVER_TYPE_WARP) {
            Ok((dev, dc)) => Ok((
                dev,
                dc,
                "Direct3D 11 (WARP)",
                String::from("Microsoft Basic Render Driver (WARP)"),
                D3d11AdapterTelemetry {
                    driver_version: String::from("WARP"),
                    dedicated_vram_mb: 0,
                    shared_mem_mb: 0,
                    vendor_id: 0x1414,
                    device_id: 0x008c,
                },
            )),
            Err(code) => {
                hr("D3D11CreateDevice(WARP)", code)?;
                Err(FfiError::Backend("D3D11CreateDevice(WARP) failed"))
            }
        }
    }

    fn init_shared_state(
        device: &ID3D11Device,
        dc: ID3D11DeviceContext,
    ) -> Result<SharedState, FfiError> {
        let mut cbs_vec = Vec::with_capacity(CB_RING_LEN);
        for _ in 0..CB_RING_LEN {
            cbs_vec.push(create_dynamic_cb(device)?);
        }
        let cbs: [ID3D11Buffer; CB_RING_LEN] = cbs_vec
            .try_into()
            .map_err(|_| FfiError::Backend("CB ring length mismatch"))?;

        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            FrontCounterClockwise: BOOL(0),
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: BOOL(1),
            ScissorEnable: BOOL(1),
            MultisampleEnable: BOOL(0),
            AntialiasedLineEnable: BOOL(0),
        };
        let mut rasterizer = None;
        // SAFETY: `device` is a live `ID3D11Device` and `rast_desc` is valid.
        unsafe { device.CreateRasterizerState(&rast_desc, Some(&mut rasterizer)) }
            .map_err(|e| hr_err("CreateRasterizerState", e))?;
        let rasterizer =
            rasterizer.ok_or(FfiError::Backend("CreateRasterizerState returned null"))?;

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };
        let mut sampler = None;
        // SAFETY: `device` is a live `ID3D11Device` and `samp_desc` is valid.
        unsafe { device.CreateSamplerState(&samp_desc, Some(&mut sampler)) }
            .map_err(|e| hr_err("CreateSamplerState", e))?;
        let sampler = sampler.ok_or(FfiError::Backend("CreateSamplerState returned null"))?;

        let dummy_tex = create_tex2d(
            device,
            1,
            1,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
            0,
        )?;
        let dummy_srv = create_tex_srv(device, &dummy_tex, DXGI_FORMAT_R16G16B16A16_FLOAT)?;

        let cache_path = pipeline_cache_path();
        let (cache_entries, cache_loaded_bytes) = cache_path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|raw| decode_pipeline_cache(&raw).map(|e| (e, raw.len())))
            .unwrap_or_else(|| (Vec::new(), 0));

        Ok(SharedState {
            dc: Some(dc),
            cb_ring: Some(D3d11CbRing {
                bufs: cbs,
                cursor: 0,
            }),
            rasterizer: Some(rasterizer),
            sampler: Some(sampler),
            dummy_srv: Some(dummy_srv),
            dummy_tex: Some(dummy_tex),
            dcomp_dev: None,
            builtins: [const { None }; 10],
            custom_ps: Vec::new(),
            fallback_effect_ps: None,
            failed_custom_shaders: FailedShaderCache::new(),
            blend_states: Vec::new(),
            cache_path,
            cache_entries,
            cache_loaded_bytes,
            cache_tracker: CacheSaveTracker::new(),
            _dll_dcomp: None,
            compiler: None,
        })
    }
}

impl Drop for SharedD3d11 {
    fn drop(&mut self) {
        let total_start = Instant::now();
        let hook = core::mem::take(
            self.teardown_hook
                .get_mut()
                .unwrap_or_else(|e| e.into_inner()),
        );
        let cache_start = Instant::now();
        self.save_cache_blocking();
        let cache_persist_ms = crate::elapsed_ms_u64(cache_start.elapsed());
        let lost = self.device_lost.load(Ordering::Relaxed);
        let had_debug = self.debug.is_some();
        let (clear_flush_ms, child_release_ms) = self
            .state
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .shutdown_com(crate::flush_for_report(self.debug.as_ref()), lost);
        let _ = self.drain_debug_messages();
        // Hold `DXGI_LIFECYCLE_LOCK` across `ReportLiveDeviceObjects`, final COM release, and
        // `report_dxgi_live_objects_locked` so teardown never races a concurrent
        // `D3D11CreateDevice`, `CreateDXGIFactory1`, or sibling `dxgidebug.dll` call.
        let lock_start = Instant::now();
        let dxgi_guard = DXGI_LIFECYCLE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dxgi_lock_ms = crate::elapsed_ms_u64(lock_start.elapsed());
        let com_start = Instant::now();
        if let Some(dbg) = self.debug.as_ref() {
            // SAFETY: all child objects released and immediate context flushed above.
            let _ = unsafe {
                dbg.ReportLiveDeviceObjects(D3D11_RLDO_DETAIL | D3D11_RLDO_IGNORE_INTERNAL)
            };
        }
        // Explicitly release D3D11/DXGI COM interfaces before `report_dxgi_live_objects_locked` and
        // before `_dll_dxgi` / `_dll_d3d11` drop at the end of struct teardown.
        *self.info_queue.get_mut().unwrap_or_else(|e| e.into_inner()) = None;
        self.debug = None;
        self.device = None;
        self.factory2 = None;
        self.factory1 = None;
        if had_debug {
            report_dxgi_live_objects_locked(&dxgi_guard);
        }
        let com_release_ms = crate::elapsed_ms_u64(com_start.elapsed());
        drop(dxgi_guard);
        let total_ms = crate::elapsed_ms_u64(total_start.elapsed());
        if let Some(h) = hook.0.as_deref() {
            let detail = format!(
                "total_ms={total_ms} cache_persist_ms={cache_persist_ms} clear_flush_ms={clear_flush_ms} child_release_ms={child_release_ms} dxgi_lock_ms={dxgi_lock_ms} com_release_ms={com_release_ms} device_lost={lost} debug={had_debug}"
            );
            morf_hal_core::record_hal_teardown(Some(h), "d3d11.shared_teardown", total_ms, &detail);
        }
    }
}

fn report_dxgi_live_objects_locked(_dxgi_guard: &MutexGuard<'_, ()>) {
    let Some(dll) = OwnedHModule::load_system("dxgidebug.dll") else {
        return;
    };
    if let Some(p) = dll.get_proc(c"DXGIGetDebugInterface") {
        // SAFETY: matches `dxgidebug.h::DXGIGetDebugInterface`.
        let get_dbg = unsafe { core::mem::transmute::<RawProc, PfnDxgiGetDebugInterface>(p) };
        let mut raw = null_mut();
        // SAFETY: queries `IDXGIDebug` and reports live DXGI objects before `dll` unloads.
        if unsafe { get_dbg(&IDXGIDebug::IID, &mut raw) }.is_ok() && !raw.is_null() {
            // SAFETY: `raw` is a newly acquired owning `IDXGIDebug` (+1 refcount).
            let dxgi_dbg = unsafe { IDXGIDebug::from_raw(raw) };
            // SAFETY: all D3D11/DXGI COM objects have been released prior to this call.
            let _ = unsafe {
                dxgi_dbg.ReportLiveObjects(
                    DXGI_DEBUG_ALL,
                    DXGI_DEBUG_RLO_DETAIL | DXGI_DEBUG_RLO_IGNORE_INTERNAL,
                )
            };
            // Explicitly release `IDXGIDebug` before `dll` drops and calls `FreeLibrary`.
            drop(dxgi_dbg);
        }
    }
    drop(dll);
}

/// Bitwise helper for combining `D3D11_BIND_FLAG` values into `u32` `BindFlags`.
#[inline]
pub(crate) const fn bind_flags(a: D3D11_BIND_FLAG, b: D3D11_BIND_FLAG) -> u32 {
    (a.0 | b.0) as u32
}
