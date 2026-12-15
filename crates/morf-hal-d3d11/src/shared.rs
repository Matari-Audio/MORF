//! Shared per-DLL `ID3D11Device`, serialized `ID3D11DeviceContext`, SM 5.0 shader/DXBC cache,
//! DirectComposition factory, and D3D11/DXGI Debug Layer diagnostics.

#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]

use core::ffi::{CStr, c_char, c_void};
use core::ptr::{null, null_mut};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use morf_hal_core::atlas::AtlasFormat;
use morf_hal_core::compute::ComputePipelineDesc;
use morf_hal_core::ffi::FfiError;
use morf_hal_core::{
    AdapterFilter, AdapterInfo, BlendMode, DeviceType, FallbackReason, HardwareSelection,
};

use crate::abi::*;
use crate::cache::*;
use crate::executor::{D3d11CbRing, D3d11Pipe};
use crate::{BuiltinShader, POST_HLSL_SRC, QUAD_HLSL_SRC, STROKE_HLSL_SRC, precompiled_dxbc};

const CACHE_TAG_DXBC: u8 = 1;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

type PfnCreateFactory1 = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> HRESULT;
type PfnD3d11CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *mut c_void,
    u32,
    *const u32,
    u32,
    u32,
    *mut *mut c_void,
    *mut u32,
    *mut *mut c_void,
) -> HRESULT;
type PfnD3dCompile = unsafe extern "system" fn(
    *const u8,
    usize,
    *const c_char,
    *const D3D_SHADER_MACRO,
    *const c_void,
    *const c_char,
    *const c_char,
    u32,
    u32,
    *mut *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type PfnDCompCreateDevice =
    unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT;
type PfnDxgiGetDebugInterface = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> HRESULT;

#[repr(C)]
struct ComObj {
    vtbl: *const *const c_void,
}

/// Extracts COM vtable slot `slot` as function pointer `F`.
/// # Safety
/// `obj` must be a live COM pointer and `slot` must match its vtable signature `F`.
pub(crate) unsafe fn com_fn<F: Copy>(obj: *mut c_void, slot: usize) -> F {
    // SAFETY: caller upholds live COM object and exact slot signature.
    unsafe { core::mem::transmute_copy(&*(*obj.cast::<ComObj>()).vtbl.add(slot)) }
}

pub(crate) fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        // SAFETY: `IUnknown::Release` is always vtable slot 2.
        unsafe {
            (com_fn::<unsafe extern "system" fn(*mut c_void) -> u32>(obj, SLOT_IUNKNOWN_RELEASE))(
                obj,
            );
        }
    }
}

pub(crate) fn com_qi(obj: *mut c_void, iid: &Guid) -> Result<*mut c_void, HRESULT> {
    let mut out = null_mut();
    // SAFETY: `IUnknown::QueryInterface` is always vtable slot 0.
    let code = unsafe {
        (com_fn::<unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT>(
            obj,
            SLOT_IUNKNOWN_QI,
        ))(obj, iid, &mut out)
    };
    if code >= 0 && !out.is_null() {
        Ok(out)
    } else {
        Err(code)
    }
}

pub(crate) fn hr(call: &'static str, code: HRESULT) -> Result<(), FfiError> {
    if code >= 0 {
        Ok(())
    } else {
        eprintln!(
            "[morf-hal-d3d11] {call} failed: HRESULT=0x{:08X}",
            code as u32
        );
        Err(FfiError::Backend(call))
    }
}

fn free_dll(h: *mut c_void) {
    if !h.is_null() {
        // SAFETY: `h` came from `LoadLibraryExW` and is freed once after its COM objects are released.
        unsafe { FreeLibrary(h) };
    }
}

pub(crate) fn load_system_dll(name: &str) -> *mut c_void {
    let wide: Vec<u16> = name.encode_utf16().chain(core::iter::once(0)).collect();
    // SAFETY: loads a Windows system DLL strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`).
    unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

fn env_truthy(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}

fn blob_bytes(blob: *mut c_void) -> Vec<u8> {
    if blob.is_null() {
        return Vec::new();
    }
    // SAFETY: `ID3DBlob::GetBufferPointer` = slot 3, `GetBufferSize` = slot 4.
    let (ptr, len) = unsafe {
        let p = com_fn::<unsafe extern "system" fn(*mut c_void) -> *const u8>(blob, SLOT_BLOB_PTR)(
            blob,
        );
        let s =
            com_fn::<unsafe extern "system" fn(*mut c_void) -> usize>(blob, SLOT_BLOB_SIZE)(blob);
        (p, s)
    };
    if ptr.is_null() || len == 0 {
        return Vec::new();
    }
    // SAFETY: `ID3DBlob` owns `len` readable bytes at `ptr`.
    unsafe { core::slice::from_raw_parts(ptr, len) }.to_vec()
}

pub(crate) fn atlas_dxgi(f: AtlasFormat) -> u32 {
    match f {
        AtlasFormat::R8Unorm => DXGI_FORMAT_R8_UNORM,
        AtlasFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        AtlasFormat::R32Float => DXGI_FORMAT_R32_FLOAT,
        AtlasFormat::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
        AtlasFormat::Rgba32Float => DXGI_FORMAT_R32G32B32A32_FLOAT,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TexRtvSrv {
    pub tex: *mut c_void,
    pub rtv: *mut c_void,
    pub srv: *mut c_void,
}

impl TexRtvSrv {
    pub(crate) fn release(&mut self) {
        com_release(self.srv);
        com_release(self.rtv);
        com_release(self.tex);
        *self = Self::default();
    }
}

pub(crate) fn create_tex2d(
    device: *mut c_void,
    w: u32,
    h: u32,
    fmt: u32,
    usage: u32,
    bind: u32,
    cpu: u32,
) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleCount: 1,
        SampleQuality: 0,
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut tex = null_mut();
    // SAFETY: `ID3D11Device::CreateTexture2D` = slot 5 on live `device`.
    hr("ID3D11Device::CreateTexture2D", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *const D3D11_TEXTURE2D_DESC,
                *const D3D11_SUBRESOURCE_DATA,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_TEX2D)(device, &desc, null(), &mut tex)
    })?;
    Ok(tex)
}

pub(crate) fn create_tex_srv(
    device: *mut c_void,
    tex: *mut c_void,
    fmt: u32,
) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
        Data: [0, 1, 0, 0],
    };
    let mut srv = null_mut();
    // SAFETY: `ID3D11Device::CreateShaderResourceView` = slot 7 on live `device` and `tex`.
    hr("ID3D11Device::CreateShaderResourceView(tex)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const D3D11_SHADER_RESOURCE_VIEW_DESC,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_SRV)(device, tex, &desc, &mut srv)
    })?;
    Ok(srv)
}

pub(crate) fn create_tex_rtv(
    device: *mut c_void,
    tex: *mut c_void,
    fmt: u32,
) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_RENDER_TARGET_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
        Data: [0, 0, 0],
    };
    let mut rtv = null_mut();
    // SAFETY: `ID3D11Device::CreateRenderTargetView` = slot 9 on live `device` and `tex`.
    hr("ID3D11Device::CreateRenderTargetView", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const D3D11_RENDER_TARGET_VIEW_DESC,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_RTV)(device, tex, &desc, &mut rtv)
    })?;
    Ok(rtv)
}

pub(crate) fn create_tex_uav(
    device: *mut c_void,
    tex: *mut c_void,
    fmt: u32,
) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
        Data: [0, 0, 0],
    };
    let mut uav = null_mut();
    // SAFETY: `ID3D11Device::CreateUnorderedAccessView` = slot 8 on live `device` and `tex`.
    hr("ID3D11Device::CreateUnorderedAccessView(tex)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const D3D11_UNORDERED_ACCESS_VIEW_DESC,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_UAV)(device, tex, &desc, &mut uav)
    })?;
    Ok(uav)
}

pub(crate) fn create_raw_buf(
    device: *mut c_void,
    bytes: u32,
    bind_flags: u32,
) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes.max(4),
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS,
        StructureByteStride: 0,
    };
    let mut buf = null_mut();
    // SAFETY: `ID3D11Device::CreateBuffer` = slot 3 on live `device`.
    hr("ID3D11Device::CreateBuffer(raw)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *const D3D11_BUFFER_DESC,
                *const D3D11_SUBRESOURCE_DATA,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_BUFFER)(device, &desc, null(), &mut buf)
    })?;
    Ok(buf)
}

pub(crate) fn create_raw_buf_srv(
    device: *mut c_void,
    buf: *mut c_void,
    first_word: u32,
    num_words: u32,
) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D11_SRV_DIMENSION_BUFFEREX,
        Data: [first_word, num_words.max(1), D3D11_BUFFEREX_SRV_FLAG_RAW, 0],
    };
    let mut srv = null_mut();
    // SAFETY: `ID3D11Device::CreateShaderResourceView` = slot 7 on live `device` and `buf`.
    hr("ID3D11Device::CreateShaderResourceView(raw_buf)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const D3D11_SHADER_RESOURCE_VIEW_DESC,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_SRV)(device, buf, &desc, &mut srv)
    })?;
    Ok(srv)
}

pub(crate) fn create_raw_buf_uav(
    device: *mut c_void,
    buf: *mut c_void,
    first_word: u32,
    num_words: u32,
) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
        Data: [first_word, num_words.max(1), D3D11_BUFFER_UAV_FLAG_RAW],
    };
    let mut uav = null_mut();
    // SAFETY: `ID3D11Device::CreateUnorderedAccessView` = slot 8 on live `device` and `buf`.
    hr("ID3D11Device::CreateUnorderedAccessView(raw_buf)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const D3D11_UNORDERED_ACCESS_VIEW_DESC,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_UAV)(device, buf, &desc, &mut uav)
    })?;
    Ok(uav)
}

pub(crate) fn create_dynamic_cb_sized(
    device: *mut c_void,
    bytes: u32,
) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut cb = null_mut();
    // SAFETY: `ID3D11Device::CreateBuffer` = slot 3 on live `device`.
    hr("ID3D11Device::CreateBuffer(cb)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *const D3D11_BUFFER_DESC,
                *const D3D11_SUBRESOURCE_DATA,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_BUFFER)(device, &desc, null(), &mut cb)
    })?;
    Ok(cb)
}

pub(crate) fn create_tex_rtv_srv(
    device: *mut c_void,
    w: u32,
    h: u32,
    fmt: u32,
) -> Result<TexRtvSrv, FfiError> {
    let tex = create_tex2d(
        device,
        w,
        h,
        fmt,
        D3D11_USAGE_DEFAULT,
        D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
        0,
    )?;
    let rtv = match create_tex_rtv(device, tex, fmt) {
        Ok(r) => r,
        Err(e) => {
            com_release(tex);
            return Err(e);
        }
    };
    let srv = match create_tex_srv(device, tex, fmt) {
        Ok(s) => s,
        Err(e) => {
            com_release(rtv);
            com_release(tex);
            return Err(e);
        }
    };
    Ok(TexRtvSrv { tex, rtv, srv })
}

pub(crate) fn create_structured_buf(
    device: *mut c_void,
    bytes: u32,
    stride: u32,
    dynamic: bool,
) -> Result<(*mut c_void, *mut c_void), FfiError> {
    let bw = bytes.max(stride);
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bw,
        Usage: if dynamic {
            D3D11_USAGE_DYNAMIC
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: D3D11_BIND_SHADER_RESOURCE,
        CPUAccessFlags: if dynamic { D3D11_CPU_ACCESS_WRITE } else { 0 },
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
        StructureByteStride: stride,
    };
    let mut buf = null_mut();
    // SAFETY: `ID3D11Device::CreateBuffer` = slot 3 on live `device`.
    hr("ID3D11Device::CreateBuffer(structured)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *const D3D11_BUFFER_DESC,
                *const D3D11_SUBRESOURCE_DATA,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_BUFFER)(device, &desc, null(), &mut buf)
    })?;
    let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D11_SRV_DIMENSION_BUFFER,
        Data: [0, (bw / stride).max(1), 0, 0],
    };
    let mut srv = null_mut();
    // SAFETY: `ID3D11Device::CreateShaderResourceView` = slot 7 on live `device` and `buf`.
    if let Err(e) = hr("ID3D11Device::CreateShaderResourceView(buf)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const D3D11_SHADER_RESOURCE_VIEW_DESC,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_SRV)(device, buf, &srv_desc, &mut srv)
    }) {
        com_release(buf);
        return Err(e);
    }
    Ok((buf, srv))
}

fn create_dynamic_cb(device: *mut c_void) -> Result<*mut c_void, FfiError> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: PUSH_CB_BYTES,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut cb = null_mut();
    // SAFETY: `ID3D11Device::CreateBuffer` = slot 3 on live `device`.
    hr("ID3D11Device::CreateBuffer(cb)", unsafe {
        com_fn::<
            unsafe extern "system" fn(
                *mut c_void,
                *const D3D11_BUFFER_DESC,
                *const D3D11_SUBRESOURCE_DATA,
                *mut *mut c_void,
            ) -> HRESULT,
        >(device, SLOT_DEV_CREATE_BUFFER)(device, &desc, null(), &mut cb)
    })?;
    Ok(cb)
}

fn builtin_meta(
    b: BuiltinShader,
) -> (
    usize,
    bool,
    &'static str,
    &'static CStr,
    [D3D_SHADER_MACRO; 3],
) {
    let nil = D3D_SHADER_MACRO {
        Name: null(),
        Definition: null(),
    };
    let mac = |n: &'static CStr, on: bool| D3D_SHADER_MACRO {
        Name: n.as_ptr(),
        Definition: if on { c"1".as_ptr() } else { c"0".as_ptr() },
    };
    match b {
        BuiltinShader::QuadVs => (0, true, QUAD_HLSL_SRC, c"VSMain", [nil; 3]),
        BuiltinShader::QuadPsNoClip => (
            1,
            false,
            QUAD_HLSL_SRC,
            c"PSMain",
            [mac(c"HAS_CLIP", false), nil, nil],
        ),
        BuiltinShader::QuadPsClip => (
            2,
            false,
            QUAD_HLSL_SRC,
            c"PSMain",
            [mac(c"HAS_CLIP", true), nil, nil],
        ),
        BuiltinShader::StrokeVs => (3, true, STROKE_HLSL_SRC, c"StrokeVS", [nil; 3]),
        BuiltinShader::StrokePs { has_clip, has_grad } => (
            4 + usize::from(has_clip) + (usize::from(has_grad) << 1),
            false,
            STROKE_HLSL_SRC,
            c"StrokePS",
            [
                mac(c"HAS_CLIP", has_clip),
                mac(c"STROKE_GRAD", has_grad),
                nil,
            ],
        ),
        BuiltinShader::PostVs => (8, true, POST_HLSL_SRC, c"PostVS", [nil; 3]),
        BuiltinShader::PostPs => (9, false, POST_HLSL_SRC, c"PostPS", [nil; 3]),
    }
}

/// Serialized immediate context + compiled shader/state/DXBC cache shared across editor instances.
#[derive(Debug)]
pub(crate) struct SharedState {
    pub dc: Dc,
    pub cb_ring: D3d11CbRing,
    pub rasterizer: *mut c_void,
    pub sampler: *mut c_void,
    pub dummy_tex: *mut c_void,
    pub dummy_srv: *mut c_void,
    dll_comp: *mut c_void,
    compile_fn: Option<PfnD3dCompile>,
    dll_dcomp: *mut c_void,
    pub dcomp_dev: *mut c_void,
    builtins: [*mut c_void; 10],
    custom_fill_ps: Vec<(u64, *mut c_void)>,
    custom_effect_ps: Vec<(u64, *mut c_void)>,
    blend_states: Vec<(D3D11_RENDER_TARGET_BLEND_DESC, *mut c_void)>,
    cache_path: Option<PathBuf>,
    cache_entries: Vec<(u8, u64, Vec<u8>)>,
    pub cache_loaded_bytes: usize,
    cache_dirty: bool,
}

impl SharedState {
    fn load_d3dcompiler(&mut self) -> Result<PfnD3dCompile, FfiError> {
        if let Some(f) = self.compile_fn {
            return Ok(f);
        }
        let dll = load_system_dll("d3dcompiler_47.dll");
        if dll.is_null() {
            return Err(FfiError::Backend(
                "d3dcompiler_47.dll missing from System32",
            ));
        }
        // SAFETY: `D3DCompile` is a documented export of `d3dcompiler_47.dll`.
        let proc = unsafe { GetProcAddress(dll, c"D3DCompile".as_ptr()) };
        if proc.is_null() {
            free_dll(dll);
            return Err(FfiError::Backend(
                "D3DCompile missing in d3dcompiler_47.dll",
            ));
        }
        // SAFETY: signature matches `d3dcompiler.h::D3DCompile`.
        let f = unsafe { core::mem::transmute::<*mut c_void, PfnD3dCompile>(proc) };
        (self.dll_comp, self.compile_fn) = (dll, Some(f));
        Ok(f)
    }

    pub(crate) fn ensure_dcomp_device(
        &mut self,
        device: *mut c_void,
    ) -> Result<*mut c_void, FfiError> {
        if !self.dcomp_dev.is_null() {
            return Ok(self.dcomp_dev);
        }
        let dll = load_system_dll("dcomp.dll");
        if dll.is_null() {
            return Err(FfiError::Backend("dcomp.dll missing from System32"));
        }
        // SAFETY: `DCompositionCreateDevice` is a documented export of `dcomp.dll` (Win8+).
        let proc = unsafe { GetProcAddress(dll, c"DCompositionCreateDevice".as_ptr()) };
        if proc.is_null() {
            free_dll(dll);
            return Err(FfiError::Backend(
                "DCompositionCreateDevice missing in dcomp.dll",
            ));
        }
        // SAFETY: signature matches `dcomp.h::DCompositionCreateDevice`.
        let create_fn = unsafe { core::mem::transmute::<*mut c_void, PfnDCompCreateDevice>(proc) };
        let dxgi_dev = match com_qi(device, &IID_IDXGIDEVICE) {
            Ok(p) => p,
            Err(code) => {
                free_dll(dll);
                return hr("QI(IDXGIDevice)", code).map(|()| null_mut());
            }
        };
        let mut dcomp = null_mut();
        // SAFETY: `dxgi_dev` is live `IDXGIDevice` and `dcomp` is stack out-pointer.
        let code = unsafe { create_fn(dxgi_dev, &IID_IDCOMPOSITIONDEVICE, &mut dcomp) };
        com_release(dxgi_dev);
        if code < 0 || dcomp.is_null() {
            free_dll(dll);
            return hr("DCompositionCreateDevice", code).map(|()| null_mut());
        }
        (self.dll_dcomp, self.dcomp_dev) = (dll, dcomp);
        Ok(dcomp)
    }

    pub(crate) fn save_cache(&mut self) {
        if !self.cache_dirty {
            return;
        }
        let Some(path) = self.cache_path.as_ref() else {
            return;
        };
        if write_cache_atomic(path, &encode_pipeline_cache(&self.cache_entries)).is_ok() {
            self.cache_dirty = false;
        }
    }

    fn compile_dxbc(
        &mut self,
        builtin: Option<BuiltinShader>,
        key: u64,
        src: &str,
        entry: &CStr,
        target: &CStr,
        defines: &[D3D_SHADER_MACRO],
    ) -> Result<Vec<u8>, FfiError> {
        if let Some(b) = builtin.and_then(precompiled_dxbc) {
            return Ok(b.to_vec());
        }
        if let Some((_, _, hit)) = self
            .cache_entries
            .iter()
            .find(|&&(t, k, _)| t == CACHE_TAG_DXBC && k == key)
        {
            return Ok(hit.clone());
        }
        let compile_fn = self.load_d3dcompiler()?;
        let (mut blob, mut err) = (null_mut(), null_mut());
        let defs = if defines.first().is_none_or(|m| m.Name.is_null()) {
            null()
        } else {
            defines.as_ptr()
        };
        let flags = D3DCOMPILE_OPTIMIZATION_LEVEL1 | D3DCOMPILE_ENABLE_STRICTNESS;
        // SAFETY: `src`, `entry`, `target`, and null-terminated `defines` are valid for the call.
        let code = unsafe {
            compile_fn(
                src.as_ptr(),
                src.len(),
                c"morf_d3d11.hlsl".as_ptr(),
                defs,
                null(),
                entry.as_ptr(),
                target.as_ptr(),
                flags,
                0,
                &mut blob,
                &mut err,
            )
        };
        let err_bytes = blob_bytes(err);
        com_release(err);
        if code < 0 {
            eprintln!(
                "[morf-hal-d3d11] D3DCompile({entry:?}, {target:?}) failed: HRESULT=0x{:08X}\n{}",
                code as u32,
                String::from_utf8_lossy(&err_bytes).trim()
            );
            com_release(blob);
            return Err(FfiError::Backend("D3DCompile(SM 5.0) failed"));
        }
        if !err_bytes.is_empty() && env_truthy("MORF_D3D_VALIDATE") {
            eprintln!(
                "[morf-hal-d3d11] D3DCompile({entry:?}) warnings:\n{}",
                String::from_utf8_lossy(&err_bytes).trim()
            );
        }
        let bytes = blob_bytes(blob);
        com_release(blob);
        if bytes.is_empty() {
            return Err(FfiError::Backend("D3DCompile returned empty DXBC"));
        }
        if let Some(e) = self
            .cache_entries
            .iter_mut()
            .find(|e| e.0 == CACHE_TAG_DXBC && e.1 == key)
        {
            e.2 = bytes.clone();
        } else {
            self.cache_entries
                .push((CACHE_TAG_DXBC, key, bytes.clone()));
        }
        self.cache_dirty = true;
        self.save_cache();
        Ok(bytes)
    }

    fn create_shader(
        device: *mut c_void,
        is_vs: bool,
        dxbc: &[u8],
    ) -> Result<*mut c_void, FfiError> {
        let mut sh = null_mut();
        let (slot, name) = if is_vs {
            (SLOT_DEV_CREATE_VS, "CreateVertexShader")
        } else {
            (SLOT_DEV_CREATE_PS, "CreatePixelShader")
        };
        // SAFETY: `CreateVertexShader` = slot 12, `CreatePixelShader` = slot 15 on live `device`.
        hr(name, unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    *const c_void,
                    usize,
                    *mut c_void,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(device, slot)(
                device,
                dxbc.as_ptr().cast(),
                dxbc.len(),
                null_mut(),
                &mut sh,
            )
        })?;
        Ok(sh)
    }

    fn builtin(&mut self, device: *mut c_void, b: BuiltinShader) -> Result<*mut c_void, FfiError> {
        let (idx, is_vs, src, entry, defs) = builtin_meta(b);
        if !self.builtins[idx].is_null() {
            return Ok(self.builtins[idx]);
        }
        let key = hash_u64(&[idx as u64 + 1, builtin_shader_fingerprint()]);
        let dxbc = self.compile_dxbc(
            Some(b),
            key,
            src,
            entry,
            if is_vs { c"vs_5_0" } else { c"ps_5_0" },
            &defs,
        )?;
        self.builtins[idx] = Self::create_shader(device, is_vs, &dxbc)?;
        Ok(self.builtins[idx])
    }

    pub(crate) fn create_compute_shader(
        &mut self,
        device: *mut c_void,
        desc: &ComputePipelineDesc,
    ) -> Result<*mut c_void, FfiError> {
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
            owned_dxbc = self.compile_dxbc(None, key, hlsl, &entry, c"cs_5_0", &[])?;
            &owned_dxbc
        } else {
            return Err(FfiError::Backend(
                "compute pipeline missing D3D11 cs_5_0 DXBC or HLSL payload",
            ));
        };
        let mut cs = null_mut();
        // SAFETY: `ID3D11Device::CreateComputeShader` = slot 18 on live `device`.
        hr("ID3D11Device::CreateComputeShader", unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    *const c_void,
                    usize,
                    *mut c_void,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(device, SLOT_DEV_CREATE_CS)(
                device,
                dxbc.as_ptr().cast(),
                dxbc.len(),
                null_mut(),
                &mut cs,
            )
        })?;
        Ok(cs)
    }

    pub(crate) fn custom_ps(
        &mut self,
        device: *mut c_void,
        is_effect: bool,
        id: u64,
        hlsl: &str,
    ) -> Result<*mut c_void, FfiError> {
        let list = if is_effect {
            &self.custom_effect_ps
        } else {
            &self.custom_fill_ps
        };
        if let Some(&(_, ps)) = list.iter().find(|&&(i, _)| i == id) {
            return Ok(ps);
        }
        let (tag, entry) = if is_effect {
            (11u64, c"EffectPS")
        } else {
            (10u64, c"PSMain")
        };
        let key = hash_u64(&[tag, id, fnv1a_mix(0xcbf2_9ce4_8422_2325, hlsl.as_bytes())]);
        let dxbc = self.compile_dxbc(None, key, hlsl, entry, c"ps_5_0", &[])?;
        let ps = Self::create_shader(device, false, &dxbc)?;
        (if is_effect {
            &mut self.custom_effect_ps
        } else {
            &mut self.custom_fill_ps
        })
        .push((id, ps));
        Ok(ps)
    }

    pub(crate) fn blend_state(
        &mut self,
        device: *mut c_void,
        rt: D3D11_RENDER_TARGET_BLEND_DESC,
    ) -> Result<*mut c_void, FfiError> {
        if let Some(&(_, bs)) = self.blend_states.iter().find(|&&(d, _)| d == rt) {
            return Ok(bs);
        }
        let mut arr = [rt_blend_desc(BlendMode::Opaque, false); 8];
        arr[0] = rt;
        let desc = D3D11_BLEND_DESC {
            AlphaToCoverageEnable: 0,
            IndependentBlendEnable: 0,
            RenderTarget: arr,
        };
        let mut bs = null_mut();
        // SAFETY: `ID3D11Device::CreateBlendState` = slot 20 on live `device`.
        hr("ID3D11Device::CreateBlendState", unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    *const D3D11_BLEND_DESC,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(device, SLOT_DEV_CREATE_BLEND)(device, &desc, &mut bs)
        })?;
        self.blend_states.push((rt, bs));
        Ok(bs)
    }

    pub(crate) fn quad_pipe(
        &mut self,
        dev: *mut c_void,
        has_clip: bool,
        blend: BlendMode,
        uncovered: bool,
    ) -> Result<D3d11Pipe, FfiError> {
        let vs = self.builtin(dev, BuiltinShader::QuadVs)?;
        let ps = self.builtin(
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
            blend: self.blend_state(dev, rt_blend_desc(blend, uncovered))?,
        })
    }

    pub(crate) fn custom_pipe(
        &mut self,
        dev: *mut c_void,
        id: u64,
        hlsl: &str,
        blend: BlendMode,
        uncovered: bool,
    ) -> Result<D3d11Pipe, FfiError> {
        let vs = self.builtin(dev, BuiltinShader::QuadVs)?;
        let ps = self.custom_ps(dev, false, id, hlsl)?;
        Ok(D3d11Pipe {
            vs,
            ps,
            blend: self.blend_state(dev, rt_blend_desc(blend, uncovered))?,
        })
    }

    pub(crate) fn stroke_pipe(
        &mut self,
        dev: *mut c_void,
        has_clip: bool,
        has_grad: bool,
        cov: bool,
    ) -> Result<D3d11Pipe, FfiError> {
        let vs = self.builtin(dev, BuiltinShader::StrokeVs)?;
        let ps = self.builtin(
            dev,
            BuiltinShader::StrokePs {
                has_clip: !cov && has_clip,
                has_grad: !cov && has_grad,
            },
        )?;
        let bd = if cov {
            stroke_cov_blend_desc()
        } else {
            rt_blend_desc(BlendMode::SrcOver, false)
        };
        Ok(D3d11Pipe {
            vs,
            ps,
            blend: self.blend_state(dev, bd)?,
        })
    }

    pub(crate) fn post_pipes(&mut self, dev: *mut c_void) -> Result<[D3d11Pipe; 3], FfiError> {
        let (vs, ps) = (
            self.builtin(dev, BuiltinShader::PostVs)?,
            self.builtin(dev, BuiltinShader::PostPs)?,
        );
        let b0 = self.blend_state(dev, rt_blend_desc(BlendMode::Opaque, false))?;
        let b1 = self.blend_state(dev, rt_blend_desc(BlendMode::Add, false))?;
        let b2 = self.blend_state(dev, rt_blend_desc(BlendMode::SrcOver, false))?;
        Ok([
            D3d11Pipe { vs, ps, blend: b0 },
            D3d11Pipe { vs, ps, blend: b1 },
            D3d11Pipe { vs, ps, blend: b2 },
        ])
    }

    pub(crate) fn effect_pipe(
        &mut self,
        dev: *mut c_void,
        id: u64,
        hlsl: &str,
    ) -> Result<D3d11Pipe, FfiError> {
        let (vs, ps) = (
            self.builtin(dev, BuiltinShader::PostVs)?,
            self.custom_ps(dev, true, id, hlsl)?,
        );
        Ok(D3d11Pipe {
            vs,
            ps,
            blend: self.blend_state(dev, rt_blend_desc(BlendMode::Opaque, false))?,
        })
    }

    pub(crate) fn compiled_shader_count(&self) -> usize {
        self.builtins.iter().filter(|p| !p.is_null()).count()
            + self.custom_fill_ps.len()
            + self.custom_effect_ps.len()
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
#[derive(Debug)]
pub(crate) struct SharedD3d11 {
    dll_d3d11: *mut c_void,
    dll_dxgi: *mut c_void,
    pub factory1: *mut c_void,
    pub factory2: *mut c_void,
    pub device: *mut c_void,
    debug: *mut c_void,
    info_queue: *mut c_void,
    pub validate_strict: bool,
    pub tier_label: &'static str,
    pub adapter_name: String,
    pub adapter_telemetry: D3d11AdapterTelemetry,
    pub device_lost: AtomicBool,
    pub state: Mutex<SharedState>,
}

// SAFETY: `ID3D11Device` creation methods are thread-safe per MSDN; `ID3D11DeviceContext` and all
// mutable shader/state/DXBC caches are strictly serialized inside `state: Mutex<SharedState>`.
unsafe impl Send for SharedD3d11 {}
// SAFETY: Same invariants as `Send` above.
unsafe impl Sync for SharedD3d11 {}

struct SharedSlot {
    weak: Weak<SharedD3d11>,
    force_warp: bool,
    cache_probe: Option<PathBuf>,
}
static SHARED_SINGLETON: Mutex<Option<SharedSlot>> = Mutex::new(None);

impl SharedD3d11 {
    pub(crate) fn acquire(filter: &AdapterFilter) -> Result<Arc<Self>, FfiError> {
        if filter.min_vram_bytes == u64::MAX {
            return Err(FfiError::NoHardwareAdapter(
                FallbackReason::InsufficientVram,
            ));
        }
        let force_warp = env_truthy("MORF_FORCE_WARP");
        let cache_probe = pipeline_cache_path(0, 0);
        if let Ok(guard) = SHARED_SINGLETON.lock()
            && let Some(slot) = guard.as_ref()
            && slot.force_warp == force_warp
            && slot.cache_probe == cache_probe
            && let Some(arc) = slot.weak.upgrade()
            && !arc.is_device_lost()
        {
            return Ok(arc);
        }
        let created = Arc::new(Self::create(filter, force_warp)?);
        if let Ok(mut guard) = SHARED_SINGLETON.lock() {
            *guard = Some(SharedSlot {
                weak: Arc::downgrade(&created),
                force_warp,
                cache_probe,
            });
        }
        Ok(created)
    }

    pub(crate) fn is_device_lost(&self) -> bool {
        if self.device_lost.load(Ordering::Relaxed) {
            return true;
        }
        // SAFETY: `ID3D11Device::GetDeviceRemovedReason` = slot 39 on live `self.device`.
        let reason = unsafe {
            com_fn::<unsafe extern "system" fn(*mut c_void) -> HRESULT>(
                self.device,
                SLOT_DEV_REMOVED_REASON,
            )(self.device)
        };
        if reason != 0 {
            self.device_lost.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Drains `ID3D11InfoQueue`; returns `Err` on Error/Corruption when `MORF_D3D_VALIDATE=1`.
    pub(crate) fn drain_debug_messages(&self) -> Result<(), FfiError> {
        if self.info_queue.is_null() {
            return Ok(());
        }
        // SAFETY: `ID3D11InfoQueue` slots 8 (`GetNumStoredMessages`), 5 (`GetMessage`), 4 (`ClearStoredMessages`).
        let count = unsafe {
            com_fn::<unsafe extern "system" fn(*mut c_void) -> u64>(
                self.info_queue,
                SLOT_INFOQ_NUM_STORED,
            )(self.info_queue)
        };
        if count == 0 {
            return Ok(());
        }
        let (mut saw_err, mut buf) = (false, Vec::new());
        for i in 0..count.min(256) {
            let mut len = 0usize;
            // SAFETY: query message byte length, then read into `buf`.
            let get = unsafe {
                com_fn::<
                    unsafe extern "system" fn(
                        *mut c_void,
                        u64,
                        *mut D3D11_MESSAGE,
                        *mut usize,
                    ) -> HRESULT,
                >(self.info_queue, SLOT_INFOQ_GET_MSG)
            };
            // SAFETY: two-step `GetMessage` call per MSDN.
            if unsafe { get(self.info_queue, i, null_mut(), &mut len) } < 0
                || len < core::mem::size_of::<D3D11_MESSAGE>()
            {
                continue;
            }
            buf.resize(len, 0);
            // SAFETY: `buf` has at least `len` bytes.
            if unsafe { get(self.info_queue, i, buf.as_mut_ptr().cast(), &mut len) } < 0 {
                continue;
            }
            // SAFETY: `D3D11_MESSAGE` was written at `buf[0..]`.
            let msg = unsafe { core::ptr::read_unaligned(buf.as_ptr().cast::<D3D11_MESSAGE>()) };
            if msg.Severity <= 2 {
                let text = if !msg.pDescription.is_null() && msg.DescriptionByteLength > 0 {
                    // SAFETY: `pDescription` points into `buf` for `DescriptionByteLength` bytes.
                    let s = unsafe {
                        core::slice::from_raw_parts(
                            msg.pDescription.cast::<u8>(),
                            msg.DescriptionByteLength,
                        )
                    };
                    String::from_utf8_lossy(s)
                        .trim_end_matches('\0')
                        .to_string()
                } else {
                    String::new()
                };
                eprintln!(
                    "[morf-hal-d3d11][InfoQueue sev={} id={}] {text}",
                    msg.Severity, msg.ID
                );
            }
            if msg.Severity <= 1 {
                saw_err = true;
            }
        }
        // SAFETY: `ID3D11InfoQueue::ClearStoredMessages` = slot 4.
        unsafe {
            com_fn::<unsafe extern "system" fn(*mut c_void)>(self.info_queue, SLOT_INFOQ_CLEAR)(
                self.info_queue,
            );
        }
        if saw_err && self.validate_strict {
            Err(FfiError::Backend(
                "D3D11 Debug Layer reported validation error",
            ))
        } else {
            Ok(())
        }
    }

    fn create(filter: &AdapterFilter, force_warp: bool) -> Result<Self, FfiError> {
        let (dll_d3d11, dll_dxgi) = (load_system_dll("d3d11.dll"), load_system_dll("dxgi.dll"));
        if dll_d3d11.is_null() || dll_dxgi.is_null() {
            free_dll(dll_dxgi);
            free_dll(dll_d3d11);
            return Err(FfiError::Backend(
                "d3d11.dll or dxgi.dll missing from System32",
            ));
        }
        // SAFETY: standard entry points in Windows system DLLs.
        let (p_fac, p_dev) = unsafe {
            (
                GetProcAddress(dll_dxgi, c"CreateDXGIFactory1".as_ptr()),
                GetProcAddress(dll_d3d11, c"D3D11CreateDevice".as_ptr()),
            )
        };
        if p_fac.is_null() || p_dev.is_null() {
            free_dll(dll_dxgi);
            free_dll(dll_d3d11);
            return Err(FfiError::Backend("D3D11/DXGI entry point missing"));
        }
        // SAFETY: signatures match `dxgi.h` and `d3d11.h`.
        let (create_fac, create_dev) = unsafe {
            (
                core::mem::transmute::<*mut c_void, PfnCreateFactory1>(p_fac),
                core::mem::transmute::<*mut c_void, PfnD3d11CreateDevice>(p_dev),
            )
        };
        let mut factory1 = null_mut();
        // SAFETY: stack out-pointer for `IDXGIFactory1`.
        if let Err(e) = hr("CreateDXGIFactory1", unsafe {
            create_fac(&IID_IDXGIFACTORY1, &mut factory1)
        }) {
            free_dll(dll_dxgi);
            free_dll(dll_d3d11);
            return Err(e);
        }
        let factory2 = com_qi(factory1, &IID_IDXGIFACTORY2).unwrap_or(null_mut());
        let validate_strict = env_truthy("MORF_D3D_VALIDATE");
        let want_debug = validate_strict || env_truthy("MORF_D3D_DEBUG") || cfg!(debug_assertions);
        let fl = [D3D_FEATURE_LEVEL_11_0];

        let try_create = |adapter: *mut c_void,
                          driver_ty: u32|
         -> Result<(*mut c_void, Dc), HRESULT> {
            let (mut dev, mut dc, mut got_fl) = (null_mut(), null_mut(), 0u32);
            if want_debug {
                // SAFETY: tries D3D11CreateDevice with Debug Layer first.
                let code = unsafe {
                    create_dev(
                        adapter,
                        driver_ty,
                        null_mut(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_DEBUG,
                        fl.as_ptr(),
                        1,
                        D3D11_SDK_VERSION,
                        &mut dev,
                        &mut got_fl,
                        &mut dc,
                    )
                };
                if code >= 0 && !dev.is_null() && !dc.is_null() {
                    return Ok((dev, dc.cast()));
                }
                if code == DXGI_ERROR_SDK_COMPONENT_MISSING && validate_strict {
                    eprintln!(
                        "[morf-hal-d3d11] D3D11 SDK Debug Layer unavailable (DXGI_ERROR_SDK_COMPONENT_MISSING); falling back without debug"
                    );
                } else if validate_strict {
                    return Err(code);
                }
            }
            // SAFETY: creates FL 11_0 device without debug layer.
            let code = unsafe {
                create_dev(
                    adapter,
                    driver_ty,
                    null_mut(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    fl.as_ptr(),
                    1,
                    D3D11_SDK_VERSION,
                    &mut dev,
                    &mut got_fl,
                    &mut dc,
                )
            };
            if code >= 0 && !dev.is_null() && !dc.is_null() {
                Ok((dev, dc.cast()))
            } else {
                Err(code)
            }
        };

        let (device, dc, adapter_key, tier_label, adapter_name, adapter_telemetry) =
            match Self::select_and_create(factory1, filter, force_warp, &try_create) {
                Ok(v) => v,
                Err(e) => {
                    com_release(factory2);
                    com_release(factory1);
                    free_dll(dll_dxgi);
                    free_dll(dll_d3d11);
                    return Err(e);
                }
            };
        // Enable D3D11 immediate-context multithread protection so `IDXGISwapChain::Present`
        // (invoked after unlocking `SharedState` to prevent Win32 re-entrant lock deadlocks)
        // stays sound across multiple plugin instances / threads sharing this device.
        if let Ok(mt) = com_qi(dc.cast(), &IID_ID3D10MULTITHREAD)
            .or_else(|_| com_qi(device, &IID_ID3D10MULTITHREAD))
        {
            // SAFETY: `ID3D10Multithread::SetMultithreadProtected` = slot 5 on live `mt`.
            unsafe {
                let _ = com_fn::<unsafe extern "system" fn(*mut c_void, i32) -> i32>(
                    mt,
                    SLOT_D3D10MT_SET_PROTECTED,
                )(mt, 1);
            }
            com_release(mt);
        }
        let debug = if want_debug {
            com_qi(device, &IID_ID3D11DEBUG).unwrap_or(null_mut())
        } else {
            null_mut()
        };
        let info_queue = if want_debug {
            com_qi(device, &IID_ID3D11INFOQUEUE).unwrap_or(null_mut())
        } else {
            null_mut()
        };
        let state = match Self::init_shared_state(device, dc, adapter_key) {
            Ok(s) => s,
            Err(e) => {
                for p in [info_queue, debug, dc.cast(), device, factory2, factory1] {
                    com_release(p);
                }
                free_dll(dll_dxgi);
                free_dll(dll_d3d11);
                return Err(e);
            }
        };
        Ok(Self {
            dll_d3d11,
            dll_dxgi,
            factory1,
            factory2,
            device,
            debug,
            info_queue,
            validate_strict,
            tier_label,
            adapter_name,
            adapter_telemetry,
            device_lost: AtomicBool::new(false),
            state: Mutex::new(state),
        })
    }

    fn select_and_create<F: Fn(*mut c_void, u32) -> Result<(*mut c_void, Dc), HRESULT>>(
        factory1: *mut c_void,
        filter: &AdapterFilter,
        force_warp: bool,
        try_create: &F,
    ) -> Result<
        (
            *mut c_void,
            Dc,
            u64,
            &'static str,
            String,
            D3d11AdapterTelemetry,
        ),
        FfiError,
    > {
        if !force_warp {
            // SAFETY: `IDXGIFactory1::EnumAdapters1` = slot 12 on live `factory1`.
            let enum_ad = unsafe {
                com_fn::<unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT>(
                    factory1,
                    SLOT_FACTORY1_ENUM_ADAPTERS1,
                )
            };
            let (mut raw_ads, mut infos, mut keys, mut telems) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for idx in 0..16u32 {
                let mut ad = null_mut();
                // SAFETY: `factory1` is live and `ad` is stack out-pointer.
                if unsafe { enum_ad(factory1, idx, &mut ad) } < 0 || ad.is_null() {
                    break;
                }
                let mut d = core::mem::MaybeUninit::<DXGI_ADAPTER_DESC1>::zeroed();
                // SAFETY: `IDXGIAdapter1::GetDesc1` = slot 10; `CheckInterfaceSupport` = slot 9.
                let ok = unsafe {
                    com_fn::<
                        unsafe extern "system" fn(*mut c_void, *mut DXGI_ADAPTER_DESC1) -> HRESULT,
                    >(ad, SLOT_ADAPTER1_GET_DESC1)(ad, d.as_mut_ptr())
                        >= 0
                };
                if !ok {
                    com_release(ad);
                    continue;
                }
                // SAFETY: `GetDesc1` succeeded.
                let d = unsafe { d.assume_init() };
                let mut umd_ver = 0i64;
                // SAFETY: queries UMD driver version for shader cache invalidation.
                let _ = unsafe {
                    com_fn::<unsafe extern "system" fn(*mut c_void, *const Guid, *mut i64) -> HRESULT>(
                        ad,
                        SLOT_ADAPTER_CHECK_IFACE,
                    )(ad, &IID_IDXGIDEVICE, &mut umd_ver)
                };
                let dev_type = if (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0 {
                    DeviceType::Cpu
                } else if d.DedicatedVideoMemory >= (256 << 20) {
                    DeviceType::DiscreteGpu
                } else {
                    DeviceType::IntegratedGpu
                };
                let adapter_name = decode_dxgi_adapter_name(&d.Description);
                infos.push(AdapterInfo {
                    name: adapter_name,
                    driver_name: String::from("D3D11"),
                    device_type: dev_type,
                    vendor_id: d.VendorId,
                    device_id: d.DeviceId,
                    vram_bytes: (d.DedicatedVideoMemory as u64).max(d.SharedSystemMemory as u64),
                });
                keys.push(adapter_cache_key(
                    d.VendorId,
                    d.DeviceId,
                    d.Revision,
                    d.AdapterLuidLow,
                    d.AdapterLuidHigh,
                    umd_ver,
                ));
                telems.push(D3d11AdapterTelemetry {
                    driver_version: format_umd_driver_version(umd_ver),
                    dedicated_vram_mb: (d.DedicatedVideoMemory as u64) / (1024 * 1024),
                    shared_mem_mb: (d.SharedSystemMemory as u64) / (1024 * 1024),
                    vendor_id: d.VendorId,
                    device_id: d.DeviceId,
                });
                raw_ads.push(ad);
            }
            match filter.select_hardware(&infos) {
                HardwareSelection::Hardware(_) => {
                    let mut ranked: Vec<(usize, u8, u64)> = infos
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| {
                            !AdapterFilter::is_software_adapter(a)
                                && (a.device_type != DeviceType::VirtualGpu
                                    || filter.allow_virtual_gpu)
                                && a.vram_bytes >= filter.min_vram_bytes
                        })
                        .map(|(idx, a)| {
                            let tier = match (a.device_type, filter.prefer_discrete) {
                                (DeviceType::DiscreteGpu, true)
                                | (DeviceType::IntegratedGpu, false) => 4,
                                (DeviceType::IntegratedGpu, true)
                                | (DeviceType::DiscreteGpu, false) => 3,
                                (DeviceType::VirtualGpu, _) => 2,
                                _ => 1,
                            };
                            (idx, tier, a.vram_bytes)
                        })
                        .collect();
                    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
                    for (i, _, _) in ranked {
                        let label = if infos[i].device_type == DeviceType::DiscreteGpu {
                            "Direct3D 11 (Discrete GPU)"
                        } else {
                            "Direct3D 11 (Integrated GPU)"
                        };
                        let key = keys[i];
                        let name = infos[i].name.clone();
                        let telem = telems[i].clone();
                        if let Ok((dev, dc)) = try_create(raw_ads[i], D3D_DRIVER_TYPE_UNKNOWN) {
                            for ad in raw_ads {
                                com_release(ad);
                            }
                            return Ok((dev, dc, key, label, name, telem));
                        }
                    }
                    for ad in raw_ads {
                        com_release(ad);
                    }
                }
                HardwareSelection::FallbackToCpu {
                    reason: FallbackReason::InsufficientVram,
                    ..
                } => {
                    for ad in raw_ads {
                        com_release(ad);
                    }
                    return Err(FfiError::NoHardwareAdapter(
                        FallbackReason::InsufficientVram,
                    ));
                }
                HardwareSelection::FallbackToCpu { .. } => {
                    for ad in raw_ads {
                        com_release(ad);
                    }
                }
            }
        }
        // Guaranteed inbox `D3D_DRIVER_TYPE_WARP` FL 11_0 fallback (VM / CI / RDP / legacy GPU).
        match try_create(null_mut(), D3D_DRIVER_TYPE_WARP) {
            Ok((dev, dc)) => Ok((
                dev,
                dc,
                adapter_cache_key(0x1414, 0x008c, 0, 0, 0, 1),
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
        device: *mut c_void,
        dc: Dc,
        adapter_key: u64,
    ) -> Result<SharedState, FfiError> {
        let mut cbs = [null_mut(); CB_RING_LEN];
        for slot in &mut cbs {
            *slot = match create_dynamic_cb(device) {
                Ok(cb) => cb,
                Err(e) => {
                    for p in cbs {
                        com_release(p);
                    }
                    return Err(e);
                }
            };
        }
        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            FrontCounterClockwise: 0,
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: 1,
            ScissorEnable: 1,
            MultisampleEnable: 0,
            AntialiasedLineEnable: 0,
        };
        let mut rasterizer = null_mut();
        // SAFETY: `ID3D11Device::CreateRasterizerState` = slot 22 on live `device`.
        if let Err(e) = hr("CreateRasterizerState", unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    *const D3D11_RASTERIZER_DESC,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(device, SLOT_DEV_CREATE_RAST)(device, &rast_desc, &mut rasterizer)
        }) {
            for p in cbs {
                com_release(p);
            }
            return Err(e);
        }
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
        let mut sampler = null_mut();
        // SAFETY: `ID3D11Device::CreateSamplerState` = slot 23 on live `device`.
        if let Err(e) = hr("CreateSamplerState", unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    *const D3D11_SAMPLER_DESC,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(device, SLOT_DEV_CREATE_SAMPLER)(device, &samp_desc, &mut sampler)
        }) {
            com_release(rasterizer);
            for p in cbs {
                com_release(p);
            }
            return Err(e);
        }
        let dummy_tex = match create_tex2d(
            device,
            1,
            1,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_SHADER_RESOURCE,
            0,
        ) {
            Ok(t) => t,
            Err(e) => {
                com_release(sampler);
                com_release(rasterizer);
                for p in cbs {
                    com_release(p);
                }
                return Err(e);
            }
        };
        let dummy_srv = match create_tex_srv(device, dummy_tex, DXGI_FORMAT_R16G16B16A16_FLOAT) {
            Ok(s) => s,
            Err(e) => {
                com_release(dummy_tex);
                com_release(sampler);
                com_release(rasterizer);
                for p in cbs {
                    com_release(p);
                }
                return Err(e);
            }
        };
        let cache_path = pipeline_cache_path(adapter_key, builtin_shader_fingerprint());
        let (cache_entries, cache_loaded_bytes) = cache_path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|raw| decode_pipeline_cache(&raw).map(|e| (e, raw.len())))
            .unwrap_or_else(|| (Vec::new(), 0));
        Ok(SharedState {
            dc,
            cb_ring: D3d11CbRing {
                bufs: cbs,
                cursor: 0,
            },
            rasterizer,
            sampler,
            dummy_tex,
            dummy_srv,
            dll_comp: null_mut(),
            compile_fn: None,
            dll_dcomp: null_mut(),
            dcomp_dev: null_mut(),
            builtins: [null_mut(); 10],
            custom_fill_ps: Vec::new(),
            custom_effect_ps: Vec::new(),
            blend_states: Vec::new(),
            cache_path,
            cache_entries,
            cache_loaded_bytes,
            cache_dirty: false,
        })
    }
}

impl Drop for SharedD3d11 {
    fn drop(&mut self) {
        let (mut dll_comp, mut dll_dcomp) = (null_mut(), null_mut());
        if let Ok(mut st) = self.state.lock() {
            st.save_cache();
            // SAFETY: clear pipeline bindings and flush before releasing all D3D11 child objects.
            unsafe {
                let v = &*(*st.dc).lp_vtbl;
                (v.ClearState)(st.dc);
                (v.Flush)(st.dc);
            }
            let st = &mut *st;
            for (_, p) in st
                .custom_fill_ps
                .drain(..)
                .chain(st.custom_effect_ps.drain(..))
            {
                com_release(p);
            }
            for (_, b) in st.blend_states.drain(..) {
                com_release(b);
            }
            for s in st.builtins {
                com_release(s);
            }
            for cb in st.cb_ring.bufs {
                com_release(cb);
            }
            for p in [
                st.dummy_srv,
                st.dummy_tex,
                st.sampler,
                st.rasterizer,
                st.dcomp_dev,
            ] {
                com_release(p);
            }
            // SAFETY: second flush drains deferred destruction queue before `ReportLiveDeviceObjects`.
            unsafe {
                ((*(*st.dc).lp_vtbl).Flush)(st.dc);
            }
            com_release(st.dc.cast());
            (dll_comp, dll_dcomp) = (st.dll_comp, st.dll_dcomp);
        }
        let _ = self.drain_debug_messages();
        let had_debug = !self.debug.is_null();
        if had_debug {
            // SAFETY: `ID3D11Debug::ReportLiveDeviceObjects` = slot 10; all child objects released.
            unsafe {
                let _ = com_fn::<unsafe extern "system" fn(*mut c_void, u32) -> HRESULT>(
                    self.debug,
                    SLOT_D3D11DEBUG_REPORT_LIVE,
                )(
                    self.debug, D3D11_RLDO_DETAIL | D3D11_RLDO_IGNORE_INTERNAL
                );
            }
        }
        for p in [
            self.info_queue,
            self.debug,
            self.device,
            self.factory2,
            self.factory1,
        ] {
            com_release(p);
        }
        if had_debug {
            report_dxgi_live_objects();
        }
        for h in [dll_dcomp, dll_comp, self.dll_dxgi, self.dll_d3d11] {
            free_dll(h);
        }
    }
}

fn report_dxgi_live_objects() {
    let dll = load_system_dll("dxgidebug.dll");
    if dll.is_null() {
        return;
    }
    // SAFETY: `DXGIGetDebugInterface` is a documented export of `dxgidebug.dll`.
    let p = unsafe { GetProcAddress(dll, c"DXGIGetDebugInterface".as_ptr()) };
    if !p.is_null() {
        // SAFETY: matches `dxgidebug.h::DXGIGetDebugInterface`.
        let get_dbg = unsafe { core::mem::transmute::<*mut c_void, PfnDxgiGetDebugInterface>(p) };
        let mut dxgi_dbg = null_mut();
        // SAFETY: queries `IDXGIDebug` and reports live DXGI objects.
        if unsafe { get_dbg(&IID_IDXGIDEBUG, &mut dxgi_dbg) } >= 0 && !dxgi_dbg.is_null() {
            // SAFETY: `IDXGIDebug::ReportLiveObjects` = slot 3 on live `dxgi_dbg`.
            unsafe {
                let _ = com_fn::<unsafe extern "system" fn(*mut c_void, Guid, u32) -> HRESULT>(
                    dxgi_dbg,
                    SLOT_DXGIDEBUG_REPORT_LIVE,
                )(
                    dxgi_dbg,
                    DXGI_DEBUG_ALL,
                    DXGI_DEBUG_RLO_DETAIL | DXGI_DEBUG_RLO_IGNORE_INTERNAL,
                );
            }
            com_release(dxgi_dbg);
        }
    }
    free_dll(dll);
}
