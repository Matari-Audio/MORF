//! Verified 64-bit Windows COM / D3D11 / DXGI / DirectComposition / SDK Layers ABI definitions.
//!
//! Every struct size, alignment, field offset, GUID, constant, and vtable slot index is verified
//! against Windows SDK headers (`d3d11.h`, `d3d11sdklayers.h`, `dxgi.h`, `dxgi1_2.h`,
//! `dxgidebug.h`, `dcomp.h`, `d3dcompiler.h`).

#![allow(non_camel_case_types, non_snake_case)]

use core::ffi::{c_char, c_void};

pub type HRESULT = i32;

// Driver types, feature levels, creation, DLL & FXC flags.
pub const D3D_DRIVER_TYPE_UNKNOWN: u32 = 0;
pub const D3D_DRIVER_TYPE_WARP: u32 = 5;
pub const D3D_FEATURE_LEVEL_11_0: u32 = 0xb000;
pub const D3D11_SDK_VERSION: u32 = 7;
pub const D3D11_CREATE_DEVICE_DEBUG: u32 = 0x2;
pub const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
pub const D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST: u32 = 4;
pub const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
pub const D3DCOMPILE_ENABLE_STRICTNESS: u32 = 1 << 11;
/// `D3DCOMPILE_OPTIMIZATION_LEVEL1` is `0` in `d3dcompiler.h` (safe O1; never O3 `1 << 15`).
pub const D3DCOMPILE_OPTIMIZATION_LEVEL1: u32 = 0;

// D3D11 usage, bind, CPU access, misc, map, views, rasterizer, sampler & blend enums.
pub const D3D11_USAGE_DEFAULT: u32 = 0;
pub const D3D11_USAGE_DYNAMIC: u32 = 2;
pub const D3D11_USAGE_STAGING: u32 = 3;
pub const D3D11_BIND_CONSTANT_BUFFER: u32 = 0x4;
pub const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
pub const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
pub const D3D11_BIND_UNORDERED_ACCESS: u32 = 0x80;
pub const D3D11_CPU_ACCESS_WRITE: u32 = 0x10000;
pub const D3D11_CPU_ACCESS_READ: u32 = 0x20000;
pub const D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS: u32 = 0x20;
pub const D3D11_RESOURCE_MISC_BUFFER_STRUCTURED: u32 = 0x40;
pub const D3D11_MAP_READ: u32 = 1;
pub const D3D11_MAP_WRITE_DISCARD: u32 = 4;
pub const D3D11_SRV_DIMENSION_BUFFER: u32 = 1;
pub const D3D11_SRV_DIMENSION_TEXTURE2D: u32 = 4;
pub const D3D11_SRV_DIMENSION_BUFFEREX: u32 = 11;
pub const D3D11_BUFFEREX_SRV_FLAG_RAW: u32 = 0x1;
pub const D3D11_RTV_DIMENSION_TEXTURE2D: u32 = 4;
pub const D3D11_UAV_DIMENSION_BUFFER: u32 = 1;
pub const D3D11_UAV_DIMENSION_TEXTURE2D: u32 = 4;
pub const D3D11_BUFFER_UAV_FLAG_RAW: u32 = 0x1;
pub const D3D11_FILL_SOLID: u32 = 3;
pub const D3D11_CULL_NONE: u32 = 1;
pub const D3D11_FILTER_MIN_MAG_MIP_LINEAR: u32 = 0x15;
pub const D3D11_TEXTURE_ADDRESS_CLAMP: u32 = 3;
pub const D3D11_COMPARISON_NEVER: u32 = 1;
pub const D3D11_BLEND_ZERO: u32 = 1;
pub const D3D11_BLEND_ONE: u32 = 2;
pub const D3D11_BLEND_INV_SRC_COLOR: u32 = 4;
pub const D3D11_BLEND_SRC_ALPHA: u32 = 5;
pub const D3D11_BLEND_INV_SRC_ALPHA: u32 = 6;
pub const D3D11_BLEND_INV_DEST_ALPHA: u32 = 8;
pub const D3D11_BLEND_DEST_COLOR: u32 = 9;
pub const D3D11_BLEND_OP_ADD: u32 = 1;
pub const D3D11_BLEND_OP_REV_SUBTRACT: u32 = 3;
pub const D3D11_BLEND_OP_MAX: u32 = 5;

// DXGI formats, swapchain, errors & debug RLDO flags.
pub const DXGI_FORMAT_UNKNOWN: u32 = 0;
pub const DXGI_FORMAT_R32G32B32A32_FLOAT: u32 = 2;
pub const DXGI_FORMAT_R16G16B16A16_FLOAT: u32 = 10;
pub const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
pub const DXGI_FORMAT_R8G8B8A8_UNORM_SRGB: u32 = 29;
pub const DXGI_FORMAT_R32_TYPELESS: u32 = 39;
pub const DXGI_FORMAT_R32_FLOAT: u32 = 41;
pub const DXGI_FORMAT_R16_FLOAT: u32 = 54;
pub const DXGI_FORMAT_R8_UNORM: u32 = 61;
pub const DXGI_USAGE_RENDER_TARGET_OUTPUT: u32 = 0x20;
pub const DXGI_SCALING_STRETCH: u32 = 0;
pub const DXGI_SWAP_EFFECT_DISCARD: u32 = 0;
pub const DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL: u32 = 3;
pub const DXGI_ALPHA_MODE_UNSPECIFIED: u32 = 0;
pub const DXGI_ALPHA_MODE_PREMULTIPLIED: u32 = 1;
pub const DXGI_ALPHA_MODE_IGNORE: u32 = 3;
pub const DXGI_MWA_NO_ALT_ENTER: u32 = 0x2;
pub const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 0x2;
pub const DXGI_STATUS_OCCLUDED: HRESULT = 0x087A_0001;
pub const GWL_STYLE: i32 = -16;
pub const WS_CHILD: u32 = 0x4000_0000;
pub const DXGI_ERROR_DEVICE_REMOVED: HRESULT = 0x887A_0005u32 as i32;
pub const DXGI_ERROR_DEVICE_HUNG: HRESULT = 0x887A_0006u32 as i32;
pub const DXGI_ERROR_DEVICE_RESET: HRESULT = 0x887A_0007u32 as i32;
pub const DXGI_ERROR_DRIVER_INTERNAL_ERROR: HRESULT = 0x887A_0020u32 as i32;
pub const DXGI_ERROR_SDK_COMPONENT_MISSING: HRESULT = 0x887A_002Du32 as i32;
pub const D3D11_RLDO_DETAIL: u32 = 0x2;
pub const D3D11_RLDO_IGNORE_INTERNAL: u32 = 0x4;
pub const DXGI_DEBUG_RLO_DETAIL: u32 = 0x2;
pub const DXGI_DEBUG_RLO_IGNORE_INTERNAL: u32 = 0x4;

/// Dynamic constant buffer payload size (32 B = 2 × 16 B, required multiple of 16 on FL 11_0).
pub const PUSH_CB_BYTES: u32 = 32;
/// Compute push-constant dynamic constant buffer size (`MAX_COMPUTE_PUSH_BYTES`, multiple of 16).
pub const COMPUTE_PUSH_CB_BYTES: u32 = 128;
/// Rotating dynamic constant buffer count in the FL 11_0 ring.
pub const CB_RING_LEN: usize = 8;

// Verified COM GUIDs.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

pub const IID_IDXGIFACTORY1: Guid = Guid(
    0x770a_ae78,
    0xf26f,
    0x4dba,
    [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
);
pub const IID_IDXGIFACTORY2: Guid = Guid(
    0x50c8_3a1c,
    0xe072,
    0x4c48,
    [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
);
pub const IID_IDXGIDEVICE: Guid = Guid(
    0x54ec_77fa,
    0x1377,
    0x44e6,
    [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
);
pub const IID_IDXGISWAPCHAIN1: Guid = Guid(
    0x790a_45f7,
    0x0d42,
    0x4876,
    [0x98, 0x3a, 0x0a, 0x55, 0xcf, 0xe6, 0xf4, 0xaa],
);
pub const IID_IDXGIDEBUG: Guid = Guid(
    0x119e_7452,
    0xde9e,
    0x40fe,
    [0x88, 0x06, 0x88, 0xf9, 0x0c, 0x12, 0xb4, 0x41],
);
pub const DXGI_DEBUG_ALL: Guid = Guid(
    0xe48a_e283,
    0xda80,
    0x490b,
    [0x87, 0xe6, 0x43, 0xe9, 0xa9, 0xcf, 0xda, 0x08],
);
pub const IID_ID3D11TEXTURE2D: Guid = Guid(
    0x6f15_aaf2,
    0xd208,
    0x4e89,
    [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
);
pub const IID_ID3D11DEBUG: Guid = Guid(
    0x79cf_2233,
    0x7536,
    0x4948,
    [0x9d, 0x36, 0x1e, 0x46, 0x92, 0xdc, 0x57, 0x60],
);
pub const IID_ID3D11INFOQUEUE: Guid = Guid(
    0x6543_dbb6,
    0x1b48,
    0x42f5,
    [0xab, 0x82, 0xe9, 0x7e, 0xc7, 0x43, 0x26, 0xf6],
);
pub const IID_ID3D10MULTITHREAD: Guid = Guid(
    0x9b7e_4e00,
    0x342c,
    0x4106,
    [0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0],
);
pub const IID_IDCOMPOSITIONDEVICE: Guid = Guid(
    0xc37e_a93a,
    0xe7aa,
    0x450d,
    [0xb1, 0x6f, 0x97, 0x46, 0xcb, 0x04, 0x07, 0xf3],
);

// Verified COM vtable slot indices (checked against Windows SDK headers).
pub const SLOT_IUNKNOWN_QI: usize = 0;
pub const SLOT_IUNKNOWN_RELEASE: usize = 2;
pub const SLOT_BLOB_PTR: usize = 3;
pub const SLOT_BLOB_SIZE: usize = 4;
pub const SLOT_FACTORY_MWA: usize = 8;
pub const SLOT_FACTORY_CREATE_SC: usize = 10;
pub const SLOT_FACTORY1_ENUM_ADAPTERS1: usize = 12;
pub const SLOT_FACTORY2_CREATE_SC_HWND: usize = 15;
pub const SLOT_FACTORY2_CREATE_SC_COMP: usize = 24;
pub const SLOT_ADAPTER_CHECK_IFACE: usize = 9;
pub const SLOT_ADAPTER1_GET_DESC1: usize = 10;
pub const SLOT_SC_PRESENT: usize = 8;
pub const SLOT_SC_GET_BUFFER: usize = 9;
pub const SLOT_SC_RESIZE_BUFFERS: usize = 13;
pub const SLOT_SC1_PRESENT1: usize = 22;
pub const SLOT_DXGIDEBUG_REPORT_LIVE: usize = 3;
pub const SLOT_DEV_CREATE_BUFFER: usize = 3;
pub const SLOT_DEV_CREATE_TEX2D: usize = 5;
pub const SLOT_DEV_CREATE_SRV: usize = 7;
pub const SLOT_DEV_CREATE_UAV: usize = 8;
pub const SLOT_DEV_CREATE_RTV: usize = 9;
pub const SLOT_DEV_CREATE_VS: usize = 12;
pub const SLOT_DEV_CREATE_PS: usize = 15;
pub const SLOT_DEV_CREATE_CS: usize = 18;
pub const SLOT_DEV_CREATE_BLEND: usize = 20;
pub const SLOT_DEV_CREATE_RAST: usize = 22;
pub const SLOT_DEV_CREATE_SAMPLER: usize = 23;
pub const SLOT_DEV_REMOVED_REASON: usize = 39;
pub const SLOT_D3D11DEBUG_REPORT_LIVE: usize = 10;
pub const SLOT_INFOQ_CLEAR: usize = 4;
pub const SLOT_INFOQ_GET_MSG: usize = 5;
pub const SLOT_INFOQ_NUM_STORED: usize = 8;
pub const SLOT_D3D10MT_SET_PROTECTED: usize = 5;
pub const SLOT_DCOMP_DEV_COMMIT: usize = 3;
pub const SLOT_DCOMP_DEV_CREATE_TARGET: usize = 6;
pub const SLOT_DCOMP_DEV_CREATE_VISUAL: usize = 7;
pub const SLOT_DCOMP_TARGET_SET_ROOT: usize = 3;
pub const SLOT_DCOMP_VISUAL_SET_CONTENT: usize = 15;

// Verified #[repr(C)] structs.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct D3D11_RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_VIEWPORT {
    pub TopLeftX: f32,
    pub TopLeftY: f32,
    pub Width: f32,
    pub Height: f32,
    pub MinDepth: f32,
    pub MaxDepth: f32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct D3D11_BOX {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_BUFFER_DESC {
    pub ByteWidth: u32,
    pub Usage: u32,
    pub BindFlags: u32,
    pub CPUAccessFlags: u32,
    pub MiscFlags: u32,
    pub StructureByteStride: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_TEXTURE2D_DESC {
    pub Width: u32,
    pub Height: u32,
    pub MipLevels: u32,
    pub ArraySize: u32,
    pub Format: u32,
    pub SampleCount: u32,
    pub SampleQuality: u32,
    pub Usage: u32,
    pub BindFlags: u32,
    pub CPUAccessFlags: u32,
    pub MiscFlags: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_SUBRESOURCE_DATA {
    pub pSysMem: *const c_void,
    pub SysMemPitch: u32,
    pub SysMemSlicePitch: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_MAPPED_SUBRESOURCE {
    pub pData: *mut c_void,
    pub RowPitch: u32,
    pub DepthPitch: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_SHADER_RESOURCE_VIEW_DESC {
    pub Format: u32,
    pub ViewDimension: u32,
    pub Data: [u32; 4],
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_UNORDERED_ACCESS_VIEW_DESC {
    pub Format: u32,
    pub ViewDimension: u32,
    pub Data: [u32; 3],
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_RENDER_TARGET_VIEW_DESC {
    pub Format: u32,
    pub ViewDimension: u32,
    pub Data: [u32; 3],
}
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct D3D11_RENDER_TARGET_BLEND_DESC {
    pub BlendEnable: i32,
    pub SrcBlend: u32,
    pub DestBlend: u32,
    pub BlendOp: u32,
    pub SrcBlendAlpha: u32,
    pub DestBlendAlpha: u32,
    pub BlendOpAlpha: u32,
    pub RenderTargetWriteMask: u8,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_BLEND_DESC {
    pub AlphaToCoverageEnable: i32,
    pub IndependentBlendEnable: i32,
    pub RenderTarget: [D3D11_RENDER_TARGET_BLEND_DESC; 8],
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_RASTERIZER_DESC {
    pub FillMode: u32,
    pub CullMode: u32,
    pub FrontCounterClockwise: i32,
    pub DepthBias: i32,
    pub DepthBiasClamp: f32,
    pub SlopeScaledDepthBias: f32,
    pub DepthClipEnable: i32,
    pub ScissorEnable: i32,
    pub MultisampleEnable: i32,
    pub AntialiasedLineEnable: i32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_SAMPLER_DESC {
    pub Filter: u32,
    pub AddressU: u32,
    pub AddressV: u32,
    pub AddressW: u32,
    pub MipLODBias: f32,
    pub MaxAnisotropy: u32,
    pub ComparisonFunc: u32,
    pub BorderColor: [f32; 4],
    pub MinLOD: f32,
    pub MaxLOD: f32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D11_MESSAGE {
    pub Category: u32,
    pub Severity: u32,
    pub ID: u32,
    pub pDescription: *const c_char,
    pub DescriptionByteLength: usize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct D3D_SHADER_MACRO {
    pub Name: *const c_char,
    pub Definition: *const c_char,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DXGI_ADAPTER_DESC1 {
    pub Description: [u16; 128],
    pub VendorId: u32,
    pub DeviceId: u32,
    pub SubSysId: u32,
    pub Revision: u32,
    pub DedicatedVideoMemory: usize,
    pub DedicatedSystemMemory: usize,
    pub SharedSystemMemory: usize,
    pub AdapterLuidLow: u32,
    pub AdapterLuidHigh: i32,
    pub Flags: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DXGI_SWAP_CHAIN_DESC1 {
    pub Width: u32,
    pub Height: u32,
    pub Format: u32,
    pub Stereo: i32,
    pub SampleCount: u32,
    pub SampleQuality: u32,
    pub BufferUsage: u32,
    pub BufferCount: u32,
    pub Scaling: u32,
    pub SwapEffect: u32,
    pub AlphaMode: u32,
    pub Flags: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DXGI_SWAP_CHAIN_DESC {
    pub Width: u32,
    pub Height: u32,
    pub RefreshNum: u32,
    pub RefreshDen: u32,
    pub Format: u32,
    pub ScanlineOrdering: u32,
    pub Scaling: u32,
    pub SampleCount: u32,
    pub SampleQuality: u32,
    pub BufferUsage: u32,
    pub BufferCount: u32,
    pub OutputWindow: *mut c_void,
    pub Windowed: i32,
    pub SwapEffect: u32,
    pub Flags: u32,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DXGI_PRESENT_PARAMETERS {
    pub DirtyRectsCount: u32,
    pub pDirtyRects: *const D3D11_RECT,
    pub pScrollRect: *const D3D11_RECT,
    pub pScrollOffset: *const [i32; 2],
}

// Verified ID3D11DeviceContext COM vtable (slots 0..=111).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ID3D11DeviceContext {
    pub lp_vtbl: *const ID3D11DeviceContextVtbl,
}
pub type Dc = *mut ID3D11DeviceContext;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ID3D11DeviceContextVtbl {
    pub _base: [*const c_void; 7],
    pub VSSetConstantBuffers: unsafe extern "system" fn(Dc, u32, u32, *const *mut c_void),
    pub PSSetShaderResources: unsafe extern "system" fn(Dc, u32, u32, *const *mut c_void),
    pub PSSetShader: unsafe extern "system" fn(Dc, *mut c_void, *const *mut c_void, u32),
    pub PSSetSamplers: unsafe extern "system" fn(Dc, u32, u32, *const *mut c_void),
    pub VSSetShader: unsafe extern "system" fn(Dc, *mut c_void, *const *mut c_void, u32),
    pub _draw_indexed_draw: [*const c_void; 2],
    pub Map: unsafe extern "system" fn(
        Dc,
        *mut c_void,
        u32,
        u32,
        u32,
        *mut D3D11_MAPPED_SUBRESOURCE,
    ) -> HRESULT,
    pub Unmap: unsafe extern "system" fn(Dc, *mut c_void, u32),
    pub PSSetConstantBuffers: unsafe extern "system" fn(Dc, u32, u32, *const *mut c_void),
    pub _ia_buffers: [*const c_void; 4],
    pub DrawInstanced: unsafe extern "system" fn(Dc, u32, u32, u32, u32),
    pub _gs: [*const c_void; 2],
    pub IASetPrimitiveTopology: unsafe extern "system" fn(Dc, u32),
    pub VSSetShaderResources: unsafe extern "system" fn(Dc, u32, u32, *const *mut c_void),
    pub _vs_samp_pred: [*const c_void; 7],
    pub OMSetRenderTargets: unsafe extern "system" fn(Dc, u32, *const *mut c_void, *mut c_void),
    pub _om_uav: *const c_void,
    pub OMSetBlendState: unsafe extern "system" fn(Dc, *mut c_void, *const [f32; 4], u32),
    pub _om_ds_so: [*const c_void; 5],
    pub Dispatch: unsafe extern "system" fn(Dc, u32, u32, u32),
    pub _dispatch_indirect: *const c_void,
    pub RSSetState: unsafe extern "system" fn(Dc, *mut c_void),
    pub RSSetViewports: unsafe extern "system" fn(Dc, u32, *const D3D11_VIEWPORT),
    pub RSSetScissorRects: unsafe extern "system" fn(Dc, u32, *const D3D11_RECT),
    pub CopySubresourceRegion: unsafe extern "system" fn(
        Dc,
        *mut c_void,
        u32,
        u32,
        u32,
        u32,
        *mut c_void,
        u32,
        *const D3D11_BOX,
    ),
    pub CopyResource: unsafe extern "system" fn(Dc, *mut c_void, *mut c_void),
    pub UpdateSubresource:
        unsafe extern "system" fn(Dc, *mut c_void, u32, *const D3D11_BOX, *const c_void, u32, u32),
    pub _copy_struct_count: *const c_void,
    pub ClearRenderTargetView: unsafe extern "system" fn(Dc, *mut c_void, *const [f32; 4]),
    pub _clear_uav_uint: *const c_void,
    pub ClearUnorderedAccessViewFloat: unsafe extern "system" fn(Dc, *mut c_void, *const [f32; 4]),
    pub _mid_cs: [*const c_void; 14],
    pub CSSetShaderResources: unsafe extern "system" fn(Dc, u32, u32, *const *mut c_void),
    pub CSSetUnorderedAccessViews:
        unsafe extern "system" fn(Dc, u32, u32, *const *mut c_void, *const u32),
    pub CSSetShader: unsafe extern "system" fn(Dc, *mut c_void, *const *mut c_void, u32),
    pub _cs_samplers: *const c_void,
    pub CSSetConstantBuffers: unsafe extern "system" fn(Dc, u32, u32, *const *mut c_void),
    pub _tail: [*const c_void; 38],
    pub ClearState: unsafe extern "system" fn(Dc),
    pub Flush: unsafe extern "system" fn(Dc),
}

pub const NULL_SRVS_16: [*mut c_void; 16] = [core::ptr::null_mut(); 16];
pub const NULL_SRVS_9: [*mut c_void; 9] = [core::ptr::null_mut(); 9];
pub const NULL_SRVS_4: [*mut c_void; 4] = [core::ptr::null_mut(); 4];
pub const NULL_UAVS_8: [*mut c_void; 8] = [core::ptr::null_mut(); 8];
pub const NULL_CBS_1: [*mut c_void; 1] = [core::ptr::null_mut(); 1];
pub const NULL_RTVS_1: [*mut c_void; 1] = [core::ptr::null_mut(); 1];

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn windows_x64_d3d11_dxgi_struct_layouts_match_sdk_headers() {
        assert_eq!((size_of::<D3D11_RECT>(), align_of::<D3D11_RECT>()), (16, 4));
        assert_eq!(
            (size_of::<D3D11_VIEWPORT>(), align_of::<D3D11_VIEWPORT>()),
            (24, 4)
        );
        assert_eq!((size_of::<D3D11_BOX>(), align_of::<D3D11_BOX>()), (24, 4));
        assert_eq!(
            (
                size_of::<D3D11_BUFFER_DESC>(),
                align_of::<D3D11_BUFFER_DESC>()
            ),
            (24, 4)
        );
        assert_eq!(
            (
                size_of::<D3D11_TEXTURE2D_DESC>(),
                align_of::<D3D11_TEXTURE2D_DESC>()
            ),
            (44, 4)
        );
        assert_eq!(
            (
                size_of::<D3D11_SUBRESOURCE_DATA>(),
                align_of::<D3D11_SUBRESOURCE_DATA>()
            ),
            (16, 8)
        );
        assert_eq!(
            (
                size_of::<D3D11_MAPPED_SUBRESOURCE>(),
                align_of::<D3D11_MAPPED_SUBRESOURCE>()
            ),
            (16, 8)
        );
        assert_eq!(
            (
                size_of::<D3D11_SHADER_RESOURCE_VIEW_DESC>(),
                align_of::<D3D11_SHADER_RESOURCE_VIEW_DESC>()
            ),
            (24, 4)
        );
        assert_eq!(
            (
                size_of::<D3D11_UNORDERED_ACCESS_VIEW_DESC>(),
                align_of::<D3D11_UNORDERED_ACCESS_VIEW_DESC>()
            ),
            (20, 4)
        );
        assert_eq!(
            (
                size_of::<D3D11_RENDER_TARGET_VIEW_DESC>(),
                align_of::<D3D11_RENDER_TARGET_VIEW_DESC>()
            ),
            (20, 4)
        );
        assert_eq!(
            (
                size_of::<D3D11_RENDER_TARGET_BLEND_DESC>(),
                align_of::<D3D11_RENDER_TARGET_BLEND_DESC>()
            ),
            (32, 4)
        );
        assert_eq!(
            (
                size_of::<D3D11_BLEND_DESC>(),
                align_of::<D3D11_BLEND_DESC>()
            ),
            (264, 4)
        );
        assert_eq!(
            (
                size_of::<D3D11_RASTERIZER_DESC>(),
                align_of::<D3D11_RASTERIZER_DESC>()
            ),
            (40, 4)
        );
        assert_eq!(
            (
                size_of::<D3D11_SAMPLER_DESC>(),
                align_of::<D3D11_SAMPLER_DESC>()
            ),
            (52, 4)
        );
        assert_eq!(
            (size_of::<D3D11_MESSAGE>(), align_of::<D3D11_MESSAGE>()),
            (32, 8)
        );
        assert_eq!(
            (
                offset_of!(D3D11_MESSAGE, pDescription),
                offset_of!(D3D11_MESSAGE, DescriptionByteLength)
            ),
            (16, 24)
        );
        assert_eq!(
            (
                size_of::<D3D_SHADER_MACRO>(),
                align_of::<D3D_SHADER_MACRO>()
            ),
            (16, 8)
        );
        assert_eq!(
            (
                size_of::<DXGI_ADAPTER_DESC1>(),
                align_of::<DXGI_ADAPTER_DESC1>()
            ),
            (312, 8)
        );
        assert_eq!(
            [
                offset_of!(DXGI_ADAPTER_DESC1, VendorId),
                offset_of!(DXGI_ADAPTER_DESC1, DedicatedVideoMemory),
                offset_of!(DXGI_ADAPTER_DESC1, AdapterLuidLow),
                offset_of!(DXGI_ADAPTER_DESC1, AdapterLuidHigh),
                offset_of!(DXGI_ADAPTER_DESC1, Flags)
            ],
            [256, 272, 296, 300, 304]
        );
        assert_eq!(
            (
                size_of::<DXGI_SWAP_CHAIN_DESC1>(),
                align_of::<DXGI_SWAP_CHAIN_DESC1>()
            ),
            (48, 4)
        );
        assert_eq!(
            (
                size_of::<DXGI_SWAP_CHAIN_DESC>(),
                align_of::<DXGI_SWAP_CHAIN_DESC>()
            ),
            (72, 8)
        );
        assert_eq!(offset_of!(DXGI_SWAP_CHAIN_DESC, OutputWindow), 48);
        assert_eq!(
            (
                size_of::<DXGI_PRESENT_PARAMETERS>(),
                align_of::<DXGI_PRESENT_PARAMETERS>()
            ),
            (32, 8)
        );
        assert_eq!(
            [
                offset_of!(DXGI_PRESENT_PARAMETERS, DirtyRectsCount),
                offset_of!(DXGI_PRESENT_PARAMETERS, pDirtyRects),
                offset_of!(DXGI_PRESENT_PARAMETERS, pScrollRect),
                offset_of!(DXGI_PRESENT_PARAMETERS, pScrollOffset)
            ],
            [0, 8, 16, 24]
        );
    }

    #[test]
    fn windows_x64_device_context_vtable_slots_match_d3d11_h() {
        let p = size_of::<usize>();
        assert_eq!(
            [
                offset_of!(ID3D11DeviceContextVtbl, VSSetConstantBuffers),
                offset_of!(ID3D11DeviceContextVtbl, PSSetShaderResources),
                offset_of!(ID3D11DeviceContextVtbl, PSSetShader),
                offset_of!(ID3D11DeviceContextVtbl, PSSetSamplers),
                offset_of!(ID3D11DeviceContextVtbl, VSSetShader),
                offset_of!(ID3D11DeviceContextVtbl, Map),
                offset_of!(ID3D11DeviceContextVtbl, Unmap),
                offset_of!(ID3D11DeviceContextVtbl, PSSetConstantBuffers),
                offset_of!(ID3D11DeviceContextVtbl, DrawInstanced),
                offset_of!(ID3D11DeviceContextVtbl, IASetPrimitiveTopology),
                offset_of!(ID3D11DeviceContextVtbl, VSSetShaderResources),
                offset_of!(ID3D11DeviceContextVtbl, OMSetRenderTargets),
                offset_of!(ID3D11DeviceContextVtbl, OMSetBlendState),
                offset_of!(ID3D11DeviceContextVtbl, Dispatch),
                offset_of!(ID3D11DeviceContextVtbl, RSSetState),
                offset_of!(ID3D11DeviceContextVtbl, RSSetViewports),
                offset_of!(ID3D11DeviceContextVtbl, RSSetScissorRects),
                offset_of!(ID3D11DeviceContextVtbl, CopySubresourceRegion),
                offset_of!(ID3D11DeviceContextVtbl, CopyResource),
                offset_of!(ID3D11DeviceContextVtbl, UpdateSubresource),
                offset_of!(ID3D11DeviceContextVtbl, ClearRenderTargetView),
                offset_of!(ID3D11DeviceContextVtbl, ClearUnorderedAccessViewFloat),
                offset_of!(ID3D11DeviceContextVtbl, CSSetShaderResources),
                offset_of!(ID3D11DeviceContextVtbl, CSSetUnorderedAccessViews),
                offset_of!(ID3D11DeviceContextVtbl, CSSetShader),
                offset_of!(ID3D11DeviceContextVtbl, CSSetConstantBuffers),
                offset_of!(ID3D11DeviceContextVtbl, ClearState),
                offset_of!(ID3D11DeviceContextVtbl, Flush),
            ],
            [
                7, 8, 9, 10, 11, 14, 15, 16, 21, 24, 25, 33, 35, 41, 43, 44, 45, 46, 47, 48, 50,
                52, 67, 68, 69, 71, 110, 111
            ]
            .map(|s| s * p),
        );
    }
}
