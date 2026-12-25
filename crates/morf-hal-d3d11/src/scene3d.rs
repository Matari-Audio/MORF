//! Direct3D 11 (Feature Level `11_0`) zero-copy 3D-in-2D render pass executor.
//!
//! Implements [`Scene3dExecutor`] on [`D3d11Device`] using SM 5.0 (`vs_5_0` / `ps_5_0`) shaders,
//! zero-copy atlas color targets (`Rgba8Unorm` / `Rgba16Float`), optional `D32Float` Reverse-Z
//! depth, and optional 4× MSAA resolved directly into the registered 1× atlas texture via
//! `ID3D11DeviceContext::ResolveSubresource`.
//!
//! Fixed Cross-API 3D Binding Contract on Direct3D 11:
//! - `@group(0) @binding(0)` Frame UBO -> `register(b0)` (VS + PS)
//! - `@group(0) @binding(1..=3)` IBL / LUT textures -> `register(t0..t2)` (VS + PS)
//! - `@group(0) @binding(4..=5)` Samplers -> `register(s0)` linear-wrap, `register(s1)` linear-clamp
//! - `@group(1) @binding(0)` Material UBO -> `register(b1)` (VS + PS)
//! - `@group(1) @binding(1..=4)` Material textures -> `register(t4..t7)` (VS + PS)
//! - `@group(2) @binding(0)` Draw constants (`<= 128 B`) -> `register(b2)` (VS + PS)
//! - `@group(2) @binding(1..=2)` Read-only storage buffers (`ByteAddressBuffer`) -> `register(t8..t9)` (VS + PS)
//! - Vertex streams -> IA input slots `0..4`.
//!
//! Vertex input semantics:
//! Naga's HLSL `ShaderModel::V5_0` backend emits vertex input attributes with `: LOC0`, `: LOC1`,
//! ..., `: LOC15`. FXC splits trailing digits into `(SemanticName = "LOC", SemanticIndex = N)` in
//! the DXBC `ISGN` chunk, so `D3D11_INPUT_ELEMENT_DESC` binds `SemanticName = "LOC"` and
//! `SemanticIndex = attr.location` (with a `TEXCOORD` fallback for hand-written HLSL shaders).

#![cfg(all(target_os = "windows", feature = "d3d11-ffi", feature = "scene3d"))]

use core::ffi::{CStr, c_void};
use core::ptr::{null, null_mut};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::sync::Arc;

use morf_hal_core::atlas::{AtlasTextureDesc, AtlasTextureId};
use morf_hal_core::ffi::FfiError;
use morf_hal_core::scene3d::{
    CompareOp, CullMode, FrontFace, IndexFormat, MAX_SCENE3D_DRAW_CONSTANTS,
    MAX_SCENE3D_TARGET_DIM, MAX_SCENE3D_VERTEX_SLOTS, MeshBufferDesc, MeshBufferId,
    MeshBufferUsage, MsaaSamples, Scene3dBufferUpload, Scene3dCapability, Scene3dColorFormat,
    Scene3dDraw, Scene3dExecutor, Scene3dPass, Scene3dPipelineDesc, Scene3dPipelineId,
    Scene3dReceipt, Scene3dTargetDesc, Scene3dTargetId, VertexFormat,
};
use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL1,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SHADER_MACRO, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_DEPTH_STENCIL, D3D11_BIND_INDEX_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VERTEX_BUFFER,
    D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ZERO, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_CLEAR_DEPTH,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_ALWAYS, D3D11_COMPARISON_FUNC,
    D3D11_COMPARISON_GREATER, D3D11_COMPARISON_GREATER_EQUAL, D3D11_COMPARISON_LESS,
    D3D11_COMPARISON_LESS_EQUAL, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE, D3D11_CULL_BACK,
    D3D11_CULL_FRONT, D3D11_CULL_NONE, D3D11_DEPTH_STENCIL_DESC, D3D11_DEPTH_STENCIL_VIEW_DESC,
    D3D11_DEPTH_STENCIL_VIEW_DESC_0, D3D11_DEPTH_STENCILOP_DESC, D3D11_DEPTH_WRITE_MASK_ALL,
    D3D11_DEPTH_WRITE_MASK_ZERO, D3D11_DSV_DIMENSION_TEXTURE2D, D3D11_DSV_DIMENSION_TEXTURE2DMS,
    D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_INPUT_ELEMENT_DESC,
    D3D11_INPUT_PER_INSTANCE_DATA, D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC_0,
    D3D11_RTV_DIMENSION_TEXTURE2DMS, D3D11_SAMPLER_DESC, D3D11_STENCIL_OP_KEEP, D3D11_TEX2D_DSV,
    D3D11_TEX2DMS_DSV, D3D11_TEX2DMS_RTV, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE_ADDRESS_WRAP,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
    ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilState, ID3D11DepthStencilView, ID3D11Device,
    ID3D11DeviceContext, ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16_UINT,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_FLOAT,
    DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows_core::{BOOL, HRESULT, Interface, PCSTR};

use crate::device::D3d11Device;
use crate::shared::{
    OwnedHModule, create_dynamic_cb_sized, create_raw_buf, create_raw_buf_srv, create_tex_rtv_srv,
    env_truthy, hr_err,
};

type RawProc = unsafe extern "system" fn() -> isize;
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

const SCENE3D_SRV_SLOTS: usize = 10; // t0..t7 textures, t8..t9 storage buffers
const NONE_RTV_1: [Option<ID3D11RenderTargetView>; 1] = [None];
const NONE_SRVS_10: [Option<ID3D11ShaderResourceView>; SCENE3D_SRV_SLOTS] =
    [const { None }; SCENE3D_SRV_SLOTS];
const NONE_CBS_3: [Option<ID3D11Buffer>; 3] = [const { None }; 3];
const NONE_SAMPS_2: [Option<ID3D11SamplerState>; 2] = [const { None }; 2];
const NONE_VBS_4: [Option<ID3D11Buffer>; MAX_SCENE3D_VERTEX_SLOTS] =
    [const { None }; MAX_SCENE3D_VERTEX_SLOTS];
const ZERO_U32_4: [u32; MAX_SCENE3D_VERTEX_SLOTS] = [0; MAX_SCENE3D_VERTEX_SLOTS];

/// Offscreen 3D render target backed by a 1× atlas texture (plus optional 4× MSAA & D32F depth).
///
/// Views are declared before their backing textures so COM refcounts drop in safe order.
#[derive(Debug)]
struct D3d11Scene3dTarget {
    color_atlas_id: AtlasTextureId,
    width: u32,
    height: u32,
    color_format: Scene3dColorFormat,
    dxgi_color_format: DXGI_FORMAT,
    samples: MsaaSamples,
    dsv: Option<ID3D11DepthStencilView>,
    msaa_rtv: Option<ID3D11RenderTargetView>,
    color_rtv: ID3D11RenderTargetView,
    color_srv: ID3D11ShaderResourceView,
    _depth_tex: Option<ID3D11Texture2D>,
    msaa_tex: Option<ID3D11Texture2D>,
    color_tex: ID3D11Texture2D,
}

/// GPU mesh, index, uniform, or read-only raw storage buffer.
///
/// `srv` is declared before `buf` so the shader resource view drops before its underlying buffer.
#[derive(Debug)]
struct D3d11MeshBuffer {
    usage: MeshBufferUsage,
    logical_len: u64,
    gpu_byte_width: u32,
    /// CPU shadow copy for `Uniform` buffers so partial `upload_mesh_buffer` slices work cleanly
    /// with `D3D11_MAP_WRITE_DISCARD` (D3D11 FL `11_0` forbids partial `D3D11_BOX` updates on CBs).
    cpu_shadow: Option<Vec<u8>>,
    srv: Option<ID3D11ShaderResourceView>,
    buf: ID3D11Buffer,
}

/// Registered Direct3D 11 SM 5.0 3D graphics pipeline state object.
#[derive(Debug)]
struct D3d11Scene3dPipeline {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    input_layout: Option<ID3D11InputLayout>,
    depth_stencil: ID3D11DepthStencilState,
    rasterizer: ID3D11RasterizerState,
    blend: ID3D11BlendState,
    slot_strides: [u32; MAX_SCENE3D_VERTEX_SLOTS],
    color_format: Scene3dColorFormat,
    samples: MsaaSamples,
    has_depth: bool,
}

/// Per-[`D3d11Device`] state for zero-copy 3D-in-2D render passes.
///
/// `_dll_comp` is kept last so every COM object releases before `d3dcompiler_47.dll` unloads.
#[derive(Debug, Default)]
pub(crate) struct D3d11Scene3dState {
    targets: BTreeMap<Scene3dTargetId, D3d11Scene3dTarget>,
    buffers: BTreeMap<MeshBufferId, D3d11MeshBuffer>,
    pipelines: BTreeMap<Scene3dPipelineId, D3d11Scene3dPipeline>,
    draw_constants_cb: Option<ID3D11Buffer>,
    sampler_linear_wrap: Option<ID3D11SamplerState>,
    sampler_linear_clamp: Option<ID3D11SamplerState>,
    compile_fn: Option<PfnD3dCompile>,
    _dll_comp: Option<OwnedHModule>,
}

impl D3d11Scene3dState {
    /// Releases every owned 3D COM object prior to device teardown.
    pub(crate) fn destroy(&mut self) {
        self.targets.clear();
        self.buffers.clear();
        self.pipelines.clear();
        self.draw_constants_cb = None;
        self.sampler_linear_wrap = None;
        self.sampler_linear_clamp = None;
        self.compile_fn = None;
        self._dll_comp = None;
    }

    fn load_d3dcompiler(&mut self) -> Result<PfnD3dCompile, FfiError> {
        if let Some(f) = self.compile_fn {
            return Ok(f);
        }
        let dll = OwnedHModule::load_system("d3dcompiler_47.dll").ok_or(FfiError::Backend(
            "d3dcompiler_47.dll missing from System32",
        ))?;
        let proc = dll.get_proc(c"D3DCompile").ok_or(FfiError::Backend(
            "D3DCompile missing in d3dcompiler_47.dll",
        ))?;
        // SAFETY: exported symbol signature matches `d3dcompiler.h::D3DCompile`.
        let f = unsafe { core::mem::transmute::<RawProc, PfnD3dCompile>(proc) };
        self._dll_comp = Some(dll);
        self.compile_fn = Some(f);
        Ok(f)
    }

    fn compile_hlsl_sm5(
        &mut self,
        src: &str,
        entry: &CStr,
        target: &CStr,
    ) -> Result<Vec<u8>, FfiError> {
        let compile_fn = self.load_d3dcompiler()?;
        let (mut blob_raw, mut err_raw) = (null_mut(), null_mut());
        let flags = D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL1;
        // SAFETY: `src`, `entry`, and `target` are valid readable buffers/NUL-terminated C strings.
        let code = unsafe {
            compile_fn(
                src.as_ptr().cast(),
                src.len(),
                PCSTR(c"morf_scene3d.hlsl".as_ptr().cast()),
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
                    "[morf-hal-d3d11][scene3d] D3DCompile({}, {}) warnings: {warn}",
                    entry.to_string_lossy(),
                    target.to_string_lossy(),
                );
            }
        }
        let bytes = blob_bytes(blob.as_ref());
        if bytes.is_empty() {
            return Err(FfiError::Backend(
                "D3DCompile(scene3d SM 5.0) returned empty DXBC",
            ));
        }
        Ok(bytes)
    }

    fn ensure_draw_constants_cb(
        &mut self,
        device: &ID3D11Device,
    ) -> Result<ID3D11Buffer, FfiError> {
        if let Some(cb) = self.draw_constants_cb.as_ref() {
            return Ok(cb.clone());
        }
        let cb = create_dynamic_cb_sized(device, MAX_SCENE3D_DRAW_CONSTANTS as u32)?;
        self.draw_constants_cb = Some(cb.clone());
        Ok(cb)
    }

    fn ensure_samplers(
        &mut self,
        device: &ID3D11Device,
    ) -> Result<[Option<ID3D11SamplerState>; 2], FfiError> {
        if self.sampler_linear_wrap.is_none() {
            self.sampler_linear_wrap = Some(create_sampler(device, D3D11_TEXTURE_ADDRESS_WRAP)?);
        }
        if self.sampler_linear_clamp.is_none() {
            self.sampler_linear_clamp = Some(create_sampler(device, D3D11_TEXTURE_ADDRESS_CLAMP)?);
        }
        Ok([
            self.sampler_linear_wrap.clone(),
            self.sampler_linear_clamp.clone(),
        ])
    }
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

fn create_sampler(
    device: &ID3D11Device,
    address: windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE_ADDRESS_MODE,
) -> Result<ID3D11SamplerState, FfiError> {
    let desc = D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: address,
        AddressV: address,
        AddressW: address,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    };
    let mut samp = None;
    // SAFETY: `device` is a live `ID3D11Device` and `desc` is a valid sampler descriptor.
    unsafe { device.CreateSamplerState(&desc, Some(&mut samp)) }
        .map_err(|e| hr_err("ID3D11Device::CreateSamplerState(scene3d)", e))?;
    samp.ok_or(FfiError::Backend(
        "ID3D11Device::CreateSamplerState(scene3d) returned null",
    ))
}

const fn color_format_dxgi(fmt: Scene3dColorFormat) -> DXGI_FORMAT {
    match fmt {
        Scene3dColorFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        Scene3dColorFormat::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
    }
}

const fn vertex_format_dxgi(fmt: VertexFormat) -> DXGI_FORMAT {
    match fmt {
        VertexFormat::Float32x2 => DXGI_FORMAT_R32G32_FLOAT,
        VertexFormat::Float32x3 => DXGI_FORMAT_R32G32B32_FLOAT,
        VertexFormat::Float32x4 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        VertexFormat::Float16x4 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        VertexFormat::Unorm8x4 => DXGI_FORMAT_R8G8B8A8_UNORM,
    }
}

const fn compare_op_d3d11(op: CompareOp) -> D3D11_COMPARISON_FUNC {
    match op {
        CompareOp::Always => D3D11_COMPARISON_ALWAYS,
        CompareOp::Less => D3D11_COMPARISON_LESS,
        CompareOp::LessEqual => D3D11_COMPARISON_LESS_EQUAL,
        CompareOp::Greater => D3D11_COMPARISON_GREATER,
        CompareOp::GreaterEqual => D3D11_COMPARISON_GREATER_EQUAL,
    }
}

fn create_tex2d_sampled(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    fmt: DXGI_FORMAT,
    samples: u32,
    bind_flags: u32,
) -> Result<ID3D11Texture2D, FfiError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: samples,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    // SAFETY: `device` is a live `ID3D11Device` and `desc` is valid.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
        .map_err(|e| hr_err("ID3D11Device::CreateTexture2D(scene3d)", e))?;
    tex.ok_or(FfiError::Backend(
        "ID3D11Device::CreateTexture2D(scene3d) returned null",
    ))
}

fn create_msaa_rtv(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
    fmt: DXGI_FORMAT,
) -> Result<ID3D11RenderTargetView, FfiError> {
    let desc = D3D11_RENDER_TARGET_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DMS,
        Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
            Texture2DMS: D3D11_TEX2DMS_RTV::default(),
        },
    };
    let mut rtv = None;
    // SAFETY: `device` and `tex` are live COM objects and `desc` matches a 2D MSAA texture.
    unsafe { device.CreateRenderTargetView(tex, Some(&desc), Some(&mut rtv)) }
        .map_err(|e| hr_err("ID3D11Device::CreateRenderTargetView(scene3d_msaa)", e))?;
    rtv.ok_or(FfiError::Backend(
        "ID3D11Device::CreateRenderTargetView(scene3d_msaa) returned null",
    ))
}

fn create_depth_dsv(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
    samples: MsaaSamples,
) -> Result<ID3D11DepthStencilView, FfiError> {
    let desc = match samples {
        MsaaSamples::X1 => D3D11_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT,
            ViewDimension: D3D11_DSV_DIMENSION_TEXTURE2D,
            Flags: 0,
            Anonymous: D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_DSV { MipSlice: 0 },
            },
        },
        MsaaSamples::X4 => D3D11_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT,
            ViewDimension: D3D11_DSV_DIMENSION_TEXTURE2DMS,
            Flags: 0,
            Anonymous: D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2DMS: D3D11_TEX2DMS_DSV::default(),
            },
        },
    };
    let mut dsv = None;
    // SAFETY: `device` and `tex` are live COM objects and `desc` matches `DXGI_FORMAT_D32_FLOAT`.
    unsafe { device.CreateDepthStencilView(tex, Some(&desc), Some(&mut dsv)) }
        .map_err(|e| hr_err("ID3D11Device::CreateDepthStencilView(scene3d)", e))?;
    dsv.ok_or(FfiError::Backend(
        "ID3D11Device::CreateDepthStencilView(scene3d) returned null",
    ))
}

fn create_input_layout(
    device: &ID3D11Device,
    desc: &Scene3dPipelineDesc,
    vs_dxbc: &[u8],
) -> Result<(Option<ID3D11InputLayout>, [u32; MAX_SCENE3D_VERTEX_SLOTS]), FfiError> {
    let mut slot_strides = [0u32; MAX_SCENE3D_VERTEX_SLOTS];
    let mut has_attrs = false;
    for layout in &desc.vertex_layouts {
        slot_strides[layout.slot as usize] = layout.stride;
        if !layout.attributes.is_empty() {
            has_attrs = true;
        }
    }
    if !has_attrs {
        return Ok((None, slot_strides));
    }

    let build_elements = |semantic: &'static CStr| -> Vec<D3D11_INPUT_ELEMENT_DESC> {
        let mut elems = Vec::new();
        for layout in &desc.vertex_layouts {
            let (slot_class, step_rate) = if layout.step_instance {
                (D3D11_INPUT_PER_INSTANCE_DATA, 1u32)
            } else {
                (D3D11_INPUT_PER_VERTEX_DATA, 0u32)
            };
            for attr in &layout.attributes {
                // Naga HLSL SM 5.0 emits `: LOC0`, `: LOC1`, ..., which FXC parses in the DXBC
                // input signature (`ISGN`) as `SemanticName = "LOC"` + `SemanticIndex = location`.
                elems.push(D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(semantic.as_ptr().cast()),
                    SemanticIndex: attr.location,
                    Format: vertex_format_dxgi(attr.format),
                    InputSlot: layout.slot,
                    AlignedByteOffset: attr.offset,
                    InputSlotClass: slot_class,
                    InstanceDataStepRate: step_rate,
                });
            }
        }
        elems
    };

    let loc_elems = build_elements(c"LOC");
    let mut layout_obj = None;
    // SAFETY: `device` is live, `loc_elems` references static NUL-terminated `"LOC"`, `vs_dxbc` is valid DXBC.
    let loc_res = unsafe { device.CreateInputLayout(&loc_elems, vs_dxbc, Some(&mut layout_obj)) };
    match loc_res {
        Ok(()) => {
            let il = layout_obj.ok_or(FfiError::Backend(
                "ID3D11Device::CreateInputLayout(scene3d) returned null",
            ))?;
            Ok((Some(il), slot_strides))
        }
        Err(loc_err) => {
            // Fallback for hand-written HLSL shaders using `TEXCOORD0..N` semantics instead of Naga's `LOC0..N`.
            let tc_elems = build_elements(c"TEXCOORD");
            let mut tc_obj = None;
            // SAFETY: `device` is live, `tc_elems` references static `"TEXCOORD"`, `vs_dxbc` is valid DXBC.
            if unsafe { device.CreateInputLayout(&tc_elems, vs_dxbc, Some(&mut tc_obj)) }.is_ok()
                && let Some(il) = tc_obj
            {
                return Ok((Some(il), slot_strides));
            }
            Err(hr_err("ID3D11Device::CreateInputLayout(scene3d)", loc_err))
        }
    }
}

fn create_depth_stencil_state(
    device: &ID3D11Device,
    desc: &Scene3dPipelineDesc,
) -> Result<ID3D11DepthStencilState, FfiError> {
    let default_stencil = D3D11_DEPTH_STENCILOP_DESC {
        StencilFailOp: D3D11_STENCIL_OP_KEEP,
        StencilDepthFailOp: D3D11_STENCIL_OP_KEEP,
        StencilPassOp: D3D11_STENCIL_OP_KEEP,
        StencilFunc: D3D11_COMPARISON_ALWAYS,
    };
    let (depth_enable, write_mask, depth_func) = match desc.depth_compare {
        Some(op) => (
            BOOL(1),
            if desc.depth_write {
                D3D11_DEPTH_WRITE_MASK_ALL
            } else {
                D3D11_DEPTH_WRITE_MASK_ZERO
            },
            compare_op_d3d11(op),
        ),
        None => (
            BOOL(0),
            D3D11_DEPTH_WRITE_MASK_ZERO,
            D3D11_COMPARISON_ALWAYS,
        ),
    };
    let ds_desc = D3D11_DEPTH_STENCIL_DESC {
        DepthEnable: depth_enable,
        DepthWriteMask: write_mask,
        DepthFunc: depth_func,
        StencilEnable: BOOL(0),
        StencilReadMask: 0xFF,
        StencilWriteMask: 0xFF,
        FrontFace: default_stencil,
        BackFace: default_stencil,
    };
    let mut state = None;
    // SAFETY: `device` is live and `ds_desc` is a valid depth-stencil state descriptor.
    unsafe { device.CreateDepthStencilState(&ds_desc, Some(&mut state)) }
        .map_err(|e| hr_err("ID3D11Device::CreateDepthStencilState(scene3d)", e))?;
    state.ok_or(FfiError::Backend(
        "ID3D11Device::CreateDepthStencilState(scene3d) returned null",
    ))
}

fn create_rasterizer_state(
    device: &ID3D11Device,
    desc: &Scene3dPipelineDesc,
) -> Result<ID3D11RasterizerState, FfiError> {
    let cull_mode = match desc.cull_mode {
        CullMode::None => D3D11_CULL_NONE,
        CullMode::Front => D3D11_CULL_FRONT,
        CullMode::Back => D3D11_CULL_BACK,
    };
    let front_ccw = match desc.front_face {
        FrontFace::Ccw => BOOL(1),
        FrontFace::Cw => BOOL(0),
    };
    let rast_desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: cull_mode,
        FrontCounterClockwise: front_ccw,
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        DepthClipEnable: BOOL(1),
        ScissorEnable: BOOL(0),
        MultisampleEnable: BOOL(i32::from(desc.samples == MsaaSamples::X4)),
        AntialiasedLineEnable: BOOL(0),
    };
    let mut state = None;
    // SAFETY: `device` is live and `rast_desc` is a valid rasterizer descriptor.
    unsafe { device.CreateRasterizerState(&rast_desc, Some(&mut state)) }
        .map_err(|e| hr_err("ID3D11Device::CreateRasterizerState(scene3d)", e))?;
    state.ok_or(FfiError::Backend(
        "ID3D11Device::CreateRasterizerState(scene3d) returned null",
    ))
}

fn create_blend_state(
    device: &ID3D11Device,
    blend_alpha: bool,
) -> Result<ID3D11BlendState, FfiError> {
    let rt0 = if blend_alpha {
        D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: BOOL(1),
            SrcBlend: D3D11_BLEND_SRC_ALPHA,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        }
    } else {
        D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: BOOL(0),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_ZERO,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_ZERO,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        }
    };
    let mut rts = [D3D11_RENDER_TARGET_BLEND_DESC::default(); 8];
    rts[0] = rt0;
    let blend_desc = D3D11_BLEND_DESC {
        AlphaToCoverageEnable: BOOL(0),
        IndependentBlendEnable: BOOL(0),
        RenderTarget: rts,
    };
    let mut state = None;
    // SAFETY: `device` is live and `blend_desc` is a valid blend descriptor.
    unsafe { device.CreateBlendState(&blend_desc, Some(&mut state)) }
        .map_err(|e| hr_err("ID3D11Device::CreateBlendState(scene3d)", e))?;
    state.ok_or(FfiError::Backend(
        "ID3D11Device::CreateBlendState(scene3d) returned null",
    ))
}

fn upload_dynamic_cb(
    dc: &ID3D11DeviceContext,
    cb: &ID3D11Buffer,
    bytes: &[u8],
) -> Result<(), FfiError> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: `dc` and `cb` are live under `SharedState` lock; `cb` is `D3D11_USAGE_DYNAMIC` sized `>= bytes.len()`.
    unsafe {
        dc.Map(cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .map_err(|e| hr_err("ID3D11DeviceContext::Map(scene3d_cb)", e))?;
        if mapped.pData.is_null() {
            dc.Unmap(cb, 0);
            return Err(FfiError::Backend(
                "ID3D11DeviceContext::Map(scene3d_cb) returned null",
            ));
        }
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.pData.cast::<u8>(), bytes.len());
        dc.Unmap(cb, 0);
    }
    Ok(())
}

fn unbind_scene3d_state(dc: &ID3D11DeviceContext) {
    // SAFETY: `dc` is live under `SharedState` lock; clears every IA/VS/PS/OM slot touched by the 3D
    // pass so subsequent 2D passes and `ResolveSubresource` never see D3D11 RTV/SRV hazards.
    unsafe {
        dc.OMSetRenderTargets(Some(&NONE_RTV_1), None);
        dc.OMSetDepthStencilState(None, 0);
        dc.IASetInputLayout(None);
        dc.IASetVertexBuffers(
            0,
            MAX_SCENE3D_VERTEX_SLOTS as u32,
            Some(NONE_VBS_4.as_ptr()),
            Some(ZERO_U32_4.as_ptr()),
            Some(ZERO_U32_4.as_ptr()),
        );
        dc.IASetIndexBuffer(None, DXGI_FORMAT_UNKNOWN, 0);
        dc.VSSetShaderResources(0, Some(&NONE_SRVS_10));
        dc.PSSetShaderResources(0, Some(&NONE_SRVS_10));
        dc.VSSetConstantBuffers(0, Some(&NONE_CBS_3));
        dc.PSSetConstantBuffers(0, Some(&NONE_CBS_3));
        dc.VSSetSamplers(0, Some(&NONE_SAMPS_2));
        dc.PSSetSamplers(0, Some(&NONE_SAMPS_2));
        dc.VSSetShader(None, None);
        dc.PSSetShader(None, None);
    }
}

fn check_msaa4_supported(device: &ID3D11Device) -> bool {
    let formats = [
        DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_D32_FLOAT,
    ];
    formats.iter().all(|&fmt| {
        // SAFETY: `CheckMultisampleQualityLevels` is thread-safe on a live `ID3D11Device`.
        unsafe { device.CheckMultisampleQualityLevels(fmt, 4) }.is_ok_and(|levels| levels > 0)
    })
}

impl D3d11Device {
    fn remove_atlas_entry(&mut self, id: AtlasTextureId) {
        if let Some(pos) = self.atlases.iter().position(|(_, _, d)| d.id == id) {
            self.atlases.swap_remove(pos);
        }
        if let Some(pos) = self.atlas_uavs.iter().position(|(aid, _)| *aid == id) {
            self.atlas_uavs.swap_remove(pos);
        }
    }

    fn remove_atlas_entry_if_matching(
        &mut self,
        id: AtlasTextureId,
        color_tex: &ID3D11Texture2D,
        color_srv: &ID3D11ShaderResourceView,
    ) {
        if let Some(pos) = self.atlases.iter().position(|(tex, srv, d)| {
            d.id == id
                && core::ptr::eq(tex.as_raw(), color_tex.as_raw())
                && core::ptr::eq(srv.as_raw(), color_srv.as_raw())
        }) {
            self.atlases.swap_remove(pos);
            if let Some(uav_pos) = self.atlas_uavs.iter().position(|(aid, _)| *aid == id) {
                self.atlas_uavs.swap_remove(uav_pos);
            }
        }
    }

    fn validate_scene3d_draw(
        &self,
        draw: &Scene3dDraw<'_>,
        target: &D3d11Scene3dTarget,
    ) -> Result<(), FfiError> {
        let pipe = self
            .scene3d
            .pipelines
            .get(&draw.pipeline)
            .ok_or(FfiError::Backend("unknown scene3d pipeline"))?;
        if pipe.color_format != target.color_format {
            return Err(FfiError::Backend(
                "scene3d pipeline color_format does not match target",
            ));
        }
        if pipe.samples != target.samples {
            return Err(FfiError::Backend(
                "scene3d pipeline MSAA samples do not match target",
            ));
        }
        if pipe.has_depth && target.dsv.is_none() {
            return Err(FfiError::Backend(
                "scene3d pipeline requires depth attachment missing on target",
            ));
        }
        for &(_, buf_id) in draw.vertex_buffers {
            let buf = self
                .scene3d
                .buffers
                .get(&buf_id)
                .ok_or(FfiError::Backend("unknown scene3d vertex buffer"))?;
            if buf.usage != MeshBufferUsage::Vertex {
                return Err(FfiError::Backend(
                    "scene3d buffer bound to vertex slot is not MeshBufferUsage::Vertex",
                ));
            }
        }
        if let Some((ib_id, _)) = draw.index_buffer {
            let buf = self
                .scene3d
                .buffers
                .get(&ib_id)
                .ok_or(FfiError::Backend("unknown scene3d index buffer"))?;
            if buf.usage != MeshBufferUsage::Index {
                return Err(FfiError::Backend(
                    "scene3d buffer bound to index slot is not MeshBufferUsage::Index",
                ));
            }
        }
        for ub_id in [draw.frame_uniform, draw.material_uniform]
            .into_iter()
            .flatten()
        {
            let buf = self
                .scene3d
                .buffers
                .get(&ub_id)
                .ok_or(FfiError::Backend("unknown scene3d uniform buffer"))?;
            if buf.usage != MeshBufferUsage::Uniform {
                return Err(FfiError::Backend(
                    "scene3d buffer bound to uniform slot is not MeshBufferUsage::Uniform",
                ));
            }
        }
        for &(_, sb_id) in draw.storage_buffers {
            let buf = self
                .scene3d
                .buffers
                .get(&sb_id)
                .ok_or(FfiError::Backend("unknown scene3d storage buffer"))?;
            if buf.usage != MeshBufferUsage::StorageRead || buf.srv.is_none() {
                return Err(FfiError::Backend(
                    "scene3d buffer bound to storage slot is not MeshBufferUsage::StorageRead",
                ));
            }
        }
        for &(_, atlas_id) in draw.textures {
            if atlas_id == target.color_atlas_id {
                return Err(FfiError::Backend(
                    "scene3d draw cannot sample active target color atlas",
                ));
            }
            if !self.atlases.iter().any(|(_, _, d)| d.id == atlas_id) {
                return Err(FfiError::UnknownAtlas(atlas_id));
            }
        }
        Ok(())
    }
}

impl Scene3dExecutor for D3d11Device {
    fn scene3d_capability(&self) -> Scene3dCapability {
        let max_msaa_samples = if check_msaa4_supported(self.shared.device()) {
            MsaaSamples::X4
        } else {
            MsaaSamples::X1
        };
        Scene3dCapability {
            supported: true,
            max_msaa_samples,
            supports_rgba16f_target: true,
            supports_d32f_depth: true,
            max_target_dim: MAX_SCENE3D_TARGET_DIM,
        }
    }

    fn create_scene3d_target(
        &mut self,
        desc: Scene3dTargetDesc,
    ) -> Result<AtlasTextureId, FfiError> {
        let cap = self.scene3d_capability();
        desc.validate_against(&cap)?;

        let dev = self.shared.device();
        let dxgi_fmt = color_format_dxgi(desc.color_format);

        // 1× resolved color texture registered directly into `self.atlases` for zero-copy 2D sampling.
        let resolved = create_tex_rtv_srv(dev, desc.width, desc.height, dxgi_fmt)?;

        // Optional 4× MSAA render target texture + RTV.
        let (msaa_tex, msaa_rtv) = if desc.samples == MsaaSamples::X4 {
            let tex = create_tex2d_sampled(
                dev,
                desc.width,
                desc.height,
                dxgi_fmt,
                desc.samples.count(),
                D3D11_BIND_RENDER_TARGET.0 as u32,
            )?;
            let rtv = create_msaa_rtv(dev, &tex, dxgi_fmt)?;
            (Some(tex), Some(rtv))
        } else {
            (None, None)
        };

        // Optional D32Float depth texture + DSV matching the target sample count.
        let (depth_tex, dsv) = if desc.depth {
            let tex = create_tex2d_sampled(
                dev,
                desc.width,
                desc.height,
                DXGI_FORMAT_D32_FLOAT,
                desc.samples.count(),
                D3D11_BIND_DEPTH_STENCIL.0 as u32,
            )?;
            let view = create_depth_dsv(dev, &tex, desc.samples)?;
            (Some(tex), Some(view))
        } else {
            (None, None)
        };

        // Commit atomically after all GPU allocations succeed.
        if let Some(prev) = self.scene3d.targets.remove(&desc.id) {
            self.remove_atlas_entry_if_matching(
                prev.color_atlas_id,
                &prev.color_tex,
                &prev.color_srv,
            );
        }
        self.remove_atlas_entry(desc.color_atlas_id);

        let atlas_desc = AtlasTextureDesc {
            id: desc.color_atlas_id,
            width: desc.width,
            height: desc.height,
            format: desc.color_format.to_atlas_format(),
            storage: false,
        };
        self.atlases
            .push((resolved.tex.clone(), resolved.srv.clone(), atlas_desc));

        self.scene3d.targets.insert(
            desc.id,
            D3d11Scene3dTarget {
                color_atlas_id: desc.color_atlas_id,
                width: desc.width,
                height: desc.height,
                color_format: desc.color_format,
                dxgi_color_format: dxgi_fmt,
                samples: desc.samples,
                dsv,
                msaa_rtv,
                color_rtv: resolved.rtv,
                color_srv: resolved.srv,
                _depth_tex: depth_tex,
                msaa_tex,
                color_tex: resolved.tex,
            },
        );

        Ok(desc.color_atlas_id)
    }

    fn destroy_scene3d_target(&mut self, id: Scene3dTargetId) {
        if let Some(old) = self.scene3d.targets.remove(&id) {
            self.remove_atlas_entry_if_matching(old.color_atlas_id, &old.color_tex, &old.color_srv);
        }
    }

    fn target_color_atlas_id(&self, id: Scene3dTargetId) -> Option<AtlasTextureId> {
        self.scene3d.targets.get(&id).map(|t| t.color_atlas_id)
    }

    fn create_mesh_buffer(&mut self, desc: MeshBufferDesc) -> Result<(), FfiError> {
        desc.validate()?;
        let dev = self.shared.device();

        let (buf, srv, gpu_byte_width, cpu_shadow) = match desc.usage {
            MeshBufferUsage::Vertex | MeshBufferUsage::Index => {
                let bw = u32::try_from(desc.byte_len)
                    .map_err(|_| FfiError::Backend("D3D11 mesh buffer exceeds u32::MAX"))?;
                let bind = match desc.usage {
                    MeshBufferUsage::Vertex => D3D11_BIND_VERTEX_BUFFER.0 as u32,
                    MeshBufferUsage::Index => D3D11_BIND_INDEX_BUFFER.0 as u32,
                    _ => unreachable!(),
                };
                let buf_desc = D3D11_BUFFER_DESC {
                    ByteWidth: bw,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                };
                let mut out = None;
                // SAFETY: `dev` is a live `ID3D11Device` and `buf_desc` is valid.
                unsafe { dev.CreateBuffer(&buf_desc, None, Some(&mut out)) }
                    .map_err(|e| hr_err("ID3D11Device::CreateBuffer(scene3d_mesh)", e))?;
                let out = out.ok_or(FfiError::Backend(
                    "ID3D11Device::CreateBuffer(scene3d_mesh) returned null",
                ))?;
                (out, None, bw, None)
            }
            MeshBufferUsage::Uniform => {
                let aligned = desc
                    .byte_len
                    .checked_next_multiple_of(16)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or(FfiError::Backend(
                        "D3D11 uniform buffer size overflow after 16-byte alignment",
                    ))?;
                let buf_desc = D3D11_BUFFER_DESC {
                    ByteWidth: aligned,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                };
                let mut out = None;
                // SAFETY: `dev` is a live `ID3D11Device` and `buf_desc` is valid.
                unsafe { dev.CreateBuffer(&buf_desc, None, Some(&mut out)) }
                    .map_err(|e| hr_err("ID3D11Device::CreateBuffer(scene3d_uniform)", e))?;
                let out = out.ok_or(FfiError::Backend(
                    "ID3D11Device::CreateBuffer(scene3d_uniform) returned null",
                ))?;
                let shadow = vec![0u8; aligned as usize];
                (out, None, aligned, Some(shadow))
            }
            MeshBufferUsage::StorageRead => {
                let bw = u32::try_from(desc.byte_len)
                    .map_err(|_| FfiError::Backend("D3D11 storage buffer exceeds u32::MAX"))?;
                let out = create_raw_buf(dev, bw, D3D11_BIND_SHADER_RESOURCE.0 as u32)?;
                let srv = create_raw_buf_srv(dev, &out, 0, bw / 4)?;
                (out, Some(srv), bw, None)
            }
        };

        self.scene3d.buffers.insert(
            desc.id,
            D3d11MeshBuffer {
                usage: desc.usage,
                logical_len: desc.byte_len,
                gpu_byte_width,
                cpu_shadow,
                srv,
                buf,
            },
        );
        Ok(())
    }

    fn destroy_mesh_buffer(&mut self, id: MeshBufferId) {
        self.scene3d.buffers.remove(&id);
    }

    fn upload_mesh_buffer(&mut self, upload: Scene3dBufferUpload<'_>) -> Result<(), FfiError> {
        let buf = self
            .scene3d
            .buffers
            .get_mut(&upload.buffer)
            .ok_or(FfiError::Backend("unknown scene3d mesh buffer"))?;
        upload.validate(buf.logical_len)?;
        if upload.bytes.is_empty() {
            return Ok(());
        }

        let shared = Arc::clone(&self.shared);
        let st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        let dc = st.dc()?;

        if buf.usage == MeshBufferUsage::Uniform {
            let off = usize::try_from(upload.offset)
                .map_err(|_| FfiError::Backend("D3D11 uniform upload offset overflow"))?;
            let end = off
                .checked_add(upload.bytes.len())
                .ok_or(FfiError::Backend("D3D11 uniform upload end overflow"))?;
            let shadow = buf
                .cpu_shadow
                .as_mut()
                .ok_or(FfiError::Backend("missing D3D11 uniform shadow buffer"))?;
            if end > shadow.len() {
                return Err(FfiError::Backend("scene3d buffer upload out of bounds"));
            }
            shadow[off..end].copy_from_slice(upload.bytes);
            upload_dynamic_cb(dc, &buf.buf, shadow)?;
        } else {
            let left = u32::try_from(upload.offset)
                .map_err(|_| FfiError::Backend("D3D11 mesh upload offset overflow"))?;
            let right = u32::try_from(upload.offset + upload.bytes.len() as u64)
                .map_err(|_| FfiError::Backend("D3D11 mesh upload end overflow"))?;
            if right > buf.gpu_byte_width {
                return Err(FfiError::Backend("scene3d buffer upload out of bounds"));
            }
            let bx = D3D11_BOX {
                left,
                top: 0,
                front: 0,
                right,
                bottom: 1,
                back: 1,
            };
            // SAFETY: `buf.buf` is a live `D3D11_USAGE_DEFAULT` buffer sized `>= right`.
            unsafe {
                dc.UpdateSubresource(
                    &buf.buf,
                    0,
                    Some(&bx),
                    upload.bytes.as_ptr().cast(),
                    upload.bytes.len() as u32,
                    0,
                );
            }
        }

        Ok(())
    }

    fn register_scene3d_pipeline(&mut self, desc: Scene3dPipelineDesc) -> Result<(), FfiError> {
        desc.validate()?;
        let dev = self.shared.device();

        let owned_vs;
        let owned_ps;
        let (vs_dxbc, ps_dxbc): (&[u8], &[u8]) = if let (Some(vs), Some(ps)) =
            (desc.dxbc_vs50.as_deref(), desc.dxbc_ps50.as_deref())
        {
            (vs, ps)
        } else if let (Some(vs_src), Some(ps_src)) =
            (desc.hlsl_vs50.as_deref(), desc.hlsl_ps50.as_deref())
        {
            let vs_entry = CString::new(desc.vs_entry.as_str())
                .map_err(|_| FfiError::Backend("invalid scene3d vertex shader entry point"))?;
            let fs_entry = CString::new(desc.fs_entry.as_str())
                .map_err(|_| FfiError::Backend("invalid scene3d fragment shader entry point"))?;
            owned_vs = self
                .scene3d
                .compile_hlsl_sm5(vs_src, &vs_entry, c"vs_5_0")?;
            owned_ps = self
                .scene3d
                .compile_hlsl_sm5(ps_src, &fs_entry, c"ps_5_0")?;
            (&owned_vs, &owned_ps)
        } else {
            return Err(FfiError::Backend(
                "scene3d pipeline missing D3D11 vs_5_0/ps_5_0 DXBC or HLSL payload",
            ));
        };

        let mut vs = None;
        // SAFETY: `dev` is live and `vs_dxbc` is valid SM 5.0 vertex bytecode.
        unsafe { dev.CreateVertexShader(vs_dxbc, None, Some(&mut vs)) }
            .map_err(|e| hr_err("ID3D11Device::CreateVertexShader(scene3d)", e))?;
        let vs = vs.ok_or(FfiError::Backend(
            "ID3D11Device::CreateVertexShader(scene3d) returned null",
        ))?;

        let mut ps = None;
        // SAFETY: `dev` is live and `ps_dxbc` is valid SM 5.0 pixel bytecode.
        unsafe { dev.CreatePixelShader(ps_dxbc, None, Some(&mut ps)) }
            .map_err(|e| hr_err("ID3D11Device::CreatePixelShader(scene3d)", e))?;
        let ps = ps.ok_or(FfiError::Backend(
            "ID3D11Device::CreatePixelShader(scene3d) returned null",
        ))?;

        let (input_layout, slot_strides) = create_input_layout(dev, &desc, vs_dxbc)?;
        let depth_stencil = create_depth_stencil_state(dev, &desc)?;
        let rasterizer = create_rasterizer_state(dev, &desc)?;
        let blend = create_blend_state(dev, desc.blend_alpha)?;

        self.scene3d.pipelines.insert(
            desc.id,
            D3d11Scene3dPipeline {
                vs,
                ps,
                input_layout,
                depth_stencil,
                rasterizer,
                blend,
                slot_strides,
                color_format: desc.color_format,
                samples: desc.samples,
                has_depth: desc.depth_compare.is_some(),
            },
        );
        Ok(())
    }

    fn destroy_scene3d_pipeline(&mut self, id: Scene3dPipelineId) {
        self.scene3d.pipelines.remove(&id);
    }

    fn execute_scene3d_pass(&mut self, pass: &Scene3dPass<'_>) -> Result<Scene3dReceipt, FfiError> {
        pass.validate()?;

        // Validate target and every draw before mutating any GPU state.
        let (
            render_rtv,
            dsv,
            msaa_tex,
            color_tex,
            target_width,
            target_height,
            dxgi_color_format,
            color_atlas_id,
        ) = {
            let target = self
                .scene3d
                .targets
                .get(&pass.target)
                .ok_or(FfiError::Backend("unknown scene3d target"))?;
            if target.samples == MsaaSamples::X4 && pass.clear_color.is_none() {
                return Err(FfiError::Backend(
                    "scene3d 4x MSAA target requires clear_color on every pass",
                ));
            }
            if target.dsv.is_some() && pass.clear_depth.is_none() {
                return Err(FfiError::Backend(
                    "scene3d depth target requires clear_depth on every pass",
                ));
            }
            for draw in pass.draws {
                self.validate_scene3d_draw(draw, target)?;
            }
            let render_rtv = target
                .msaa_rtv
                .as_ref()
                .unwrap_or(&target.color_rtv)
                .clone();
            (
                render_rtv,
                target.dsv.clone(),
                target.msaa_tex.clone(),
                target.color_tex.clone(),
                target.width,
                target.height,
                target.dxgi_color_format,
                target.color_atlas_id,
            )
        };

        let shared = Arc::clone(&self.shared);
        let dev = shared.device();
        let draw_constants_cb = self.scene3d.ensure_draw_constants_cb(dev)?;
        let samplers = self.scene3d.ensure_samplers(dev)?;

        let [vx, vy, vw, vh] =
            pass.viewport
                .unwrap_or([0.0, 0.0, target_width as f32, target_height as f32]);
        let viewport = [D3D11_VIEWPORT {
            TopLeftX: vx,
            TopLeftY: vy,
            Width: vw,
            Height: vh,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }];

        let st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        let dc = st.dc()?.clone();

        let rtvs = [Some(render_rtv.clone())];
        // SAFETY: unbind any previously bound VS/PS SRVs before binding `render_rtv` so a 1× atlas
        // target sampled by a preceding 2D pass never triggers a D3D11 RTV/SRV hazard.
        unsafe {
            dc.VSSetShaderResources(0, Some(&NONE_SRVS_10));
            dc.PSSetShaderResources(0, Some(&NONE_SRVS_10));
            dc.OMSetRenderTargets(Some(&rtvs), dsv.as_ref());
            if let Some(color) = pass.clear_color {
                dc.ClearRenderTargetView(&render_rtv, &color);
            }
            if let Some(depth) = pass.clear_depth
                && let Some(dsv_ref) = dsv.as_ref()
            {
                dc.ClearDepthStencilView(dsv_ref, D3D11_CLEAR_DEPTH.0, depth, 0);
            }
            dc.RSSetViewports(Some(&viewport));
            dc.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            dc.VSSetSamplers(0, Some(&samplers));
            dc.PSSetSamplers(0, Some(&samplers));
        }

        let mut draw_calls = 0u32;
        let mut triangles_submitted = 0u64;

        let draw_res: Result<(), FfiError> = (|| {
            for draw in pass.draws {
                let pipe = self
                    .scene3d
                    .pipelines
                    .get(&draw.pipeline)
                    .ok_or(FfiError::Backend("unknown scene3d pipeline"))?;

                // Upload per-draw constants into `b2` (128-byte zero-padded dynamic CB).
                let mut cb_pad = [0u8; MAX_SCENE3D_DRAW_CONSTANTS];
                cb_pad[..draw.draw_constants.len()].copy_from_slice(draw.draw_constants);
                upload_dynamic_cb(&dc, &draw_constants_cb, &cb_pad)?;

                let mut vb_handles: [Option<ID3D11Buffer>; MAX_SCENE3D_VERTEX_SLOTS] =
                    [const { None }; MAX_SCENE3D_VERTEX_SLOTS];
                let mut vb_strides = [0u32; MAX_SCENE3D_VERTEX_SLOTS];
                for &(slot, buf_id) in draw.vertex_buffers {
                    let s = slot as usize;
                    let buf = self
                        .scene3d
                        .buffers
                        .get(&buf_id)
                        .ok_or(FfiError::Backend("unknown scene3d vertex buffer"))?;
                    vb_handles[s] = Some(buf.buf.clone());
                    vb_strides[s] = pipe.slot_strides[s];
                }

                let cbs: [Option<ID3D11Buffer>; 3] = [
                    draw.frame_uniform
                        .and_then(|id| self.scene3d.buffers.get(&id).map(|b| b.buf.clone())),
                    draw.material_uniform
                        .and_then(|id| self.scene3d.buffers.get(&id).map(|b| b.buf.clone())),
                    Some(draw_constants_cb.clone()),
                ];

                let mut srvs: [Option<ID3D11ShaderResourceView>; SCENE3D_SRV_SLOTS] =
                    [const { None }; SCENE3D_SRV_SLOTS];
                for &(slot, atlas_id) in draw.textures {
                    let srv = self
                        .atlases
                        .iter()
                        .find(|(_, _, d)| d.id == atlas_id)
                        .map(|(_, s, _)| s.clone())
                        .ok_or(FfiError::UnknownAtlas(atlas_id))?;
                    srvs[slot as usize] = Some(srv);
                }
                for &(slot, sb_id) in draw.storage_buffers {
                    let srv = self
                        .scene3d
                        .buffers
                        .get(&sb_id)
                        .and_then(|b| b.srv.clone())
                        .ok_or(FfiError::Backend("unknown scene3d storage buffer"))?;
                    srvs[8 + slot as usize] = Some(srv);
                }

                let index_binding = draw
                    .index_buffer
                    .map(|(ib_id, fmt)| -> Result<_, FfiError> {
                        let ib = self
                            .scene3d
                            .buffers
                            .get(&ib_id)
                            .map(|b| b.buf.clone())
                            .ok_or(FfiError::Backend("unknown scene3d index buffer"))?;
                        let dxgi_fmt = match fmt {
                            IndexFormat::Uint16 => DXGI_FORMAT_R16_UINT,
                            IndexFormat::Uint32 => DXGI_FORMAT_R32_UINT,
                        };
                        Ok((ib, dxgi_fmt))
                    })
                    .transpose()?;

                // SAFETY: all pipeline states, shaders, buffers, and SRVs are live and validated;
                // non-aliasing with the active RTV was verified in `validate_scene3d_draw`.
                unsafe {
                    dc.IASetInputLayout(pipe.input_layout.as_ref());
                    dc.IASetVertexBuffers(
                        0,
                        MAX_SCENE3D_VERTEX_SLOTS as u32,
                        Some(vb_handles.as_ptr()),
                        Some(vb_strides.as_ptr()),
                        Some(ZERO_U32_4.as_ptr()),
                    );
                    dc.VSSetShader(&pipe.vs, None);
                    dc.PSSetShader(&pipe.ps, None);
                    dc.RSSetState(&pipe.rasterizer);
                    dc.OMSetDepthStencilState(&pipe.depth_stencil, 0);
                    dc.OMSetBlendState(&pipe.blend, Some(&[0.0; 4]), u32::MAX);
                    dc.VSSetConstantBuffers(0, Some(&cbs));
                    dc.PSSetConstantBuffers(0, Some(&cbs));
                    dc.VSSetShaderResources(0, Some(&srvs));
                    dc.PSSetShaderResources(0, Some(&srvs));

                    if let Some((ib, dxgi_idx_fmt)) = index_binding.as_ref() {
                        dc.IASetIndexBuffer(ib, *dxgi_idx_fmt, 0);
                        dc.DrawIndexedInstanced(
                            draw.vertex_or_index_count,
                            draw.instance_count,
                            draw.first_vertex_or_index,
                            draw.vertex_offset,
                            0,
                        );
                    } else {
                        dc.IASetIndexBuffer(None, DXGI_FORMAT_UNKNOWN, 0);
                        dc.DrawInstanced(
                            draw.vertex_or_index_count,
                            draw.instance_count,
                            draw.first_vertex_or_index,
                            0,
                        );
                    }
                }

                draw_calls = draw_calls.saturating_add(1);
                triangles_submitted = triangles_submitted.saturating_add(draw.triangle_count());
            }
            Ok(())
        })();

        // Always unbind RTV/DSV/IA/SRVs before resolving MSAA or returning to 2D passes.
        unbind_scene3d_state(&dc);

        if draw_res.is_ok()
            && let Some(msaa) = msaa_tex.as_ref()
        {
            // SAFETY: RTVs and SRVs were unbound above; `msaa` (4×) and `color_tex` (1×) share
            // identical dimensions and `dxgi_color_format`.
            unsafe {
                dc.ResolveSubresource(&color_tex, 0, msaa, 0, dxgi_color_format);
            }
        }

        drop(st);
        draw_res?;
        shared.drain_debug_messages()?;

        Ok(Scene3dReceipt {
            draw_calls,
            triangles_submitted,
            resolved_atlas_id: color_atlas_id,
        })
    }
}
