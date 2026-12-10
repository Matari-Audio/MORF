//! Raw C-ABI Direct3D 12 COM vtable FFI executor & device (zero external dependencies).
#![allow(non_camel_case_types, non_snake_case)]

use crate::{POST_HLSL_SRC, QUAD_HLSL_SRC, STROKE_HLSL_SRC};
#[cfg(target_os = "windows")]
use crate::effects;
use core::ffi::{c_char, c_void};
use morf_hal_core::atlas::{AtlasFormat, AtlasTextureDesc, AtlasUploadDesc};
#[cfg(target_os = "windows")]
use morf_hal_core::atlas::AtlasTextureId;
#[cfg(target_os = "windows")]
use morf_hal_core::effects::{GpuFrameEffects, GpuLayer};
use morf_hal_core::ffi::{
    DrawCall, FfiError, FfiExecutor, PipelineId, RenderPassDesc, ScissorRect, SurfaceId,
    copy_staging, stage_atlas_rows, validate_pass_dims, validate_scissor_i32,
};
#[cfg(target_os = "windows")]
use morf_hal_core::ffi::{
    DispatchStats, GpuShader, NativeSurface, PresentAges, PresentConfig, dispatch_stream,
    f16_to_f32,
};
use morf_hal_core::{BackdropBarrier, BlendMode, StrokeDraw};
#[cfg(target_os = "windows")]
use morf_hal_core::{
    AdapterFilter, AdapterInfo, CommandStream, DeviceType, FallbackReason, GpuCommand,
    HardwareSelection,
};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub type HRESULT = i32;
pub const D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST: u32 = 4;
/// Number of frames kept in flight simultaneously (1:1 with `TripleRingBuffer`).
pub const FRAMES_IN_FLIGHT: usize = 3;
/// Per-slot atlas staging capacity in bytes (disjoint slice per [`FRAMES_IN_FLIGHT`] slot).
pub const ATLAS_STAGING_BYTES: usize = 20 << 20;
/// `D3D12_TEXTURE_DATA_PITCH_ALIGNMENT` / `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
pub const PITCH_ALIGN: usize = 256;
pub const PLACEMENT_ALIGN: usize = 512;
pub const STATE_COMMON: u32 = 0;
pub const STATE_RENDER_TARGET: u32 = 0x4;
pub const STATE_NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
pub const STATE_PIXEL_SHADER_RESOURCE: u32 = 0x80;
pub const STATE_ALL_SHADER_RESOURCE: u32 = STATE_NON_PIXEL_SHADER_RESOURCE | STATE_PIXEL_SHADER_RESOURCE;
pub const STATE_COPY_DEST: u32 = 0x400;
pub const STATE_COPY_SOURCE: u32 = 0x800;
pub const STATE_GENERIC_READ: u32 = 0x1 | 0x2 | 0x40 | 0x80 | 0x200 | 0x800;

pub const DXGI_FORMAT_R32G32B32A32_FLOAT: u32 = 2;
pub const DXGI_FORMAT_R16G16B16A16_FLOAT: u32 = 10;
pub const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
pub const DXGI_FORMAT_R8G8B8A8_UNORM_SRGB: u32 = 29;
pub const DXGI_FORMAT_R32_FLOAT: u32 = 41;
pub const DXGI_FORMAT_R16_FLOAT: u32 = 54;
pub const DXGI_FORMAT_R8_UNORM: u32 = 61;

pub const DXGI_ERROR_DEVICE_REMOVED: HRESULT = 0x887A_0005u32 as i32;
pub const DXGI_ERROR_DEVICE_HUNG: HRESULT = 0x887A_0006u32 as i32;
pub const DXGI_ERROR_DEVICE_RESET: HRESULT = 0x887A_0007u32 as i32;
pub const DXGI_ERROR_DRIVER_INTERNAL_ERROR: HRESULT = 0x887A_0020u32 as i32;
pub const DXGI_PRESENT_ALLOW_TEARING: u32 = 0x200;
pub const DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING: u32 = 0x800;
pub const DXGI_MWA_NO_ALT_ENTER: u32 = 0x2;
pub const DXGI_FEATURE_PRESENT_ALLOW_TEARING: u32 = 0;

// =================================================================================================
// Audited 64-bit MSVC COM / Win32 ABI Structs (verified against Windows SDK d3d12.h & dxgi1_4.h)
// =================================================================================================

#[repr(C)] #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct D3D12_RECT { pub left: i32, pub top: i32, pub right: i32, pub bottom: i32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_VIEWPORT { pub TopLeftX: f32, pub TopLeftY: f32, pub Width: f32, pub Height: f32, pub MinDepth: f32, pub MaxDepth: f32 }
#[repr(C)] #[derive(Debug, Clone, Copy, Default)] pub struct D3D12_CPU_DESCRIPTOR_HANDLE { pub ptr: usize }
#[repr(C)] #[derive(Debug, Clone, Copy, Default)] pub struct D3D12_GPU_DESCRIPTOR_HANDLE { pub ptr: u64 }
#[repr(C)] #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct D3D12_SUBRESOURCE_FOOTPRINT { pub Format: u32, pub Width: u32, pub Height: u32, pub Depth: u32, pub RowPitch: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct D3D12_PLACED_SUBRESOURCE_FOOTPRINT { pub Offset: u64, pub Footprint: D3D12_SUBRESOURCE_FOOTPRINT }
/// `D3D12_TEXTURE_COPY_LOCATION`; for `Type == 0` (SUBRESOURCE_INDEX) the union's `u32`
/// index aliases the low 32 bits of `PlacedFootprint.Offset` (little-endian).
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_TEXTURE_COPY_LOCATION { pub pResource: *mut c_void, pub Type: u32, pub PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_BOX { pub left: u32, pub top: u32, pub front: u32, pub right: u32, pub bottom: u32, pub back: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_RESOURCE_TRANSITION_BARRIER { pub pResource: *mut c_void, pub Subresource: u32, pub StateBefore: u32, pub StateAfter: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_RESOURCE_BARRIER { pub Type: u32, pub Flags: u32, pub Transition: D3D12_RESOURCE_TRANSITION_BARRIER }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D_SHADER_MACRO { pub Name: *const c_char, pub Definition: *const c_char }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct DXGI_ADAPTER_DESC1 { pub Description: [u16; 128], pub VendorId: u32, pub DeviceId: u32, pub SubSysId: u32, pub Revision: u32, pub DedicatedVideoMemory: usize, pub DedicatedSystemMemory: usize, pub SharedSystemMemory: usize, pub AdapterLuidLow: u32, pub AdapterLuidHigh: i32, pub Flags: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_COMMAND_QUEUE_DESC { pub Type: u32, pub Priority: i32, pub Flags: u32, pub NodeMask: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_DESCRIPTOR_HEAP_DESC { pub Type: u32, pub NumDescriptors: u32, pub Flags: u32, pub NodeMask: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_HEAP_PROPERTIES { pub Type: u32, pub CPUPageProperty: u32, pub MemoryPoolPreference: u32, pub CreationNodeMask: u32, pub VisibleNodeMask: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_RESOURCE_DESC { pub Dimension: u32, pub Alignment: u64, pub Width: u64, pub Height: u32, pub DepthOrArraySize: u16, pub MipLevels: u16, pub Format: u32, pub SampleCount: u32, pub SampleQuality: u32, pub Layout: u32, pub Flags: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_CLEAR_VALUE { pub Format: u32, pub Color: [f32; 4] }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_RANGE { pub Begin: usize, pub End: usize }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_DESCRIPTOR_RANGE { pub RangeType: u32, pub NumDescriptors: u32, pub BaseShaderRegister: u32, pub RegisterSpace: u32, pub OffsetInDescriptorsFromTableStart: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_ROOT_CONSTANTS { pub ShaderRegister: u32, pub RegisterSpace: u32, pub Num32BitValues: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_ROOT_DESCRIPTOR_TABLE { pub NumDescriptorRanges: u32, pub pDescriptorRanges: *const D3D12_DESCRIPTOR_RANGE }
#[repr(C)] #[derive(Clone, Copy)] pub union D3D12_ROOT_PARAMETER_UNION { pub DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE, pub Constants: D3D12_ROOT_CONSTANTS }
impl core::fmt::Debug for D3D12_ROOT_PARAMETER_UNION {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.write_str("D3D12_ROOT_PARAMETER_UNION(..)") }
}
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_ROOT_PARAMETER { pub ParameterType: u32, pub u: D3D12_ROOT_PARAMETER_UNION, pub ShaderVisibility: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_STATIC_SAMPLER_DESC { pub Filter: u32, pub AddressU: u32, pub AddressV: u32, pub AddressW: u32, pub MipLODBias: f32, pub MaxAnisotropy: u32, pub ComparisonFunc: u32, pub BorderColor: u32, pub MinLOD: f32, pub MaxLOD: f32, pub ShaderRegister: u32, pub RegisterSpace: u32, pub ShaderVisibility: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_ROOT_SIGNATURE_DESC { pub NumParameters: u32, pub pParameters: *const D3D12_ROOT_PARAMETER, pub NumStaticSamplers: u32, pub pStaticSamplers: *const D3D12_STATIC_SAMPLER_DESC, pub Flags: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_SHADER_BYTECODE { pub pShaderBytecode: *const c_void, pub BytecodeLength: usize }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_STREAM_OUTPUT_DESC { pub pSODeclaration: *const c_void, pub NumEntries: u32, pub pBufferStrides: *const u32, pub NumStrides: u32, pub RasterizedStream: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_RENDER_TARGET_BLEND_DESC { pub BlendEnable: i32, pub LogicOpEnable: i32, pub SrcBlend: u32, pub DestBlend: u32, pub BlendOp: u32, pub SrcBlendAlpha: u32, pub DestBlendAlpha: u32, pub BlendOpAlpha: u32, pub LogicOp: u32, pub RenderTargetWriteMask: u8 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_BLEND_DESC { pub AlphaToCoverageEnable: i32, pub IndependentBlendEnable: i32, pub RenderTarget: [D3D12_RENDER_TARGET_BLEND_DESC; 8] }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_RASTERIZER_DESC { pub FillMode: u32, pub CullMode: u32, pub FrontCounterClockwise: i32, pub DepthBias: i32, pub DepthBiasClamp: f32, pub SlopeScaledDepthBias: f32, pub DepthClipEnable: i32, pub MultisampleEnable: i32, pub AntialiasedLineEnable: i32, pub ForcedSampleCount: u32, pub ConservativeRaster: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_DEPTH_STENCILOP_DESC { pub StencilFailOp: u32, pub StencilDepthFailOp: u32, pub StencilPassOp: u32, pub StencilFunc: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_DEPTH_STENCIL_DESC { pub DepthEnable: i32, pub DepthWriteMask: u32, pub DepthFunc: u32, pub StencilEnable: i32, pub StencilReadMask: u8, pub StencilWriteMask: u8, pub FrontFace: D3D12_DEPTH_STENCILOP_DESC, pub BackFace: D3D12_DEPTH_STENCILOP_DESC }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_INPUT_LAYOUT_DESC { pub pInputElementDescs: *const c_void, pub NumElements: u32 }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_CACHED_PIPELINE_STATE { pub pCachedBlob: *const c_void, pub CachedBlobSizeInBytes: usize }
#[repr(C)] #[derive(Debug, Clone, Copy)]
pub struct D3D12_GRAPHICS_PIPELINE_STATE_DESC {
    pub pRootSignature: *mut c_void,
    pub VS: D3D12_SHADER_BYTECODE,
    pub PS: D3D12_SHADER_BYTECODE,
    pub DS: D3D12_SHADER_BYTECODE,
    pub HS: D3D12_SHADER_BYTECODE,
    pub GS: D3D12_SHADER_BYTECODE,
    pub StreamOutput: D3D12_STREAM_OUTPUT_DESC,
    pub BlendState: D3D12_BLEND_DESC,
    pub SampleMask: u32,
    pub RasterizerState: D3D12_RASTERIZER_DESC,
    pub DepthStencilState: D3D12_DEPTH_STENCIL_DESC,
    pub InputLayout: D3D12_INPUT_LAYOUT_DESC,
    pub IBStripCutValue: u32,
    pub PrimitiveTopologyType: u32,
    pub NumRenderTargets: u32,
    pub RTVFormats: [u32; 8],
    pub DSVFormat: u32,
    pub SampleCount: u32,
    pub SampleQuality: u32,
    pub NodeMask: u32,
    pub CachedPSO: D3D12_CACHED_PIPELINE_STATE,
    pub Flags: u32,
}
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_SHADER_RESOURCE_VIEW_DESC { pub Format: u32, pub ViewDimension: u32, pub Shader4ComponentMapping: u32, pub Data: [u64; 3] }
/// `D3D12_RENDER_TARGET_VIEW_DESC` (24 bytes, align 8 due to `D3D12_BUFFER_RTV::FirstElement: u64`).
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct D3D12_RENDER_TARGET_VIEW_DESC { pub Format: u32, pub ViewDimension: u32, pub Data: [u64; 2] }
#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct DXGI_SWAP_CHAIN_DESC1 { pub Width: u32, pub Height: u32, pub Format: u32, pub Stereo: i32, pub SampleCount: u32, pub SampleQuality: u32, pub BufferUsage: u32, pub BufferCount: u32, pub Scaling: u32, pub SwapEffect: u32, pub AlphaMode: u32, pub Flags: u32 }

#[repr(C)] #[derive(Debug, Clone, Copy)] pub struct ID3D12GraphicsCommandList { pub lp_vtbl: *const ID3D12GraphicsCommandListVtbl }
pub type Cl = *mut ID3D12GraphicsCommandList;

/// Verified `ID3D12GraphicsCommandList` COM vtable (slots 0..=48, Windows x64 ABI).
#[repr(C)] #[derive(Debug, Clone, Copy)]
pub struct ID3D12GraphicsCommandListVtbl {
    pub _base: [*const c_void; 9],
    pub Close: unsafe extern "system" fn(Cl) -> HRESULT,
    pub Reset: unsafe extern "system" fn(Cl, *mut c_void, *mut c_void) -> HRESULT,
    pub _clear_state: *const c_void,
    pub DrawInstanced: unsafe extern "system" fn(Cl, u32, u32, u32, u32),
    pub _draw_dispatch: [*const c_void; 2],
    pub CopyBufferRegion: unsafe extern "system" fn(Cl, *mut c_void, u64, *mut c_void, u64, u64),
    pub CopyTextureRegion: unsafe extern "system" fn(Cl, *const D3D12_TEXTURE_COPY_LOCATION, u32, u32, u32, *const D3D12_TEXTURE_COPY_LOCATION, *const D3D12_BOX),
    pub _copy_tiles_resolve: [*const c_void; 3],
    pub IASetPrimitiveTopology: unsafe extern "system" fn(Cl, u32),
    pub RSSetViewports: unsafe extern "system" fn(Cl, u32, *const D3D12_VIEWPORT),
    pub RSSetScissorRects: unsafe extern "system" fn(Cl, u32, *const D3D12_RECT),
    pub _om_blend_stencil: [*const c_void; 2],
    pub SetPipelineState: unsafe extern "system" fn(Cl, *mut c_void),
    pub ResourceBarrier: unsafe extern "system" fn(Cl, u32, *const D3D12_RESOURCE_BARRIER),
    pub _exec_bundle: *const c_void,
    pub SetDescriptorHeaps: unsafe extern "system" fn(Cl, u32, *const *mut c_void),
    pub _set_comp_rs: *const c_void,
    pub SetGraphicsRootSignature: unsafe extern "system" fn(Cl, *mut c_void),
    pub _set_comp_dt: *const c_void,
    pub SetGraphicsRootDescriptorTable: unsafe extern "system" fn(Cl, u32, D3D12_GPU_DESCRIPTOR_HANDLE),
    pub _set_comp_c1: *const c_void,
    pub SetGraphicsRoot32BitConstant: unsafe extern "system" fn(Cl, u32, u32, u32),
    pub _set_comp_cn: *const c_void,
    pub SetGraphicsRoot32BitConstants: unsafe extern "system" fn(Cl, u32, u32, *const c_void, u32),
    pub _root_views_ia_so: [*const c_void; 9],
    pub OMSetRenderTargets: unsafe extern "system" fn(Cl, u32, *const D3D12_CPU_DESCRIPTOR_HANDLE, i32, *const D3D12_CPU_DESCRIPTOR_HANDLE),
    pub _clear_dsv: *const c_void,
    pub ClearRenderTargetView: unsafe extern "system" fn(Cl, D3D12_CPU_DESCRIPTOR_HANDLE, *const [f32; 4], u32, *const D3D12_RECT),
}

// =================================================================================================
// Cross-Platform Pure Helpers (testable on Linux without Windows drivers)
// =================================================================================================

static CACHE_DIR_OVERRIDE: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

/// Overrides the on-disk directory used for DXBC + PSO cache persistence without mutating env vars.
/// `Some(Some(dir))` uses `dir`, `Some(None)` disables disk persistence, and `None` restores default lookup.
pub fn set_pipeline_cache_dir(dir: Option<Option<PathBuf>>) {
    if let Ok(mut slot) = CACHE_DIR_OVERRIDE.lock() { *slot = dir; }
}

const fn fnv1a_mix(mut h: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    h ^ 0xff
}

/// FNV-1a 64-bit fingerprint over the built-in HLSL shader sources so edits invalidate stale caches.
#[must_use]
pub const fn builtin_shader_fingerprint() -> u64 {
    let h = fnv1a_mix(0xcbf2_9ce4_8422_2325, QUAD_HLSL_SRC.as_bytes());
    let h = fnv1a_mix(h, POST_HLSL_SRC.as_bytes());
    fnv1a_mix(h, STROKE_HLSL_SRC.as_bytes())
}

/// Resolves the on-disk DXBC + PSO cache file path keyed by `adapter_id` and `shader_fingerprint`.
/// `MORF_PIPELINE_CACHE_DIR=""` disables disk persistence; setting it overrides the cache directory.
#[must_use]
pub fn pipeline_cache_path(adapter_id: u64, shader_fingerprint: u64) -> Option<PathBuf> {
    let dir = if let Ok(slot) = CACHE_DIR_OVERRIDE.lock() && let Some(over) = slot.as_ref() {
        over.clone()?
    } else {
        match std::env::var_os("MORF_PIPELINE_CACHE_DIR") {
            Some(v) if v.is_empty() => return None,
            Some(v) => PathBuf::from(v),
            None => {
                #[cfg(target_os = "windows")]
                let base = std::env::var_os("LOCALAPPDATA")
                    .filter(|v| !v.is_empty())
                    .map(|v| PathBuf::from(v).join("morf").join("cache"));
                #[cfg(not(target_os = "windows"))]
                let base = std::env::var_os("XDG_CACHE_HOME")
                    .filter(|v| !v.is_empty())
                    .map(|v| PathBuf::from(v).join("morf"))
                    .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|v| PathBuf::from(v).join(".cache").join("morf")));
                base.unwrap_or_else(|| std::env::temp_dir().join("morf-d3d12-cache"))
            }
        }
    };
    Some(dir.join(format!("d3d12-pso-{adapter_id:016x}-{shader_fingerprint:016x}.bin")))
}

const CACHE_MAGIC: &[u8; 8] = b"MRFD3D12";
const CACHE_VERSION: u32 = 1;

/// Encodes `(tag, key, bytes)` DXBC/PSO cache entries into a checksummed binary blob.
#[must_use]
pub fn encode_pipeline_cache(entries: &[(u8, u64, Vec<u8>)]) -> Vec<u8> {
    let payload_len: usize = entries.iter().map(|(_, _, b)| 16 + b.len()).sum();
    let mut payload = Vec::with_capacity(payload_len);
    for (tag, key, bytes) in entries {
        let Ok(len) = u32::try_from(bytes.len()) else { continue };
        payload.extend_from_slice(&[*tag, 0, 0, 0]);
        payload.extend_from_slice(&len.to_le_bytes());
        payload.extend_from_slice(&key.to_le_bytes());
        payload.extend_from_slice(bytes);
    }
    let checksum = fnv1a_mix(0xcbf2_9ce4_8422_2325, &payload);
    let mut out = Vec::with_capacity(24 + payload.len());
    out.extend_from_slice(CACHE_MAGIC);
    out.extend_from_slice(&CACHE_VERSION.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

/// Decodes and validates a checksummed DXBC/PSO cache blob; returns `None` if malformed or corrupted.
#[must_use]
pub fn decode_pipeline_cache(raw: &[u8]) -> Option<Vec<(u8, u64, Vec<u8>)>> {
    if raw.len() < 24 || &raw[0..8] != CACHE_MAGIC { return None; }
    let ver = u32::from_le_bytes(raw[8..12].try_into().ok()?);
    if ver != CACHE_VERSION { return None; }
    let count = u32::from_le_bytes(raw[12..16].try_into().ok()?) as usize;
    let expect_sum = u64::from_le_bytes(raw[16..24].try_into().ok()?);
    let payload = &raw[24..];
    if fnv1a_mix(0xcbf2_9ce4_8422_2325, payload) != expect_sum { return None; }
    let mut entries = Vec::with_capacity(count.min(4096));
    let mut off = 0usize;
    for _ in 0..count {
        if off + 16 > payload.len() { return None; }
        let tag = payload[off];
        let len = u32::from_le_bytes(payload[off + 4..off + 8].try_into().ok()?) as usize;
        let key = u64::from_le_bytes(payload[off + 8..off + 16].try_into().ok()?);
        off += 16;
        if off.checked_add(len).is_none_or(|e| e > payload.len()) { return None; }
        entries.push((tag, key, payload[off..off + len].to_vec()));
        off += len;
    }
    if off != payload.len() { return None; }
    Some(entries)
}

/// Atomically writes `bytes` to `path` via `<path>.tmp.<pid>` + rename.
pub fn write_cache_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    let pid = std::process::id();
    let tmp = path.with_extension(format!("bin.tmp.{pid}"));
    std::fs::write(&tmp, bytes)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        // Windows `rename` fails if destination exists on older filesystems; remove and retry.
        let _ = std::fs::remove_file(path);
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    Ok(())
}

/// Computes `(ring_capacity, total_staging_capacity)` reserving `FRAMES_IN_FLIGHT` disjoint atlas slices.
#[inline] #[must_use]
pub const fn staging_layout(ring_len: usize) -> Option<(usize, usize)> {
    let ring = if ring_len < 64 * 1024 { 64 * 1024 } else { ring_len };
    let Some(ring_cap) = ring.checked_next_multiple_of(PLACEMENT_ALIGN) else { return None };
    let Some(atlas_total) = ATLAS_STAGING_BYTES.checked_mul(FRAMES_IN_FLIGHT) else { return None };
    let Some(total) = ring_cap.checked_add(atlas_total) else { return None };
    Some((ring_cap, total))
}

/// Byte range `[start, end)` of `slot`'s disjoint atlas staging slice inside the shared upload buffer.
#[inline] #[must_use]
pub const fn atlas_staging_range(ring_capacity: usize, slot: usize) -> (usize, usize) {
    let start = ring_capacity + (slot % FRAMES_IN_FLIGHT) * ATLAS_STAGING_BYTES;
    (start, start + ATLAS_STAGING_BYTES)
}

/// Packs D3D12 `quad.hlsl` specialization flags: bit 0 = `LDR`, bit 1 = `HAS_CLIP`.
#[inline] #[must_use]
pub const fn quad_spec_flags(ldr: bool, has_clip: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1)
}

/// Packs D3D12 `stroke.hlsl` specialization flags: bit 0 = `LDR`, bit 1 = `HAS_CLIP`, bit 2 = `STROKE_GRAD`.
#[inline] #[must_use]
pub const fn stroke_spec_flags(ldr: bool, has_clip: bool, has_stroke_grad: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1) | ((has_stroke_grad as u32) << 2)
}

/// Default per-frame specialization mask (`HAS_CLIP | STROKE_GRAD = 6`) for unspecialized callers.
pub const DEFAULT_FRAME_SPEC: u32 = 6;

/// Resolves an optional per-frame specialization mask into `(has_clip, has_stroke_grad)`.
///
/// Unspecialized callers (`None`) conservatively enable both clipping and stroke gradients (`6`)
/// so clipping and stroke gradients are never compiled out when `set_frame_spec` is omitted.
#[inline] #[must_use]
pub const fn resolve_frame_spec(spec: Option<u32>) -> (bool, bool) {
    let bits = match spec { Some(v) => v, None => DEFAULT_FRAME_SPEC };
    ((bits & 2) != 0, (bits & 4) != 0)
}

/// Computes non-underflowing `[width, height]` of a union-stroke scratch window `[x0, y0, x1, y1]`.
#[inline] #[must_use]
pub const fn stroke_window_extent(window: [u32; 4]) -> [u32; 2] {
    [window[2].saturating_sub(window[0]), window[3].saturating_sub(window[1])]
}

/// Clamps partial-damage tiles to `viewport`, dropping empty rects; returns the count written to `out`.
pub fn clamp_damage_tiles(tiles: &[[u32; 4]], viewport: [u32; 2], out: &mut [[u32; 4]; 16]) -> usize {
    let mut n = 0usize;
    for &[x, y, rw, rh] in tiles {
        let w = rw.min(viewport[0].saturating_sub(x));
        let h = rh.min(viewport[1].saturating_sub(y));
        if w == 0 || h == 0 { continue; }
        out[n] = [x, y, w, h];
        n += 1;
        if n == out.len() { break; }
    }
    n
}

/// Computes `post.hlsl` mode-3 UV scale `a.xy` mapping `out_ext` onto `viewport` inside a `target_cap` texture.
#[inline] #[must_use]
pub fn present_uv_scale(viewport: [u32; 2], target_cap: [u32; 2], out_ext: [u32; 2]) -> [f32; 2] {
    [
        (viewport[0] as f32 / target_cap[0].max(1) as f32) / out_ext[0].max(1) as f32,
        (viewport[1] as f32 / target_cap[1].max(1) as f32) / out_ext[1].max(1) as f32,
    ]
}

/// Computes `(sync_interval, present_flags)` for `IDXGISwapChain::Present` on flip-discard swapchains.
#[inline] #[must_use]
pub const fn swapchain_present_flags(allow_tearing: bool, vsync: bool) -> (u32, u32) {
    if vsync {
        (1, 0)
    } else if allow_tearing {
        (0, DXGI_PRESENT_ALLOW_TEARING)
    } else {
        (0, 0)
    }
}

/// Returns `true` when `hr` indicates a D3D12 / DXGI device-removed or device-reset condition.
#[inline] #[must_use]
pub const fn is_device_lost_hr(hr: HRESULT) -> bool {
    matches!(hr, DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_HUNG | DXGI_ERROR_DEVICE_RESET | DXGI_ERROR_DRIVER_INTERNAL_ERROR)
}

// =================================================================================================
// D3d12FfiExecutor (Cross-Platform C-ABI Command List Recorder)
// =================================================================================================

/// Mapped upload heap shared by ring uploads (`[0, ring_capacity)`) and per-slot atlas rows (`[atlas_offset, capacity)`).
#[derive(Debug, Clone, Copy)]
pub struct D3d12Staging { pub resource: *mut c_void, pub ptr: *mut u8, pub ring_capacity: usize, pub atlas_offset: usize, pub capacity: usize }

/// Live `D3d12Device` context attached to `D3d12FfiExecutor` for render pass, stroke, layer, and custom shaders.
#[derive(Debug, Clone, Copy)]
pub struct D3d12Context {
    pub target_res: *mut c_void, pub target_rtv: D3D12_CPU_DESCRIPTOR_HANDLE, pub target_format: u32,
    pub target_extent: [u32; 2], pub srv_heap: *mut c_void, pub quad_rs: *mut c_void,
    pub quad_srv: D3D12_GPU_DESCRIPTOR_HANDLE, pub stroke_cov_srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub blur_res: *mut c_void, pub blur_rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub stroke_direct: *mut c_void, pub stroke_cov: *mut c_void, pub ldr: bool,
}

/// Glyph coverage atlas bake pass descriptor attached to `D3d12FfiExecutor`.
#[derive(Debug, Clone, Copy)]
pub struct D3d12GlyphBake {
    pub atlas_res: *mut c_void,
    pub atlas_rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub bake_pipe: *mut c_void,
    pub bake_srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub first: u32,
    pub count: u32,
    pub clear: bool,
}

#[derive(Debug)]
pub struct D3d12FfiExecutor<'a> {
    cmd_list: Cl, pipelines: &'a [*mut c_void],
    blend_pipes: &'a [(Option<u32>, BlendMode, *mut c_void, *mut c_void)],
    staging: D3d12Staging, atlases: &'a [(*mut c_void, AtlasTextureDesc)],
    atlas_cursor: usize, ctx: Option<D3d12Context>, glyph_bake: Option<D3d12GlyphBake>,
    pass_extent: [u32; 2], origin: [u32; 2], scissor: D3D12_RECT,
    active_pipe: *mut c_void, cur_pipe: *mut c_void, multiply_pass2: *mut c_void, in_pass: bool, bound: bool,
    #[cfg(target_os = "windows")] layers: Vec<(usize, GpuLayer, effects::D3d12SavedTarget)>,
    #[cfg(target_os = "windows")] dfx: Option<effects::D3d12Fx<'a>>,
}

impl<'a> D3d12FfiExecutor<'a> {
    /// # Safety
    /// `cmd_list` must be null (errors) or an open command list; `staging.ptr` must map
    /// `staging.capacity` bytes of `staging.resource`; atlas resources must rest in
    /// `PIXEL_SHADER_RESOURCE` state.
    #[must_use] pub unsafe fn new(cmd_list: Cl, pipelines: &'a [*mut c_void], staging: D3d12Staging, atlases: &'a [(*mut c_void, AtlasTextureDesc)]) -> Self {
        Self {
            cmd_list, pipelines, blend_pipes: &[], staging, atlases, atlas_cursor: staging.atlas_offset, ctx: None,
            glyph_bake: None, pass_extent: [0; 2], origin: [0; 2],
            scissor: D3D12_RECT { left: 0, top: 0, right: 0, bottom: 0 },
            active_pipe: core::ptr::null_mut(), cur_pipe: core::ptr::null_mut(), multiply_pass2: core::ptr::null_mut(), in_pass: false, bound: false,
            #[cfg(target_os = "windows")] layers: Vec::new(),
            #[cfg(target_os = "windows")] dfx: None,
        }
    }
    pub fn set_blend_pipes(&mut self, blend_pipes: &'a [(Option<u32>, BlendMode, *mut c_void, *mut c_void)]) { self.blend_pipes = blend_pipes; }
    #[cfg(target_os = "windows")]
    pub(crate) fn set_fx(&mut self, dfx: effects::D3d12Fx<'a>) { self.dfx = Some(dfx); }
    /// Attaches a GPU glyph coverage atlas bake pass to run right before opening the main render pass.
    /// # Safety
    /// Every COM pointer and descriptor handle in `bake` must outlive this executor; `atlas_res` must rest in `PIXEL_SHADER_RESOURCE`.
    pub unsafe fn set_glyph_bake(&mut self, bake: D3d12GlyphBake) { self.glyph_bake = Some(bake); }
    /// Attaches live `D3d12Device` resources for full render pass, backdrop blur, stroke, and custom shader execution.
    /// # Safety
    /// Every COM pointer and descriptor handle in `ctx` must outlive this executor.
    pub unsafe fn set_context(&mut self, ctx: D3d12Context) { self.ctx = Some(ctx); }
    #[inline] fn quad_push(&self, first_instance: u32, ldr: bool) -> [u32; 6] {
        [
            (self.pass_extent[0] as f32).to_bits(),
            (self.pass_extent[1] as f32).to_bits(),
            (self.origin[0] as f32).to_bits(),
            (self.origin[1] as f32).to_bits(),
            first_instance,
            u32::from(ldr),
        ]
    }
    #[inline] fn in_root_layer(&self) -> bool {
        #[cfg(target_os = "windows")] { self.layers.is_empty() }
        #[cfg(not(target_os = "windows"))] { true }
    }
    #[cfg(target_os = "windows")]
    fn reopen_parent_pass(&mut self, parent: effects::D3d12SavedTarget) -> Result<(), FfiError> {
        if let Some(c) = self.ctx.as_mut() {
            c.target_res = parent.res;
            c.target_rtv = parent.rtv;
            c.target_format = parent.format;
            c.target_extent = parent.pass_extent;
        }
        self.pass_extent = parent.pass_extent;
        self.origin = parent.origin;
        self.scissor = parent.scissor;
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0, TopLeftY: 0.0,
            Width: parent.pass_extent[0] as f32, Height: parent.pass_extent[1] as f32,
            MinDepth: 0.0, MaxDepth: 1.0,
        };
        let vtbl = self.vtbl()?;
        // SAFETY: `parent.res` is in `RENDER_TARGET` state and `parent.rtv` is live.
        unsafe {
            (vtbl.OMSetRenderTargets)(self.cmd_list, 1, &parent.rtv, 0, core::ptr::null());
            (vtbl.RSSetViewports)(self.cmd_list, 1, &vp);
            (vtbl.RSSetScissorRects)(self.cmd_list, 1, &self.scissor);
        }
        let first = *self.pipelines.first().ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
        self.active_pipe = first;
        self.cur_pipe = core::ptr::null_mut();
        self.multiply_pass2 = core::ptr::null_mut();
        self.bound = true;
        let ldr = self.ctx.is_some_and(|c| c.ldr) && self.in_root_layer();
        self.bind_quad_state(first, self.quad_push(0, ldr))
    }
    #[inline] fn vtbl(&self) -> Result<&ID3D12GraphicsCommandListVtbl, FfiError> {
        if self.cmd_list.is_null() { return Err(FfiError::Backend("null ID3D12GraphicsCommandList")); }
        // SAFETY: `cmd_list` is non-null and points at a live COM object (constructor contract).
        unsafe { (*self.cmd_list).lp_vtbl.as_ref() }.ok_or(FfiError::Backend("null COM vtable"))
    }
    fn transition(&self, res: *mut c_void, before: u32, after: u32) -> Result<(), FfiError> {
        let b = D3D12_RESOURCE_BARRIER { Type: 0, Flags: 0, Transition: D3D12_RESOURCE_TRANSITION_BARRIER { pResource: res, Subresource: u32::MAX, StateBefore: before, StateAfter: after } };
        // SAFETY: valid command list (checked by `vtbl`) and one stack barrier.
        unsafe { (self.vtbl()?.ResourceBarrier)(self.cmd_list, 1, &b) };
        Ok(())
    }
    fn bind_quad_state_srv(&mut self, pso: *mut c_void, srv: Option<D3D12_GPU_DESCRIPTOR_HANDLE>, push: [u32; 6]) -> Result<(), FfiError> {
        let vtbl = self.vtbl()?;
        // SAFETY: valid command list; root sig, heap, and PSO are live device objects.
        unsafe {
            if let Some(ctx) = self.ctx {
                (vtbl.SetDescriptorHeaps)(self.cmd_list, 1, &ctx.srv_heap);
                (vtbl.SetGraphicsRootSignature)(self.cmd_list, ctx.quad_rs);
                (vtbl.SetGraphicsRootDescriptorTable)(self.cmd_list, 1, srv.unwrap_or(ctx.quad_srv));
                (vtbl.SetGraphicsRoot32BitConstants)(self.cmd_list, 0, 6, push.as_ptr().cast(), 0);
            }
            (vtbl.SetPipelineState)(self.cmd_list, pso);
            (vtbl.IASetPrimitiveTopology)(self.cmd_list, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }
        self.cur_pipe = pso;
        Ok(())
    }
    fn bind_quad_state(&mut self, pso: *mut c_void, push: [u32; 6]) -> Result<(), FfiError> {
        self.bind_quad_state_srv(pso, None, push)
    }
}

impl FfiExecutor for D3d12FfiExecutor<'_> {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        validate_pass_dims(desc)?;
        if self.in_pass { return Err(FfiError::NestedRenderPass); }
        if let Some(bake) = self.glyph_bake.take() && let Some(ctx) = self.ctx {
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            self.transition(bake.atlas_res, STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET)?;
            let vp = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: side as f32, Height: side as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            let sc = D3D12_RECT { left: 0, top: 0, right: side as i32, bottom: side as i32 };
            let push: [u32; 6] = [(side as f32).to_bits(), (side as f32).to_bits(), (-1.0f32).to_bits(), 0, bake.first, 0];
            let vtbl = self.vtbl()?;
            // SAFETY: `bake.atlas_res` is in `RENDER_TARGET` state; `bake.bake_srv` binds `dummy_tex` at `t7` (no SRV/RTV hazard).
            unsafe {
                (vtbl.OMSetRenderTargets)(self.cmd_list, 1, &bake.atlas_rtv, 0, core::ptr::null());
                if bake.clear { (vtbl.ClearRenderTargetView)(self.cmd_list, bake.atlas_rtv, &[0.0; 4], 0, core::ptr::null()); }
                (vtbl.RSSetViewports)(self.cmd_list, 1, &vp);
                (vtbl.RSSetScissorRects)(self.cmd_list, 1, &sc);
                (vtbl.SetDescriptorHeaps)(self.cmd_list, 1, &ctx.srv_heap);
                (vtbl.SetGraphicsRootSignature)(self.cmd_list, ctx.quad_rs);
                (vtbl.SetGraphicsRootDescriptorTable)(self.cmd_list, 1, bake.bake_srv);
                (vtbl.SetGraphicsRoot32BitConstants)(self.cmd_list, 0, 6, push.as_ptr().cast(), 0);
                (vtbl.SetPipelineState)(self.cmd_list, bake.bake_pipe);
                (vtbl.IASetPrimitiveTopology)(self.cmd_list, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                (vtbl.DrawInstanced)(self.cmd_list, 6, bake.count, 0, 0);
            }
            self.transition(bake.atlas_res, STATE_RENDER_TARGET, STATE_PIXEL_SHADER_RESOURCE)?;
        }
        self.pass_extent = [desc.width, desc.height];
        self.origin = [0; 2];
        self.scissor = D3D12_RECT { left: 0, top: 0, right: desc.width as i32, bottom: desc.height as i32 };
        if let Some(ctx) = self.ctx {
            let vtbl = self.vtbl()?;
            let vp = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: desc.width as f32, Height: desc.height as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            // SAFETY: target RTV is live and target resource is in `RENDER_TARGET` state.
            unsafe {
                (vtbl.OMSetRenderTargets)(self.cmd_list, 1, &ctx.target_rtv, 0, core::ptr::null());
                if let Some(c) = desc.clear_color { (vtbl.ClearRenderTargetView)(self.cmd_list, ctx.target_rtv, &c, 0, core::ptr::null()); }
                (vtbl.RSSetViewports)(self.cmd_list, 1, &vp);
                (vtbl.RSSetScissorRects)(self.cmd_list, 1, &self.scissor);
            }
        }
        (self.in_pass, self.bound, self.cur_pipe, self.multiply_pass2) = (true, false, core::ptr::null_mut(), core::ptr::null_mut());
        Ok(())
    }
    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
        let pso = *self.pipelines.get(pipeline.0 as usize).ok_or(FfiError::UnknownPipeline(pipeline))?;
        self.active_pipe = pso;
        self.multiply_pass2 = core::ptr::null_mut();
        self.bound = true;
        let ldr = self.ctx.is_some_and(|c| c.ldr) && self.in_root_layer();
        self.bind_quad_state(pso, self.quad_push(0, ldr))
    }
    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
        let (left, top, right, bottom) = validate_scissor_i32(rect)?;
        let d3d_rect = D3D12_RECT { left, top, right, bottom };
        self.scissor = d3d_rect;
        // SAFETY: valid command list; one stack rect.
        unsafe { (self.vtbl()?.RSSetScissorRects)(self.cmd_list, 1, &d3d_rect) };
        Ok(())
    }
    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
        if self.ctx.is_some() && !self.staging.ptr.is_null() {
            let end = offset.checked_add(bytes.len()).ok_or(FfiError::UploadOutOfBounds { offset, len: bytes.len(), capacity: self.staging.ring_capacity })?;
            if end <= self.staging.ring_capacity && core::ptr::eq(bytes.as_ptr(), self.staging.ptr.wrapping_add(offset)) { return Ok(0); }
        }
        copy_staging(self.staging.ptr, self.staging.ring_capacity, offset, bytes).map(|()| bytes.len())
    }
    fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
        if self.in_pass { return Err(FfiError::UploadInsideRenderPass); }
        let &(tex, desc) = self.atlases.iter().find(|(_, d)| d.id == up.texture).ok_or(FfiError::UnknownAtlas(up.texture))?;
        let pitch = up.validate(&desc)?.next_multiple_of(PITCH_ALIGN);
        let offset = self.atlas_cursor.next_multiple_of(PLACEMENT_ALIGN);
        let staged = stage_atlas_rows(self.staging.ptr, self.staging.capacity, offset, pitch, &up, &desc)?;
        self.atlas_cursor = offset + staged;
        let format = match up.format {
            AtlasFormat::R8Unorm => DXGI_FORMAT_R8_UNORM,
            AtlasFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
            AtlasFormat::R32Float => DXGI_FORMAT_R32_FLOAT,
            AtlasFormat::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
            AtlasFormat::Rgba32Float => DXGI_FORMAT_R32G32B32A32_FLOAT,
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: self.staging.resource, Type: 1,
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: offset as u64,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format, Width: up.rect.width, Height: up.rect.height, Depth: 1,
                    RowPitch: u32::try_from(pitch).map_err(|_| FfiError::AtlasStagingFull { required: pitch, capacity: u32::MAX as usize })?,
                },
            },
        };
        let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: tex, Type: 0, PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: 0, Width: 0, Height: 0, Depth: 0, RowPitch: 0 } } };
        self.transition(tex, STATE_PIXEL_SHADER_RESOURCE, STATE_COPY_DEST)?;
        // SAFETY: valid command list; both locations live on the stack; null box copies the whole footprint.
        unsafe { (self.vtbl()?.CopyTextureRegion)(self.cmd_list, &dst, up.rect.x, up.rect.y, 0, &src, core::ptr::null()) };
        self.transition(tex, STATE_COPY_DEST, STATE_PIXEL_SHADER_RESOURCE)
    }
    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("DrawInstanced")); }
        if let Some(ctx) = self.ctx {
            if self.cur_pipe != self.active_pipe {
                let ldr = ctx.ldr && self.in_root_layer();
                self.bind_quad_state(self.active_pipe, self.quad_push(draw.first_instance, ldr))?;
            } else {
                // HLSL `SV_InstanceID` starts at 0 regardless of `StartInstanceLocation`; pass `first_instance` in b0[4].
                // SAFETY: valid command list with quad root signature bound.
                unsafe { (self.vtbl()?.SetGraphicsRoot32BitConstant)(self.cmd_list, 0, draw.first_instance, 4) };
            }
            let vtbl = self.vtbl()?;
            if !self.multiply_pass2.is_null() {
                for k in 0..draw.instance_count {
                    let first = draw.first_instance + k;
                    // SAFETY: valid command list with quad root sig and active/pass2 PSOs live.
                    unsafe {
                        (vtbl.SetGraphicsRoot32BitConstant)(self.cmd_list, 0, first, 4);
                        (vtbl.DrawInstanced)(self.cmd_list, draw.vertex_count, 1, draw.first_vertex, 0);
                        (vtbl.SetPipelineState)(self.cmd_list, self.multiply_pass2);
                        (vtbl.DrawInstanced)(self.cmd_list, draw.vertex_count, 1, draw.first_vertex, 0);
                        (vtbl.SetPipelineState)(self.cmd_list, self.active_pipe);
                    }
                }
                return Ok(());
            }
            // SAFETY: valid command list.
            unsafe { (vtbl.DrawInstanced)(self.cmd_list, draw.vertex_count, draw.instance_count, draw.first_vertex, 0) };
            return Ok(());
        }
        // SAFETY: valid command list.
        unsafe { (self.vtbl()?.DrawInstanced)(self.cmd_list, draw.vertex_count, draw.instance_count, draw.first_vertex, draw.first_instance) };
        Ok(())
    }
    fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("DrawStroke")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let ctx = self.ctx.ok_or(FfiError::Backend("D3D12 draw_stroke requires D3d12Device context"))?;
        let [pw, ph] = self.pass_extent;
        let ldr = u32::from(ctx.ldr && self.in_root_layer());
        if !stroke.union {
            self.bind_quad_state(ctx.stroke_direct, [(pw as f32).to_bits(), (ph as f32).to_bits(), stroke.target, if stroke.batch { 3 } else { 0 }, ldr, 0])?;
            // SAFETY: valid command list with stroke PSO bound.
            unsafe { (self.vtbl()?.DrawInstanced)(self.cmd_list, 6, stroke.segs, 0, 0) };
            return Ok(());
        }
        let [x0, y0, x1, y1] = stroke.window;
        if x0 >= x1 || y0 >= y1 || x1 > pw || y1 > ph || ctx.blur_res.is_null() {
            return Err(FfiError::InvalidDimensions { width: x1.saturating_sub(x0), height: y1.saturating_sub(y0) });
        }
        let (ww, wh) = (x1 - x0, y1 - y0);
        self.transition(ctx.blur_res, STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET)?;
        let vp_s = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: ww as f32, Height: wh as f32, MinDepth: 0.0, MaxDepth: 1.0 };
        let sc_s = D3D12_RECT { left: 0, top: 0, right: ww as i32, bottom: wh as i32 };
        let vtbl = self.vtbl()?;
        // SAFETY: blur scratch RTV is live and transitioned to `RENDER_TARGET`.
        unsafe {
            (vtbl.OMSetRenderTargets)(self.cmd_list, 1, &ctx.blur_rtv, 0, core::ptr::null());
            (vtbl.ClearRenderTargetView)(self.cmd_list, ctx.blur_rtv, &[0.0; 4], 0, core::ptr::null());
            (vtbl.RSSetViewports)(self.cmd_list, 1, &vp_s);
            (vtbl.RSSetScissorRects)(self.cmd_list, 1, &sc_s);
        }
        self.bind_quad_state_srv(ctx.stroke_cov, Some(ctx.stroke_cov_srv), [(ww as f32).to_bits(), (wh as f32).to_bits(), stroke.prim, 1, 0, 0])?;
        // SAFETY: valid command list with `stroke_cov` bound.
        unsafe { (self.vtbl()?.DrawInstanced)(self.cmd_list, 6, stroke.segs, 0, 0) };
        self.transition(ctx.blur_res, STATE_RENDER_TARGET, STATE_PIXEL_SHADER_RESOURCE)?;
        let vp_f = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: pw as f32, Height: ph as f32, MinDepth: 0.0, MaxDepth: 1.0 };
        let vtbl = self.vtbl()?;
        // SAFETY: target RTV is live in `RENDER_TARGET` state.
        unsafe {
            (vtbl.OMSetRenderTargets)(self.cmd_list, 1, &ctx.target_rtv, 0, core::ptr::null());
            (vtbl.RSSetViewports)(self.cmd_list, 1, &vp_f);
            (vtbl.RSSetScissorRects)(self.cmd_list, 1, &self.scissor);
        }
        self.bind_quad_state(ctx.stroke_direct, [(pw as f32).to_bits(), (ph as f32).to_bits(), stroke.prim, 2, ldr, 0])?;
        // SAFETY: valid command list.
        unsafe { (self.vtbl()?.DrawInstanced)(self.cmd_list, 6, 1, 0, 0) };
        Ok(())
    }
    fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("BackdropBlur")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let ctx = self.ctx.ok_or(FfiError::Backend("D3D12 backdrop blur requires D3d12Device context"))?;
        #[cfg(target_os = "windows")] {
            let parent = effects::D3d12SavedTarget {
                res: ctx.target_res, rtv: ctx.target_rtv, format: ctx.target_format,
                pass_extent: self.pass_extent, origin: self.origin, scissor: self.scissor,
            };
            let dfx = self.dfx.as_mut().ok_or(FfiError::Backend("backdrop effect without D3d12Fx"))?;
            let bd = *dfx.fx.backdrops.iter().find(|b| b.prim == barrier.prim).ok_or(FfiError::Backend("missing GpuBackdrop for barrier"))?;
            dfx.backdrop_effect(bd, parent)?;
            self.reopen_parent_pass(parent)
        }
        #[cfg(not(target_os = "windows"))] { let _ = (barrier, ctx); Err(FfiError::Backend("D3D12 requires Windows")) }
    }
    fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("PushLayer")); }
        let ctx = self.ctx.ok_or(FfiError::Backend("D3D12 PushLayer requires D3d12Device context"))?;
        #[cfg(target_os = "windows")] {
            let parent = effects::D3d12SavedTarget {
                res: ctx.target_res, rtv: ctx.target_rtv, format: ctx.target_format,
                pass_extent: self.pass_extent, origin: self.origin, scissor: self.scissor,
            };
            let dfx = self.dfx.as_mut().ok_or(FfiError::Backend("PushLayer without D3d12Fx"))?;
            let layer = *dfx.fx.layers.get(layer_id as usize).ok_or(FfiError::Backend("layer index out of range"))?;
            let (pool_idx, res, rtv, extent) = dfx.push_layer(layer)?;
            self.layers.push((pool_idx, layer, parent));
            if let Some(c) = self.ctx.as_mut() {
                c.target_res = res;
                c.target_rtv = rtv;
                c.target_format = DXGI_FORMAT_R16G16B16A16_FLOAT;
                c.target_extent = extent;
            }
            self.pass_extent = extent;
            self.origin = [layer.rect[0], layer.rect[1]];
            self.scissor = D3D12_RECT { left: 0, top: 0, right: extent[0] as i32, bottom: extent[1] as i32 };
            let vp = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: extent[0] as f32, Height: extent[1] as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            let vtbl = self.vtbl()?;
            // SAFETY: pooled target `res` is transitioned to `RENDER_TARGET` and `rtv` is live.
            unsafe {
                (vtbl.OMSetRenderTargets)(self.cmd_list, 1, &rtv, 0, core::ptr::null());
                (vtbl.ClearRenderTargetView)(self.cmd_list, rtv, &[0.0; 4], 0, core::ptr::null());
                (vtbl.RSSetViewports)(self.cmd_list, 1, &vp);
                (vtbl.RSSetScissorRects)(self.cmd_list, 1, &self.scissor);
            }
            let first = *self.pipelines.first().ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
            self.active_pipe = first;
            self.cur_pipe = core::ptr::null_mut();
            self.multiply_pass2 = core::ptr::null_mut();
            self.bound = true;
            self.bind_quad_state(first, self.quad_push(0, false))
        }
        #[cfg(not(target_os = "windows"))] { let _ = (layer_id, ctx); Err(FfiError::Backend("D3D12 requires Windows")) }
    }
    fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("PopLayer")); }
        #[cfg(target_os = "windows")] {
            let (pool_idx, layer, parent) = self.layers.pop().ok_or(FfiError::Backend("PopLayer without matching PushLayer"))?;
            let dfx = self.dfx.as_mut().ok_or(FfiError::Backend("PopLayer without D3d12Fx"))?;
            dfx.pop_layer(pool_idx, layer, parent)?;
            self.reopen_parent_pass(parent)
        }
        #[cfg(not(target_os = "windows"))] { Err(FfiError::Backend("D3D12 requires Windows")) }
    }
    fn bind_shader(&mut self, slot: Option<u32>, blend: BlendMode) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("BindShader")); }
        let (pso, pass2) = if let Some(&(_, _, p1, p2)) = self.blend_pipes.iter().find(|e| e.0 == slot && e.1 == blend) {
            (p1, p2)
        } else if blend == BlendMode::SrcOver {
            let idx = slot.map_or(0usize, |s| s as usize + 1);
            (*self.pipelines.get(idx).ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?, core::ptr::null_mut())
        } else {
            return Err(FfiError::Backend("shader/blend pipeline missing"));
        };
        self.active_pipe = pso;
        self.multiply_pass2 = pass2;
        self.bound = true;
        let ldr = self.ctx.is_some_and(|c| c.ldr && slot.is_none()) && self.in_root_layer();
        self.bind_quad_state(pso, self.quad_push(0, ldr))
    }
    fn end_render_pass(&mut self) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::NoActiveRenderPass); }
        (self.in_pass, self.bound) = (false, false);
        Ok(())
    }
    fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> {
        if self.in_pass { return Err(FfiError::PresentInsideRenderPass); }
        if self.ctx.is_some() { return Ok(()); }
        // SAFETY: valid command list.
        if unsafe { (self.vtbl()?.Close)(self.cmd_list) } < 0 { Err(FfiError::Backend("ID3D12GraphicsCommandList::Close failed")) } else { Ok(()) }
    }
    fn finish(&mut self) -> Result<(), FfiError> { if self.in_pass { Err(FfiError::UnclosedRenderPass) } else { Ok(()) } }
}

// =================================================================================================
// Live Direct3D 12 Device (Windows only; full Vulkan + Metal PR #691 parity:
// 3-slot pipelining, GPU-baked R16F glyph atlas, L-shape multi-rect damage + 256px pooling +
// present_uv_scale, HAS_CLIP/STROKE_GRAD specialization, lazy PSO + on-disk DXBC/PSO cache,
// GPU-timeline DEFAULT-heap records_buf, deferred COM graveyard, tearing/vsync, device-lost tracking).
// =================================================================================================

#[cfg(target_os = "windows")]
pub(crate) mod device {
    use super::*;
    use core::ptr::{null, null_mut};

    pub(crate) use super::DXGI_FORMAT_R16G16B16A16_FLOAT;

    const SWAPCHAIN_BUFFERS: usize = 3;
    const HDR_HOLD: u64 = 8;
    // RTV heap layout (total = effects::RTV_HEAP_SIZE = 176):
    //   0..3:   swapchain backbuffers (3)
    //   3:      glyph coverage atlas (R16F)
    //   4..25:  per-slot fixed RTVs (7 per slot x 3 slots: target, blur, output, bloom[0..3])
    //   32..176: per-slot D3d12FxPool RTVs (48 per slot x 3 slots)
    const RTV_SWAP: u32 = 0;
    const RTV_GLYPH_ATLAS: u32 = 3;
    const RTV_SLOT_BASE: u32 = 4;
    const RTV_SLOT_STRIDE: u32 = 7;
    const RTV_OFF_TARGET: u32 = 0;
    const RTV_OFF_BLUR: u32 = 1;
    const RTV_OFF_OUTPUT: u32 = 2;
    const RTV_OFF_BLOOM: u32 = 3; // +0..+2

    // Per-slot SRV layout inside `[k * SRV_PER_SLOT .. (k+1) * SRV_PER_SLOT)`:
    //   0..9:   main quad/stroke 9-SRV table (t0..t8, t4 = blur_res, t7 = glyph_atlas)
    //   9..18:  glyph bake 9-SRV table (t0..t8, t7 = dummy_tex, hazard-free)
    //   18..27: stroke union coverage 9-SRV table (t0..t8, t4 = dummy_tex, hazard-free)
    //   27..51: post 6 x 4-SRV tables (3 down + 2 up + 1 present)
    //   56..1536: FX dynamic SRV tables
    const SRV_OFF_QUAD: u32 = 0;
    const SRV_OFF_BAKE: u32 = 9;
    const SRV_OFF_STROKE_COV: u32 = 18;
    const SRV_OFF_POST: u32 = 27;

    const CACHE_TAG_DXBC: u8 = 1;
    const CACHE_TAG_PSO: u8 = 2;

    #[repr(C)] #[derive(Clone, Copy)] struct Guid(u32, u16, u16, [u8; 8]);
    const IID_DXGI_FACTORY4: Guid = Guid(0x1bc6ea02, 0xef36, 0x464f, [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a]);
    const IID_DXGI_FACTORY5: Guid = Guid(0x7632e1f5, 0xee65, 0x4dca, [0x87, 0xfd, 0x84, 0xcd, 0x75, 0xf8, 0x83, 0x8d]);
    const IID_SWAPCHAIN3: Guid = Guid(0x94d99bdb, 0xf1f8, 0x4ab0, [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1]);
    const IID_DEVICE: Guid = Guid(0x189819f1, 0x1db6, 0x4b57, [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7]);
    const IID_CMD_QUEUE: Guid = Guid(0x0ec870a6, 0x5d7e, 0x4c22, [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed]);
    const IID_CMD_ALLOC: Guid = Guid(0x6102dee4, 0xaf59, 0x4b09, [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24]);
    const IID_CMD_LIST: Guid = Guid(0x5b160d0f, 0xac1b, 0x4185, [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55]);
    const IID_DESC_HEAP: Guid = Guid(0x8efb471d, 0x616c, 0x4f49, [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51]);
    const IID_ROOT_SIG: Guid = Guid(0xc54a6b66, 0x72df, 0x4ee8, [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14]);
    const IID_PSO: Guid = Guid(0x765a30f3, 0xf624, 0x4c6f, [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45]);
    const IID_RESOURCE: Guid = Guid(0x696442be, 0xa72e, 0x4059, [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad]);
    const IID_FENCE: Guid = Guid(0x0a753dcf, 0xc4d8, 0x4b91, [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76]);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn CreateEventW(attrs: *const c_void, manual: i32, init: i32, name: *const u16) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    type PfnCreateFactory2 = unsafe extern "system" fn(u32, *const Guid, *mut *mut c_void) -> HRESULT;
    type PfnCreateDevice = unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> HRESULT;
    type PfnSerializeRootSig = unsafe extern "system" fn(*const D3D12_ROOT_SIGNATURE_DESC, u32, *mut *mut c_void, *mut *mut c_void) -> HRESULT;
    type PfnD3dCompile = unsafe extern "system" fn(*const u8, usize, *const c_char, *const D3D_SHADER_MACRO, *const c_void, *const c_char, *const c_char, u32, u32, *mut *mut c_void, *mut *mut c_void) -> HRESULT;

    #[repr(C)] struct ComObj { vtbl: *const *const c_void }
    unsafe fn com_fn<F: Copy>(obj: *mut c_void, slot: usize) -> F {
        // SAFETY: caller guarantees `obj` is a valid COM object and `slot` matches its vtable signature `F`.
        unsafe { core::mem::transmute_copy(&*(*obj.cast::<ComObj>()).vtbl.add(slot)) }
    }
    pub(crate) fn com_release(obj: *mut c_void) {
        if !obj.is_null() {
            // SAFETY: `IUnknown::Release` is always vtable slot 2 on any live COM object.
            unsafe {
                let f: unsafe extern "system" fn(*mut c_void) -> u32 = com_fn(obj, 2);
                f(obj);
            }
        }
    }
    fn hr(call: &'static str, code: HRESULT) -> Result<(), FfiError> {
        if code >= 0 { Ok(()) } else { Err(FfiError::Backend(call)) }
    }
    fn blob_bytes(blob: *mut c_void) -> Vec<u8> {
        if blob.is_null() { return Vec::new(); }
        // SAFETY: `ID3DBlob::GetBufferPointer` = slot 3, `GetBufferSize` = slot 4.
        let (ptr, len) = unsafe {
            let p: unsafe extern "system" fn(*mut c_void) -> *const u8 = com_fn(blob, 3);
            let s: unsafe extern "system" fn(*mut c_void) -> usize = com_fn(blob, 4);
            (p(blob), s(blob))
        };
        if ptr.is_null() || len == 0 { return Vec::new(); }
        // SAFETY: `ID3DBlob` owns `len` readable bytes at `ptr`.
        unsafe { core::slice::from_raw_parts(ptr, len) }.to_vec()
    }
    fn rt_blend(spec: Option<(u32, u32, u32)>) -> D3D12_RENDER_TARGET_BLEND_DESC {
        match spec {
            None => D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: 0, LogicOpEnable: 0, SrcBlend: 2, DestBlend: 1, BlendOp: 1, SrcBlendAlpha: 2, DestBlendAlpha: 1, BlendOpAlpha: 1, LogicOp: 4, RenderTargetWriteMask: 0xF },
            Some((s, d, o)) => D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: 1, LogicOpEnable: 0, SrcBlend: s, DestBlend: d, BlendOp: o, SrcBlendAlpha: s, DestBlendAlpha: d, BlendOpAlpha: o, LogicOp: 4, RenderTargetWriteMask: 0xF },
        }
    }
    /// Full D3D12 blend state matching Vulkan's `blend_attachment` (Visage `blendModeValue` + `kMultiplyUncovered` + `Screen`).
    fn d3d12_blend_att(blend: BlendMode, uncovered: bool) -> D3D12_RENDER_TARGET_BLEND_DESC {
        use BlendMode as B;
        let (en, sc, dc, oc, sa, da, oa, mask) = if uncovered {
            (1, 8, 2, 1, 8, 2, 1, 0xf)
        } else {
            match blend {
                B::SrcOver | B::Overlay => (1, 2, 6, 1, 2, 6, 1, 0xf),
                B::Opaque => (0, 2, 1, 1, 2, 1, 1, 0xf),
                B::Add => (1, 2, 2, 1, 2, 2, 1, 0xf),
                B::Sub => (1, 2, 2, 3, 1, 2, 1, 0xf),
                B::Multiply => (1, 9, 6, 1, 1, 2, 1, 0xf),
                B::Screen => (1, 2, 4, 1, 2, 6, 1, 0xf),
                B::MaskAdd => (1, 2, 6, 1, 2, 6, 1, 0x8),
                B::MaskRemove => (1, 2, 2, 3, 2, 2, 3, 0x8),
                B::MaskMult => (1, 1, 5, 1, 1, 5, 1, 0xf),
            }
        };
        D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: en, LogicOpEnable: 0, SrcBlend: sc, DestBlend: dc, BlendOp: oc, SrcBlendAlpha: sa, DestBlendAlpha: da, BlendOpAlpha: oa, LogicOp: 4, RenderTargetWriteMask: mask }
    }
    fn blend_cache_id(att: &D3D12_RENDER_TARGET_BLEND_DESC) -> u64 {
        u64::from(att.BlendEnable as u32)
            | (u64::from(att.SrcBlend) << 4)
            | (u64::from(att.DestBlend) << 10)
            | (u64::from(att.BlendOp) << 16)
            | (u64::from(att.SrcBlendAlpha) << 22)
            | (u64::from(att.DestBlendAlpha) << 28)
            | (u64::from(att.BlendOpAlpha) << 34)
            | (u64::from(att.RenderTargetWriteMask) << 40)
    }
    fn atlas_dxgi(f: AtlasFormat) -> u32 {
        match f {
            AtlasFormat::R8Unorm => DXGI_FORMAT_R8_UNORM,
            AtlasFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
            AtlasFormat::R32Float => DXGI_FORMAT_R32_FLOAT,
            AtlasFormat::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
            AtlasFormat::Rgba32Float => DXGI_FORMAT_R32G32B32A32_FLOAT,
        }
    }
    fn w16(s: &str) -> Vec<u16> { s.encode_utf16().chain(core::iter::once(0)).collect() }
    fn hash_u64(vals: &[u64]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &v in vals { h = fnv1a_mix(h, &v.to_le_bytes()); }
        h
    }

    #[derive(Debug)]
    struct D3d12Swapchain { handle: *mut c_void, bufs: [*mut c_void; SWAPCHAIN_BUFFERS], extent: [u32; 2], allow_tearing: bool }
    #[derive(Debug, Default)]
    struct D3d12Post { extent: [u32; 2], cap: [u32; 2], bloom: [*mut c_void; 3], output: *mut c_void, presented: bool }

    /// Full native Direct3D 12 device owned by `GpuPresenter` on Windows.
    #[derive(Debug)]
    pub struct D3d12Device {
        dll_d3d12: *mut c_void, dll_dxgi: *mut c_void, dll_comp: *mut c_void,
        compile_fn: PfnD3dCompile, factory: *mut c_void, device: *mut c_void, queue: *mut c_void,
        allocs: [*mut c_void; FRAMES_IN_FLIGHT], cmd_list: Cl,
        fence: *mut c_void, fence_event: *mut c_void, fence_val: u64,
        slot_fences: [u64; FRAMES_IN_FLIGHT], active_slot: usize,
        graveyard: Vec<(u64, *mut c_void, bool)>,
        rtv_heap: *mut c_void, srv_heap: *mut c_void, rtv_inc: u32, srv_inc: u32,
        rtv_cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE, srv_cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE, srv_gpu_start: D3D12_GPU_DESCRIPTOR_HANDLE,
        quad_rs: *mut c_void, post_rs: *mut c_void,
        // Lazily compiled DXBC bytecodes (populated from disk cache or D3DCompile on first use).
        quad_vs: Option<(u64, Vec<u8>)>,
        quad_ps: [Option<(u64, Vec<u8>)>; 2],    // indexed by has_clip (0/1)
        stroke_vs: Option<(u64, Vec<u8>)>,
        stroke_ps: [Option<(u64, Vec<u8>)>; 4],  // indexed by has_clip | (stroke_grad << 1)
        post_vs: Option<(u64, Vec<u8>)>,
        post_ps: Option<(u64, Vec<u8>)>,
        // Lazily created PSOs.
        quad_pipes: Vec<(u32, u32, *mut c_void)>,       // (format, has_clip, pso)
        stroke_pipes: Vec<(u32, u32, *mut c_void)>,     // (format, spec_bits, pso)
        stroke_cov_pipe: *mut c_void,
        glyph_bake_pipe: *mut c_void,
        post_pipes: [*mut c_void; 3],                   // [opaque, additive, src_over]
        present_pipes: Vec<(u32, *mut c_void)>,         // (format, pso)
        shaders: Vec<(u64, u64, Vec<u8>)>,              // (shader_id, dxbc_key, dxbc)
        effect_shaders: Vec<(u64, *mut c_void)>,        // (shader_id, pso)
        blended_pipes: Vec<(u64, u32, u32, BlendMode, bool, *mut c_void)>, // (id, fmt, has_clip, blend, uncov, pso)
        // On-disk DXBC + PSO cache.
        cache_path: Option<PathBuf>,
        cache_entries: Vec<(u8, u64, Vec<u8>)>,
        pipeline_cache_loaded_bytes: usize,
        pipeline_cache_dirty: bool,
        // Per-frame scratch vectors (reused, zero hot-path alloc).
        frame_pipes: Vec<*mut c_void>,
        frame_blend_pipes: Vec<(Option<u32>, BlendMode, *mut c_void, *mut c_void)>,
        frame_effect_pipes: Vec<*mut c_void>,
        fx_pools: [effects::D3d12FxPool; FRAMES_IN_FLIGHT],
        staging: D3d12Staging,
        records_buf: *mut c_void, records_capacity: usize, records_used: usize,
        records_grown_from: Option<(usize, *mut c_void)>,
        dummy_tex: *mut c_void,
        glyph_atlas: *mut c_void,
        glyph_bake: Option<(u32, u32, bool)>,
        frame_spec: Option<u32>,
        damage_tiles: [[u32; 4]; 16],
        damage_tiles_len: usize,
        atlases: Vec<(*mut c_void, AtlasTextureDesc)>,
        target: Option<([u32; 2], u32, *mut c_void)>, target_cap: [u32; 2],
        grown_from: Option<([u32; 2], *mut c_void)>, fresh_target: bool,
        blur: ([u32; 2], *mut c_void), post: D3d12Post, swapchain: Option<D3d12Swapchain>,
        allow_tearing: bool, vsync: bool, device_lost: bool,
        config: Option<PresentConfig>, ages: PresentAges, opaque: bool, hdr_until: u64,
        frames: u64, direct: bool, tier_label: &'static str,
    }

    impl D3d12Device {
        pub fn new(filter: &AdapterFilter) -> Result<Self, FfiError> {
            // SAFETY: loads standard Windows system DLLs (d3d12, dxgi, d3dcompiler_47).
            let (dll_d3d12, dll_dxgi, dll_comp) = unsafe {
                (LoadLibraryW(w16("d3d12.dll").as_ptr()), LoadLibraryW(w16("dxgi.dll").as_ptr()), LoadLibraryW(w16("d3dcompiler_47.dll").as_ptr()))
            };
            if dll_d3d12.is_null() || dll_dxgi.is_null() || dll_comp.is_null() {
                // SAFETY: each non-null handle was returned by `LoadLibraryW` above and is freed once.
                for h in [dll_comp, dll_dxgi, dll_d3d12] { if !h.is_null() { unsafe { FreeLibrary(h) }; } }
                return Err(FfiError::Backend("D3D12/DXGI/D3DCompiler DLL missing"));
            }
            // SAFETY: documented entry points in system DLLs.
            let (p_fac, p_dev, p_ser, p_cmp) = unsafe {
                (GetProcAddress(dll_dxgi, c"CreateDXGIFactory2".as_ptr()), GetProcAddress(dll_d3d12, c"D3D12CreateDevice".as_ptr()),
                 GetProcAddress(dll_d3d12, c"D3D12SerializeRootSignature".as_ptr()), GetProcAddress(dll_comp, c"D3DCompile".as_ptr()))
            };
            if p_fac.is_null() || p_dev.is_null() || p_ser.is_null() || p_cmp.is_null() {
                // SAFETY: all three handles are non-null from `LoadLibraryW` above and freed once on error.
                for h in [dll_comp, dll_dxgi, dll_d3d12] { unsafe { FreeLibrary(h) }; }
                return Err(FfiError::Backend("D3D12 entry point missing"));
            }
            // SAFETY: function pointers match documented Win32 signatures.
            let (create_fac, create_dev, ser_rs, compile_fn) = unsafe {
                (
                    core::mem::transmute::<*mut c_void, PfnCreateFactory2>(p_fac),
                    core::mem::transmute::<*mut c_void, PfnCreateDevice>(p_dev),
                    core::mem::transmute::<*mut c_void, PfnSerializeRootSig>(p_ser),
                    core::mem::transmute::<*mut c_void, PfnD3dCompile>(p_cmp),
                )
            };
            let mut factory: *mut c_void = null_mut();
            // SAFETY: out-pointer is stack local.
            hr("CreateDXGIFactory2", unsafe { create_fac(0, &IID_DXGI_FACTORY4, &mut factory) })?;
            let (adapter, adapter_id, tier_label) = match Self::pick_adapter(factory, create_dev, filter) {
                Ok(v) => v,
                Err(e) => { com_release(factory); return Err(e); }
            };
            let mut device: *mut c_void = null_mut();
            // SAFETY: `adapter` is a live `IDXGIAdapter1` verified for FL 11_0; `device` is a stack out-pointer.
            let dev_hr = unsafe { create_dev(adapter, 0xb000, &IID_DEVICE, &mut device) };
            com_release(adapter);
            if dev_hr < 0 { com_release(factory); return Err(FfiError::Backend("D3D12CreateDevice failed")); }

            let allow_tearing = Self::query_allow_tearing(factory);
            let queue = Self::create_queue(device)?;
            let allocs = [Self::create_alloc(device)?, Self::create_alloc(device)?, Self::create_alloc(device)?];
            let cmd_list = Self::create_cmd_list(device, allocs[0])?;
            let (rtv_heap, rtv_inc, rtv_cpu_start) = Self::create_heap(device, 2, effects::RTV_HEAP_SIZE, 0)?;
            let (srv_heap, srv_inc, srv_cpu_start, srv_gpu_start) = Self::create_srv_heap(device, effects::SRV_HEAP_SIZE)?;
            let (fence, fence_event) = Self::create_fence(device)?;
            let quad_rs = Self::build_root_sig(device, ser_rs, 6, 9)?;
            let post_rs = Self::build_root_sig(device, ser_rs, 8, 4)?;
            let dummy_tex = create_tex2d(device, 1, 1, DXGI_FORMAT_R16G16B16A16_FLOAT, 0, STATE_PIXEL_SHADER_RESOURCE)?;

            let cache_path = pipeline_cache_path(adapter_id, builtin_shader_fingerprint());
            let (cache_entries, pipeline_cache_loaded_bytes) = cache_path.as_ref()
                .and_then(|p| std::fs::read(p).ok())
                .and_then(|raw| {
                    let len = raw.len();
                    decode_pipeline_cache(&raw).map(|e| (e, len))
                })
                .unwrap_or_else(|| (Vec::new(), 0));

            Ok(Self {
                dll_d3d12, dll_dxgi, dll_comp, compile_fn, factory, device, queue,
                allocs, cmd_list, fence, fence_event, fence_val: 0,
                slot_fences: [0; FRAMES_IN_FLIGHT], active_slot: 0, graveyard: Vec::new(),
                rtv_heap, srv_heap, rtv_inc, srv_inc, rtv_cpu_start, srv_cpu_start, srv_gpu_start,
                quad_rs, post_rs,
                quad_vs: None, quad_ps: [None, None], stroke_vs: None, stroke_ps: [None, None, None, None],
                post_vs: None, post_ps: None,
                quad_pipes: Vec::new(), stroke_pipes: Vec::new(), stroke_cov_pipe: null_mut(),
                glyph_bake_pipe: null_mut(), post_pipes: [null_mut(); 3], present_pipes: Vec::new(),
                shaders: Vec::new(), effect_shaders: Vec::new(), blended_pipes: Vec::new(),
                cache_path, cache_entries, pipeline_cache_loaded_bytes, pipeline_cache_dirty: false,
                frame_pipes: Vec::new(), frame_blend_pipes: Vec::new(), frame_effect_pipes: Vec::new(),
                fx_pools: core::array::from_fn(|_| effects::D3d12FxPool::default()),
                staging: D3d12Staging { resource: null_mut(), ptr: null_mut(), ring_capacity: 0, atlas_offset: 0, capacity: 0 },
                records_buf: null_mut(), records_capacity: 0, records_used: 0, records_grown_from: None,
                dummy_tex, glyph_atlas: null_mut(), glyph_bake: None, frame_spec: None,
                damage_tiles: [[0; 4]; 16], damage_tiles_len: 0,
                atlases: Vec::new(), target: None, target_cap: [0; 2], grown_from: None, fresh_target: true,
                blur: ([0; 2], null_mut()), post: D3d12Post::default(), swapchain: None,
                allow_tearing, vsync: false, device_lost: false,
                config: None, ages: PresentAges::default(), opaque: false, hdr_until: 0,
                frames: 0, direct: false, tier_label,
            })
        }

        fn query_allow_tearing(factory: *mut c_void) -> bool {
            let mut fac5: *mut c_void = null_mut();
            // SAFETY: `IUnknown::QueryInterface` = slot 0 on live `factory`; `fac5` is a stack out-pointer.
            let qi_hr = unsafe {
                let qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(factory, 0);
                qi(factory, &IID_DXGI_FACTORY5, &mut fac5)
            };
            if qi_hr < 0 || fac5.is_null() { return false; }
            let mut allow: u32 = 0;
            // SAFETY: `IDXGIFactory5::CheckFeatureSupport` = slot 28; `allow` is a 4-byte stack out-value.
            let ok = unsafe {
                let check: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HRESULT = com_fn(fac5, 28);
                check(fac5, DXGI_FEATURE_PRESENT_ALLOW_TEARING, core::ptr::from_mut(&mut allow).cast(), 4)
            } >= 0 && allow != 0;
            com_release(fac5);
            ok
        }

        fn pick_adapter(factory: *mut c_void, create_dev: PfnCreateDevice, filter: &AdapterFilter) -> Result<(*mut c_void, u64, &'static str), FfiError> {
            // SAFETY: `IDXGIFactory1::EnumAdapters1` is vtable slot 12 on live `factory`.
            let enum_ad: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT = unsafe { com_fn(factory, 12) };
            let (mut raw_ads, mut infos, mut ids) = (Vec::new(), Vec::new(), Vec::new());
            for idx in 0..16u32 {
                let mut ad: *mut c_void = null_mut();
                // SAFETY: `factory` is live and `ad` is a stack out-pointer.
                if unsafe { enum_ad(factory, idx, &mut ad) } < 0 || ad.is_null() { break; }
                // Probe D3D12 FL 11_0 support (`ppDevice == NULL` returns `S_FALSE` >= 0 when supported)
                // so D3D11-only adapters (e.g., legacy Intel HD 4000 iGPU paired with a discrete GTX 750) are skipped.
                // SAFETY: standard Microsoft D3D12 adapter capability probe with null `ppDevice`.
                if unsafe { create_dev(ad, 0xb000, &IID_DEVICE, null_mut()) } < 0 {
                    com_release(ad);
                    continue;
                }
                let mut d = core::mem::MaybeUninit::<DXGI_ADAPTER_DESC1>::zeroed();
                // SAFETY: `IDXGIAdapter1::GetDesc1` = slot 10; `d` is initialized on success (`hr >= 0`).
                let desc_opt = unsafe {
                    let get_desc: unsafe extern "system" fn(*mut c_void, *mut DXGI_ADAPTER_DESC1) -> HRESULT = com_fn(ad, 10);
                    (get_desc(ad, d.as_mut_ptr()) >= 0).then(|| d.assume_init())
                };
                if let Some(d) = desc_opt {
                    let software = (d.Flags & 2) != 0;
                    let dev_type = if software { DeviceType::Cpu } else if d.DedicatedVideoMemory >= (256 << 20) { DeviceType::DiscreteGpu } else { DeviceType::IntegratedGpu };
                    let vram = (d.DedicatedVideoMemory as u64).max(d.SharedSystemMemory as u64);
                    let aid = (u64::from(d.VendorId) << 32) | (u64::from(d.DeviceId) << 16) | u64::from(d.Revision & 0xffff);
                    infos.push(AdapterInfo { name: String::from("D3D12 GPU"), driver_name: String::from("D3D12"), device_type: dev_type, vendor_id: d.VendorId, device_id: d.DeviceId, vram_bytes: vram });
                    raw_ads.push(ad);
                    ids.push(aid);
                } else { com_release(ad); }
            }
            let chosen = match filter.select_hardware(&infos) {
                HardwareSelection::Hardware(info) => infos.iter().position(|x| core::ptr::eq(x, info)),
                HardwareSelection::FallbackToCpu { reason, .. } => {
                    for ad in raw_ads { com_release(ad); }
                    return Err(FfiError::NoHardwareAdapter(reason));
                }
            };
            let Some(idx) = chosen else {
                for ad in raw_ads { com_release(ad); }
                return Err(FfiError::NoHardwareAdapter(FallbackReason::NoAdaptersFound));
            };
            let label = if infos[idx].device_type == DeviceType::DiscreteGpu { "Direct3D 12 (Discrete GPU)" } else { "Direct3D 12 (Integrated GPU)" };
            let adapter_id = ids[idx];
            let mut out = null_mut();
            for (i, ad) in raw_ads.into_iter().enumerate() { if i == idx { out = ad; } else { com_release(ad); } }
            Ok((out, adapter_id, label))
        }

        fn create_queue(device: *mut c_void) -> Result<*mut c_void, FfiError> {
            let (desc, mut out) = (D3D12_COMMAND_QUEUE_DESC { Type: 0, Priority: 0, Flags: 0, NodeMask: 0 }, null_mut());
            // SAFETY: `ID3D12Device::CreateCommandQueue` = slot 8 on live `device`.
            hr("CreateCommandQueue", unsafe {
                let f: unsafe extern "system" fn(*mut c_void, *const D3D12_COMMAND_QUEUE_DESC, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(device, 8);
                f(device, &desc, &IID_CMD_QUEUE, &mut out)
            })?;
            Ok(out)
        }
        fn create_alloc(device: *mut c_void) -> Result<*mut c_void, FfiError> {
            let mut out = null_mut();
            // SAFETY: `ID3D12Device::CreateCommandAllocator` = slot 9 on live `device`.
            hr("CreateCommandAllocator", unsafe {
                let f: unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(device, 9);
                f(device, 0, &IID_CMD_ALLOC, &mut out)
            })?;
            Ok(out)
        }
        fn create_cmd_list(device: *mut c_void, alloc: *mut c_void) -> Result<Cl, FfiError> {
            let mut out = null_mut();
            // SAFETY: `ID3D12Device::CreateCommandList` = slot 12 on live `device` and `alloc`.
            hr("CreateCommandList", unsafe {
                let f: unsafe extern "system" fn(*mut c_void, u32, u32, *mut c_void, *mut c_void, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(device, 12);
                f(device, 0, 0, alloc, null_mut(), &IID_CMD_LIST, &mut out)
            })?;
            let cl = out.cast::<ID3D12GraphicsCommandList>();
            // SAFETY: newly created command list is open and closed immediately before first frame reset.
            let _ = unsafe { ((*(*cl).lp_vtbl).Close)(cl) };
            Ok(cl)
        }
        fn create_heap(device: *mut c_void, ty: u32, num: u32, flags: u32) -> Result<(*mut c_void, u32, D3D12_CPU_DESCRIPTOR_HANDLE), FfiError> {
            let (desc, mut heap) = (D3D12_DESCRIPTOR_HEAP_DESC { Type: ty, NumDescriptors: num, Flags: flags, NodeMask: 0 }, null_mut());
            // SAFETY: `ID3D12Device::CreateDescriptorHeap` = slot 14 on live `device`.
            hr("CreateDescriptorHeap", unsafe {
                let f: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(device, 14);
                f(device, &desc, &IID_DESC_HEAP, &mut heap)
            })?;
            // SAFETY: `ID3D12Device::GetDescriptorHandleIncrementSize` = slot 15 on live `device`.
            let inc = unsafe {
                let inc_f: unsafe extern "system" fn(*mut c_void, u32) -> u32 = com_fn(device, 15);
                inc_f(device, ty)
            };
            let mut h = D3D12_CPU_DESCRIPTOR_HANDLE::default();
            // SAFETY: MSVC x64 virtual struct-return ABI passes hidden out-pointer as arg 2 (slot 9).
            unsafe {
                let get_cpu: unsafe extern "system" fn(*mut c_void, *mut D3D12_CPU_DESCRIPTOR_HANDLE) -> *mut D3D12_CPU_DESCRIPTOR_HANDLE = com_fn(heap, 9);
                get_cpu(heap, &mut h);
            }
            Ok((heap, inc, h))
        }
        fn create_srv_heap(device: *mut c_void, num: u32) -> Result<(*mut c_void, u32, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_GPU_DESCRIPTOR_HANDLE), FfiError> {
            let (heap, inc, cpu) = Self::create_heap(device, 0, num, 1)?;
            let mut gpu = D3D12_GPU_DESCRIPTOR_HANDLE::default();
            // SAFETY: slot 10 `GetGPUDescriptorHandleForHeapStart` with MSVC hidden out-pointer ABI.
            unsafe {
                let get_gpu: unsafe extern "system" fn(*mut c_void, *mut D3D12_GPU_DESCRIPTOR_HANDLE) -> *mut D3D12_GPU_DESCRIPTOR_HANDLE = com_fn(heap, 10);
                get_gpu(heap, &mut gpu);
            }
            Ok((heap, inc, cpu, gpu))
        }
        fn create_fence(device: *mut c_void) -> Result<(*mut c_void, *mut c_void), FfiError> {
            let mut fence = null_mut();
            // SAFETY: `ID3D12Device::CreateFence` = slot 36 on live `device`.
            hr("CreateFence", unsafe {
                let f: unsafe extern "system" fn(*mut c_void, u64, u32, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(device, 36);
                f(device, 0, 0, &IID_FENCE, &mut fence)
            })?;
            // SAFETY: Win32 `CreateEventW` with null security/name creates an anonymous auto-reset event.
            let ev = unsafe { CreateEventW(null(), 0, 0, null()) };
            if ev.is_null() { com_release(fence); return Err(FfiError::Backend("CreateEventW failed")); }
            Ok((fence, ev))
        }
        fn build_root_sig(device: *mut c_void, ser: PfnSerializeRootSig, num_consts: u32, num_srvs: u32) -> Result<*mut c_void, FfiError> {
            let range = D3D12_DESCRIPTOR_RANGE { RangeType: 0, NumDescriptors: num_srvs, BaseShaderRegister: 0, RegisterSpace: 0, OffsetInDescriptorsFromTableStart: u32::MAX };
            let params = [
                D3D12_ROOT_PARAMETER { ParameterType: 1, u: D3D12_ROOT_PARAMETER_UNION { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: num_consts } }, ShaderVisibility: 0 },
                D3D12_ROOT_PARAMETER { ParameterType: 0, u: D3D12_ROOT_PARAMETER_UNION { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range } }, ShaderVisibility: 0 },
            ];
            let samp = D3D12_STATIC_SAMPLER_DESC { Filter: 0x15, AddressU: 3, AddressV: 3, AddressW: 3, MipLODBias: 0.0, MaxAnisotropy: 1, ComparisonFunc: 1, BorderColor: 0, MinLOD: 0.0, MaxLOD: f32::MAX, ShaderRegister: 0, RegisterSpace: 0, ShaderVisibility: 5 };
            let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 2, pParameters: params.as_ptr(), NumStaticSamplers: 1, pStaticSamplers: &samp, Flags: 0 };
            let (mut blob, mut err) = (null_mut(), null_mut());
            // SAFETY: `desc` and all nested parameter/sampler slices live on the stack for the call.
            let r = unsafe { ser(&desc, 1, &mut blob, &mut err) };
            com_release(err);
            hr("D3D12SerializeRootSignature", r)?;
            let bytes = blob_bytes(blob);
            com_release(blob);
            let mut out = null_mut();
            // SAFETY: `ID3D12Device::CreateRootSignature` = slot 16; `bytes` holds valid serialized root-sig blob.
            hr("CreateRootSignature", unsafe {
                let f: unsafe extern "system" fn(*mut c_void, u32, *const c_void, usize, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(device, 16);
                f(device, 0, bytes.as_ptr().cast(), bytes.len(), &IID_ROOT_SIG, &mut out)
            })?;
            Ok(out)
        }
        fn create_buffer(device: *mut c_void, heap_ty: u32, bytes: usize, init_state: u32) -> Result<*mut c_void, FfiError> {
            let hp = D3D12_HEAP_PROPERTIES { Type: heap_ty, CPUPageProperty: 0, MemoryPoolPreference: 0, CreationNodeMask: 1, VisibleNodeMask: 1 };
            let rd = D3D12_RESOURCE_DESC { Dimension: 1, Alignment: 0, Width: bytes as u64, Height: 1, DepthOrArraySize: 1, MipLevels: 1, Format: 0, SampleCount: 1, SampleQuality: 0, Layout: 1, Flags: 0 };
            let mut out = null_mut();
            // SAFETY: `ID3D12Device::CreateCommittedResource` = slot 27 on live `device`.
            hr("CreateCommittedResource(buf)", unsafe {
                let f: unsafe extern "system" fn(*mut c_void, *const D3D12_HEAP_PROPERTIES, u32, *const D3D12_RESOURCE_DESC, u32, *const D3D12_CLEAR_VALUE, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(device, 27);
                f(device, &hp, 0, &rd, init_state, null(), &IID_RESOURCE, &mut out)
            })?;
            Ok(out)
        }

        // ---- Cache & Lazy Shader / PSO Compilation ----

        fn cache_get(&self, tag: u8, key: u64) -> Option<&[u8]> {
            self.cache_entries.iter().find(|&&(t, k, _)| t == tag && k == key).map(|(_, _, b)| b.as_slice())
        }
        fn cache_put(&mut self, tag: u8, key: u64, bytes: Vec<u8>) {
            if bytes.is_empty() { return; }
            if let Some(entry) = self.cache_entries.iter_mut().find(|e| e.0 == tag && e.1 == key) {
                entry.2 = bytes;
            } else {
                self.cache_entries.push((tag, key, bytes));
            }
            self.pipeline_cache_dirty = true;
        }
        /// Persists any newly compiled DXBC / PSO blobs atomically to disk.
        pub fn save_pipeline_cache(&mut self) {
            if !self.pipeline_cache_dirty { return; }
            let Some(path) = self.cache_path.as_ref() else { return };
            let encoded = encode_pipeline_cache(&self.cache_entries);
            if write_cache_atomic(path, &encoded).is_ok() { self.pipeline_cache_dirty = false; }
        }

        fn compile_hlsl_cached(&mut self, key: u64, src: &str, entry: &core::ffi::CStr, target: &core::ffi::CStr, defines: &[D3D_SHADER_MACRO]) -> Result<Vec<u8>, FfiError> {
            if let Some(hit) = self.cache_get(CACHE_TAG_DXBC, key) { return Ok(hit.to_vec()); }
            let (mut blob, mut err) = (null_mut(), null_mut());
            let defs_ptr = if defines.is_empty() { null() } else { defines.as_ptr() };
            // SAFETY: `src`, `entry`, `target`, and null-terminated `defines` are valid for the call.
            let r = unsafe { (self.compile_fn)(src.as_ptr(), src.len(), c"morf.hlsl".as_ptr(), defs_ptr, null(), entry.as_ptr(), target.as_ptr(), 1 << 15, 0, &mut blob, &mut err) };
            com_release(err);
            hr("D3DCompile", r)?;
            let bytes = blob_bytes(blob);
            com_release(blob);
            if bytes.is_empty() { return Err(FfiError::Backend("D3DCompile returned empty DXBC")); }
            self.cache_put(CACHE_TAG_DXBC, key, bytes.clone());
            Ok(bytes)
        }

        #[allow(clippy::too_many_arguments)]
        fn make_pso_cached(&mut self, rs: *mut c_void, rs_id: u64, vs_key: u64, vs: &[u8], ps_key: u64, ps: &[u8], fmt: u32, att: D3D12_RENDER_TARGET_BLEND_DESC) -> Result<*mut c_void, FfiError> {
            let pso_key = hash_u64(&[rs_id, vs_key, ps_key, u64::from(fmt), blend_cache_id(&att)]);
            let z = D3D12_SHADER_BYTECODE { pShaderBytecode: null(), BytecodeLength: 0 };
            let dso = D3D12_DEPTH_STENCILOP_DESC { StencilFailOp: 1, StencilDepthFailOp: 1, StencilPassOp: 1, StencilFunc: 8 };
            let mut fmts = [0u32; 8]; fmts[0] = fmt;
            let mut rtb = [rt_blend(None); 8]; rtb[0] = att;
            let cached_blob = self.cache_get(CACHE_TAG_PSO, pso_key).map(<[u8]>::to_vec);
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: rs,
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
                DS: z, HS: z, GS: z,
                StreamOutput: D3D12_STREAM_OUTPUT_DESC { pSODeclaration: null(), NumEntries: 0, pBufferStrides: null(), NumStrides: 0, RasterizedStream: 0 },
                BlendState: D3D12_BLEND_DESC { AlphaToCoverageEnable: 0, IndependentBlendEnable: 0, RenderTarget: rtb },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC { FillMode: 3, CullMode: 1, FrontCounterClockwise: 0, DepthBias: 0, DepthBiasClamp: 0.0, SlopeScaledDepthBias: 0.0, DepthClipEnable: 1, MultisampleEnable: 0, AntialiasedLineEnable: 0, ForcedSampleCount: 0, ConservativeRaster: 0 },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC { DepthEnable: 0, DepthWriteMask: 0, DepthFunc: 8, StencilEnable: 0, StencilReadMask: 0xff, StencilWriteMask: 0xff, FrontFace: dso, BackFace: dso },
                InputLayout: D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: null(), NumElements: 0 },
                IBStripCutValue: 0, PrimitiveTopologyType: 3, NumRenderTargets: 1, RTVFormats: fmts, DSVFormat: 0,
                SampleCount: 1, SampleQuality: 0, NodeMask: 0,
                CachedPSO: match cached_blob.as_deref() {
                    Some(b) => D3D12_CACHED_PIPELINE_STATE { pCachedBlob: b.as_ptr().cast(), CachedBlobSizeInBytes: b.len() },
                    None => D3D12_CACHED_PIPELINE_STATE { pCachedBlob: null(), CachedBlobSizeInBytes: 0 },
                },
                Flags: 0,
            };
            // SAFETY: `ID3D12Device::CreateGraphicsPipelineState` = slot 10; `desc` references live slices.
            let create_pso: unsafe extern "system" fn(*mut c_void, *const D3D12_GRAPHICS_PIPELINE_STATE_DESC, *const Guid, *mut *mut c_void) -> HRESULT = unsafe { com_fn(self.device, 10) };
            let mut out = null_mut();
            // SAFETY: `self.device` is live and `desc` + `out` live on the stack.
            let mut code = unsafe { create_pso(self.device, &desc, &IID_PSO, &mut out) };
            let mut used_cache = cached_blob.is_some();
            if code < 0 && used_cache {
                // Driver update or adapter mismatch invalidated the cached PSO blob: rebuild cleanly.
                desc.CachedPSO = D3D12_CACHED_PIPELINE_STATE { pCachedBlob: null(), CachedBlobSizeInBytes: 0 };
                out = null_mut();
                // SAFETY: `self.device` is live and `desc` has null cached blob.
                code = unsafe { create_pso(self.device, &desc, &IID_PSO, &mut out) };
                used_cache = false;
            }
            self.check_hr("CreateGraphicsPipelineState", code)?;
            if !used_cache {
                let mut blob = null_mut();
                // SAFETY: `ID3D12PipelineState::GetCachedBlob` = slot 8 on newly created PSO `out`.
                let blob_hr = unsafe {
                    let get_blob: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT = com_fn(out, 8);
                    get_blob(out, &mut blob)
                };
                if blob_hr >= 0 && !blob.is_null() {
                    let bytes = blob_bytes(blob);
                    com_release(blob);
                    self.cache_put(CACHE_TAG_PSO, pso_key, bytes);
                }
            }
            Ok(out)
        }

        fn ensure_quad_vs(&mut self) -> Result<(u64, Vec<u8>), FfiError> {
            if let Some(v) = self.quad_vs.as_ref() { return Ok(v.clone()); }
            let key = hash_u64(&[1, builtin_shader_fingerprint()]);
            let bytes = self.compile_hlsl_cached(key, QUAD_HLSL_SRC, c"VSMain", c"vs_5_1", &[])?;
            self.quad_vs = Some((key, bytes.clone()));
            Ok((key, bytes))
        }
        fn ensure_quad_ps(&mut self, has_clip: bool) -> Result<(u64, Vec<u8>), FfiError> {
            let idx = usize::from(has_clip);
            if let Some(v) = self.quad_ps[idx].as_ref() { return Ok(v.clone()); }
            let key = hash_u64(&[2, builtin_shader_fingerprint(), idx as u64]);
            let defs = [
                D3D_SHADER_MACRO { Name: c"HAS_CLIP".as_ptr(), Definition: if has_clip { c"1".as_ptr() } else { c"0".as_ptr() } },
                D3D_SHADER_MACRO { Name: null(), Definition: null() },
            ];
            let bytes = self.compile_hlsl_cached(key, QUAD_HLSL_SRC, c"PSMain", c"ps_5_1", &defs)?;
            self.quad_ps[idx] = Some((key, bytes.clone()));
            Ok((key, bytes))
        }
        fn ensure_stroke_vs(&mut self) -> Result<(u64, Vec<u8>), FfiError> {
            if let Some(v) = self.stroke_vs.as_ref() { return Ok(v.clone()); }
            let key = hash_u64(&[3, builtin_shader_fingerprint()]);
            let bytes = self.compile_hlsl_cached(key, STROKE_HLSL_SRC, c"StrokeVS", c"vs_5_1", &[])?;
            self.stroke_vs = Some((key, bytes.clone()));
            Ok((key, bytes))
        }
        fn ensure_stroke_ps(&mut self, has_clip: bool, has_grad: bool) -> Result<(u64, Vec<u8>), FfiError> {
            let idx = usize::from(has_clip) | (usize::from(has_grad) << 1);
            if let Some(v) = self.stroke_ps[idx].as_ref() { return Ok(v.clone()); }
            let key = hash_u64(&[4, builtin_shader_fingerprint(), idx as u64]);
            let defs = [
                D3D_SHADER_MACRO { Name: c"HAS_CLIP".as_ptr(), Definition: if has_clip { c"1".as_ptr() } else { c"0".as_ptr() } },
                D3D_SHADER_MACRO { Name: c"STROKE_GRAD".as_ptr(), Definition: if has_grad { c"1".as_ptr() } else { c"0".as_ptr() } },
                D3D_SHADER_MACRO { Name: null(), Definition: null() },
            ];
            let bytes = self.compile_hlsl_cached(key, STROKE_HLSL_SRC, c"StrokePS", c"ps_5_1", &defs)?;
            self.stroke_ps[idx] = Some((key, bytes.clone()));
            Ok((key, bytes))
        }
        fn ensure_post_vs(&mut self) -> Result<(u64, Vec<u8>), FfiError> {
            if let Some(v) = self.post_vs.as_ref() { return Ok(v.clone()); }
            let key = hash_u64(&[5, builtin_shader_fingerprint()]);
            let bytes = self.compile_hlsl_cached(key, POST_HLSL_SRC, c"PostVS", c"vs_5_1", &[])?;
            self.post_vs = Some((key, bytes.clone()));
            Ok((key, bytes))
        }
        fn ensure_post_ps(&mut self) -> Result<(u64, Vec<u8>), FfiError> {
            if let Some(v) = self.post_ps.as_ref() { return Ok(v.clone()); }
            let key = hash_u64(&[6, builtin_shader_fingerprint()]);
            let bytes = self.compile_hlsl_cached(key, POST_HLSL_SRC, c"PostPS", c"ps_5_1", &[])?;
            self.post_ps = Some((key, bytes.clone()));
            Ok((key, bytes))
        }

        fn quad_pipe(&mut self, fmt: u32, has_clip: bool) -> Result<*mut c_void, FfiError> {
            let hc = u32::from(has_clip);
            if let Some(&(_, _, pso)) = self.quad_pipes.iter().find(|&&(f, c, _)| f == fmt && c == hc) { return Ok(pso); }
            let (vk, vs) = self.ensure_quad_vs()?;
            let (pk, ps) = self.ensure_quad_ps(has_clip)?;
            let pso = self.make_pso_cached(self.quad_rs, 1, vk, &vs, pk, &ps, fmt, rt_blend(Some((2, 6, 1))))?;
            self.quad_pipes.push((fmt, hc, pso));
            Ok(pso)
        }
        fn stroke_pipe(&mut self, fmt: u32, spec: u32) -> Result<*mut c_void, FfiError> {
            let key_bits = spec & 6;
            if let Some(&(_, _, pso)) = self.stroke_pipes.iter().find(|&&(f, s, _)| f == fmt && s == key_bits) { return Ok(pso); }
            let (vk, vs) = self.ensure_stroke_vs()?;
            let (pk, ps) = self.ensure_stroke_ps((spec & 2) != 0, (spec & 4) != 0)?;
            let pso = self.make_pso_cached(self.quad_rs, 1, vk, &vs, pk, &ps, fmt, rt_blend(Some((2, 6, 1))))?;
            self.stroke_pipes.push((fmt, key_bits, pso));
            Ok(pso)
        }
        fn stroke_cov_pipe(&mut self) -> Result<*mut c_void, FfiError> {
            if !self.stroke_cov_pipe.is_null() { return Ok(self.stroke_cov_pipe); }
            let (vk, vs) = self.ensure_stroke_vs()?;
            let (pk, ps) = self.ensure_stroke_ps(false, false)?;
            self.stroke_cov_pipe = self.make_pso_cached(self.quad_rs, 1, vk, &vs, pk, &ps, DXGI_FORMAT_R16G16B16A16_FLOAT, rt_blend(Some((2, 2, 5))))?;
            Ok(self.stroke_cov_pipe)
        }
        fn glyph_bake_pipe(&mut self) -> Result<*mut c_void, FfiError> {
            if !self.glyph_bake_pipe.is_null() { return Ok(self.glyph_bake_pipe); }
            let (vk, vs) = self.ensure_quad_vs()?;
            let (pk, ps) = self.ensure_quad_ps(false)?;
            self.glyph_bake_pipe = self.make_pso_cached(self.quad_rs, 1, vk, &vs, pk, &ps, DXGI_FORMAT_R16_FLOAT, rt_blend(None))?;
            Ok(self.glyph_bake_pipe)
        }
        fn ensure_post_pipes(&mut self, need_over: bool) -> Result<(), FfiError> {
            let need = [true, true, need_over];
            if (0..3).all(|i| !need[i] || !self.post_pipes[i].is_null()) { return Ok(()); }
            let (vk, vs) = self.ensure_post_vs()?;
            let (pk, ps) = self.ensure_post_ps()?;
            let blends = [None, Some((2, 2, 1)), Some((2, 6, 1))];
            for i in 0..3 {
                if need[i] && self.post_pipes[i].is_null() {
                    self.post_pipes[i] = self.make_pso_cached(self.post_rs, 2, vk, &vs, pk, &ps, DXGI_FORMAT_R16G16B16A16_FLOAT, rt_blend(blends[i]))?;
                }
            }
            Ok(())
        }
        fn present_pipe(&mut self, fmt: u32) -> Result<*mut c_void, FfiError> {
            if let Some(&(_, pso)) = self.present_pipes.iter().find(|&&(f, _)| f == fmt) { return Ok(pso); }
            let (vk, vs) = self.ensure_post_vs()?;
            let (pk, ps) = self.ensure_post_ps()?;
            let pso = self.make_pso_cached(self.post_rs, 2, vk, &vs, pk, &ps, fmt, rt_blend(None))?;
            self.present_pipes.push((fmt, pso));
            Ok(pso)
        }

        // ---- Descriptor Helpers ----

        #[inline] fn rtv_at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE { D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.rtv_cpu_start.ptr + (slot * self.rtv_inc) as usize } }
        #[inline] fn srv_cpu_at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE { D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.srv_cpu_start.ptr + (slot * self.srv_inc) as usize } }
        #[inline] fn srv_gpu_at(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE { D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.srv_gpu_start.ptr + u64::from(slot * self.srv_inc) } }
        #[inline] fn slot_rtv(&self, k: usize, off: u32) -> u32 { RTV_SLOT_BASE + (k as u32) * RTV_SLOT_STRIDE + off }
        #[inline] fn slot_srv_base(&self, k: usize) -> u32 { (k as u32) * effects::SRV_PER_SLOT }
        fn write_rtv(&self, slot: u32, res: *mut c_void, format: u32) { write_rtv_raw(self.device, self.rtv_at(slot), res, format); }
        fn write_tex_srv(&self, slot: u32, res: *mut c_void, format: u32) { write_tex_srv_raw(self.device, self.srv_cpu_at(slot), res, format); }
        fn write_buf_srv(&self, slot: u32, res: *mut c_void, first_elem: u64, num_elems: u32, stride: u32) {
            write_buf_srv_raw(self.device, self.srv_cpu_at(slot), res, first_elem, num_elems, stride);
        }

        // ---- Public Queries & Controls (Vulkan + Metal PR #691 Parity) ----

        #[must_use] pub const fn tier_label(&self) -> &'static str { self.tier_label }
        #[must_use] pub const fn compute_capability(&self) -> morf_hal_core::ComputeCapability { morf_hal_core::ComputeCapability::unsupported() }
        #[must_use] pub const fn supports_compute(&self) -> bool { false }
        #[must_use] pub const fn last_gpu_ns(&self) -> Option<u64> { None }
        #[must_use] pub const fn direct(&self) -> bool { self.direct }
        #[must_use] pub const fn is_device_lost(&self) -> bool { self.device_lost }
        #[must_use] pub const fn pipeline_cache_loaded_bytes(&self) -> usize { self.pipeline_cache_loaded_bytes }
        #[must_use] pub fn atlas_staging_slice(&self, slot: usize) -> (usize, usize) { atlas_staging_range(self.staging.ring_capacity, slot) }
        #[must_use] pub fn in_flight_slots(&self) -> usize {
            let done = self.fence_completed();
            self.slot_fences.iter().filter(|&&v| v > done).count()
        }
        #[must_use] pub fn compiled_pipeline_count(&self) -> usize {
            self.quad_pipes.len() + self.stroke_pipes.len()
                + usize::from(!self.stroke_cov_pipe.is_null())
                + usize::from(!self.glyph_bake_pipe.is_null())
                + self.post_pipes.iter().filter(|p| !p.is_null()).count()
                + self.present_pipes.len() + self.blended_pipes.len() + self.effect_shaders.len()
        }
        pub fn set_glyph_bake(&mut self, bake: Option<(u32, u32, bool)>) { self.glyph_bake = bake; }
        pub fn set_frame_spec(&mut self, has_clip: bool, has_stroke_grad: bool) {
            self.frame_spec = Some((u32::from(has_clip) << 1) | (u32::from(has_stroke_grad) << 2));
        }
        pub fn set_damage_tiles(&mut self, tiles: &[[u32; 4]]) {
            let n = tiles.len().min(self.damage_tiles.len());
            self.damage_tiles[..n].copy_from_slice(&tiles[..n]);
            self.damage_tiles_len = n;
        }
        pub fn set_vsync(&mut self, vsync: bool) { self.vsync = vsync; }
        pub fn set_present_config(&mut self, config: Option<PresentConfig>) { if self.config != config { self.ages.invalidate(); self.config = config; } }
        #[must_use] pub fn keeps_target(&self, viewport: [u32; 2]) -> bool {
            let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), viewport.map(u64::from));
            self.target.is_some() && vw <= cw && vh <= ch && 4 * vw * vh >= cw * ch
        }
        fn ldr_format(&self) -> Option<u32> {
            let cfg = self.config.or_else(|| self.swapchain.is_some().then(PresentConfig::default))?;
            if !cfg.direct || cfg.bloom_intensity > 0.0 || (cfg.exposure - 1.0).abs() > 1e-4 || !self.opaque { return None; }
            Some(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB)
        }
        fn needs_hdr(&self, hdr_peak: f32, effects: bool) -> bool { effects || hdr_peak > 1.0 || self.ldr_format().is_none() }
        fn frame_format(&self, hdr: bool, changed: bool) -> u32 {
            if hdr || (changed && self.frames < self.hdr_until) { return DXGI_FORMAT_R16G16B16A16_FLOAT; }
            self.ldr_format().unwrap_or(DXGI_FORMAT_R16G16B16A16_FLOAT)
        }
        #[must_use] pub fn switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool {
            let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
            damage.is_some() && changed && self.target.is_some_and(|(_, fmt, _)| fmt != self.frame_format(self.needs_hdr(hdr_peak, effects), changed))
        }

        // ---- Fence, 3-Slot Wait & Deferred COM Release Graveyard ----

        fn check_hr(&mut self, call: &'static str, code: HRESULT) -> Result<(), FfiError> {
            if code >= 0 { return Ok(()); }
            if is_device_lost_hr(code) { self.device_lost = true; }
            Err(FfiError::Backend(call))
        }
        fn fence_completed(&self) -> u64 {
            // SAFETY: `ID3D12Fence::GetCompletedValue` = slot 8 on live `self.fence`.
            unsafe {
                let get_val: unsafe extern "system" fn(*mut c_void) -> u64 = com_fn(self.fence, 8);
                get_val(self.fence)
            }
        }
        fn retire(&mut self, obj: *mut c_void) {
            if !obj.is_null() { self.graveyard.push((self.fence_val, obj, false)); }
        }
        fn retire_mapped(&mut self, obj: *mut c_void) {
            if !obj.is_null() { self.graveyard.push((self.fence_val, obj, true)); }
        }
        fn reap_graveyard(&mut self, completed: u64) {
            self.graveyard.retain(|&(f, obj, mapped)| {
                if f <= completed {
                    if mapped {
                        // SAFETY: `ID3D12Resource::Unmap` = slot 9; GPU completed fence `f`.
                        unsafe {
                            let unmap: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RANGE) = com_fn(obj, 9);
                            unmap(obj, 0, null());
                        }
                    }
                    com_release(obj);
                    false
                } else {
                    true
                }
            });
        }
        fn wait_for_fence(&mut self, target: u64) -> Result<(), FfiError> {
            if target == 0 { return Ok(()); }
            let done = self.fence_completed();
            if done == u64::MAX {
                self.device_lost = true;
                return Err(FfiError::Backend("D3D12 device removed during fence query"));
            }
            if done < target {
                // SAFETY: `ID3D12Fence::SetEventOnCompletion` = slot 9 on live `self.fence` and `self.fence_event`.
                let set_hr = unsafe {
                    let set_ev: unsafe extern "system" fn(*mut c_void, u64, *mut c_void) -> HRESULT = com_fn(self.fence, 9);
                    set_ev(self.fence, target, self.fence_event)
                };
                self.check_hr("ID3D12Fence::SetEventOnCompletion", set_hr)?;
                // SAFETY: `self.fence_event` is a live Win32 event handle owned by `self`.
                unsafe { WaitForSingleObject(self.fence_event, 0xFFFF_FFFF) };
                let after = self.fence_completed();
                if after == u64::MAX {
                    self.device_lost = true;
                    return Err(FfiError::Backend("D3D12 device removed during fence wait"));
                }
                self.reap_graveyard(after);
            } else {
                self.reap_graveyard(done);
            }
            Ok(())
        }
        fn wait_slot(&mut self, slot: usize) -> Result<(), FfiError> {
            let target = self.slot_fences[slot % FRAMES_IN_FLIGHT];
            self.wait_for_fence(target)
        }
        fn signal_slot(&mut self, slot: usize) -> Result<(), FfiError> {
            self.fence_val += 1;
            // SAFETY: `ID3D12CommandQueue::Signal` = slot 14 on live `self.queue` and `self.fence`.
            let r = unsafe {
                let sig: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> HRESULT = com_fn(self.queue, 14);
                sig(self.queue, self.fence, self.fence_val)
            };
            self.check_hr("ID3D12CommandQueue::Signal", r)?;
            self.slot_fences[slot % FRAMES_IN_FLIGHT] = self.fence_val;
            Ok(())
        }
        pub fn finish(&mut self) -> Result<(), FfiError> {
            self.fence_val += 1;
            let target = self.fence_val;
            // SAFETY: `ID3D12CommandQueue::Signal` = slot 14 on live `self.queue` and `self.fence`.
            let r = unsafe {
                let sig: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> HRESULT = com_fn(self.queue, 14);
                sig(self.queue, self.fence, target)
            };
            self.check_hr("ID3D12CommandQueue::Signal", r)?;
            self.wait_for_fence(target)
        }

        // ---- Staging, GPU-Timeline Records Buffer & Resource Pools ----

        fn ensure_staging(&mut self, ring_len: usize) -> Result<(), FfiError> {
            if ring_len <= self.staging.ring_capacity && !self.staging.resource.is_null() { return Ok(()); }
            let (ring_cap, cap) = staging_layout(ring_len).ok_or(FfiError::Backend("D3D12 staging capacity overflow"))?;
            let res = Self::create_buffer(self.device, 2, cap, STATE_GENERIC_READ)?;
            let (read_empty, mut ptr) = (D3D12_RANGE { Begin: 0, End: 0 }, null_mut());
            // SAFETY: `ID3D12Resource::Map` = slot 8 on newly created upload buffer `res`.
            let map_hr = unsafe {
                let map: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RANGE, *mut *mut c_void) -> HRESULT = com_fn(res, 8);
                map(res, 0, &read_empty, &mut ptr)
            };
            if let Err(e) = hr("ID3D12Resource::Map", map_hr) {
                com_release(res);
                return Err(e);
            }
            if !self.staging.ptr.is_null() && self.staging.ring_capacity > 0 {
                // SAFETY: preserves any already-staged bytes for the current frame across ring growth; buffers are disjoint.
                unsafe { core::ptr::copy_nonoverlapping(self.staging.ptr, ptr.cast(), self.staging.ring_capacity.min(ring_cap)); }
            }
            let old = self.staging.resource;
            self.retire_mapped(old);
            self.staging = D3d12Staging { resource: res, ptr: ptr.cast(), ring_capacity: ring_cap, atlas_offset: ring_cap, capacity: cap };
            Ok(())
        }
        fn ensure_records(&mut self, needed: usize) -> Result<(), FfiError> {
            let need = needed.max(256);
            if need <= self.records_capacity && !self.records_buf.is_null() { return Ok(()); }
            let cap = need.max(192 * 1024).next_power_of_two();
            // DEFAULT heap (type 1): GPU-local VRAM, updated via CopyBufferRegion on the GPU timeline.
            let res = Self::create_buffer(self.device, 1, cap, STATE_ALL_SHADER_RESOURCE)?;
            let old = core::mem::replace(&mut self.records_buf, res);
            self.records_capacity = cap;
            if !old.is_null() {
                if self.records_used > 0 {
                    if self.records_grown_from.is_some() {
                        self.retire(old);
                    } else {
                        self.records_grown_from = Some((self.records_used, old));
                    }
                } else {
                    self.retire(old);
                }
            }
            Ok(())
        }
        /// Waits for in-flight slot `slot % FRAMES_IN_FLIGHT` and returns the mapped ring slice for CPU writes.
        pub fn ring_slot_mut(&mut self, len: usize, slot: usize) -> Result<&mut [u8], FfiError> {
            let k = slot % FRAMES_IN_FLIGHT;
            self.wait_slot(k)?;
            self.ensure_staging(len)?;
            self.active_slot = k;
            // SAFETY: upload heap is persistently mapped for `ring_capacity >= len` bytes; slot `k` completed on GPU.
            Ok(unsafe { core::slice::from_raw_parts_mut(self.staging.ptr, len) })
        }
        /// Drains all in-flight GPU work before returning a mutable staging slice.
        ///
        /// Callers that do not supply a `TripleRingBuffer` slot index may diverge from `active_slot`
        /// across idle, skipped, or `NeedsFullFrame` frames; draining prevents upload-heap races.
        /// Prefer [`Self::ring_slot_mut`] for 1:1 3-slot pipelining.
        pub fn ring_mut(&mut self, len: usize) -> Result<&mut [u8], FfiError> {
            self.finish()?;
            self.ensure_staging(len)?;
            // SAFETY: upload heap is persistently mapped for `ring_capacity >= len` bytes; all in-flight GPU work completed.
            Ok(unsafe { core::slice::from_raw_parts_mut(self.staging.ptr, len) })
        }

        pub fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
            let res = create_tex2d(self.device, desc.width, desc.height, atlas_dxgi(desc.format), 0, STATE_PIXEL_SHADER_RESOURCE)?;
            if let Some(pos) = self.atlases.iter().position(|(_, d)| d.id == desc.id) {
                let old = self.atlases.swap_remove(pos).0;
                self.retire(old);
            }
            self.atlases.push((res, desc));
            Ok(())
        }

        pub fn attach_surface(&mut self, surface: NativeSurface, width: u32, height: u32) -> Result<(), FfiError> {
            self.attach_surface_with_alpha(surface, width, height, false)
        }

        pub fn attach_surface_with_alpha(&mut self, surface: NativeSurface, width: u32, height: u32, _transparent: bool) -> Result<(), FfiError> {
            let NativeSurface::Win32 { hwnd, .. } = surface else { return Err(FfiError::Backend("D3D12 requires NativeSurface::Win32")); };
            if hwnd == 0 { return Err(FfiError::Backend("null HWND")); }
            self.detach_surface();
            let flags = if self.allow_tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { 0 };
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width, Height: height, Format: DXGI_FORMAT_R8G8B8A8_UNORM, Stereo: 0,
                SampleCount: 1, SampleQuality: 0, BufferUsage: 0x20, BufferCount: SWAPCHAIN_BUFFERS as u32,
                Scaling: 0, SwapEffect: 4, AlphaMode: 0, Flags: flags,
            };
            let mut sc1 = null_mut();
            // SAFETY: `IDXGIFactory2::CreateSwapChainForHwnd` = slot 15 on live `self.factory` and `self.queue`.
            hr("CreateSwapChainForHwnd", unsafe {
                let create_sc: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const DXGI_SWAP_CHAIN_DESC1, *const c_void, *mut c_void, *mut *mut c_void) -> HRESULT = com_fn(self.factory, 15);
                create_sc(self.factory, self.queue, hwnd as *mut c_void, &desc, null(), null_mut(), &mut sc1)
            })?;
            // SAFETY: `IDXGIFactory::MakeWindowAssociation` = slot 8 (disable Alt+Enter fullscreen hijack).
            let _ = unsafe {
                let mwa: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HRESULT = com_fn(self.factory, 8);
                mwa(self.factory, hwnd as *mut c_void, DXGI_MWA_NO_ALT_ENTER)
            };
            let mut sc3 = null_mut();
            // SAFETY: `IUnknown::QueryInterface` = slot 0 on live `sc1` for `IDXGISwapChain3`.
            let r = unsafe {
                let qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(sc1, 0);
                qi(sc1, &IID_SWAPCHAIN3, &mut sc3)
            };
            com_release(sc1);
            hr("QueryInterface(IDXGISwapChain3)", r)?;
            let bufs = self.bind_swapchain_buffers(sc3)?;
            self.swapchain = Some(D3d12Swapchain { handle: sc3, bufs, extent: [width, height], allow_tearing: self.allow_tearing });
            self.ages.reset(SWAPCHAIN_BUFFERS, [width, height]);
            Ok(())
        }
        fn bind_swapchain_buffers(&self, sc: *mut c_void) -> Result<[*mut c_void; SWAPCHAIN_BUFFERS], FfiError> {
            // SAFETY: `IDXGISwapChain::GetBuffer` = slot 9 on live `sc`.
            let get_buf: unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> HRESULT = unsafe { com_fn(sc, 9) };
            let mut bufs = [null_mut(); SWAPCHAIN_BUFFERS];
            for (i, slot) in bufs.iter_mut().enumerate() {
                // SAFETY: `sc` is a live swapchain with `SWAPCHAIN_BUFFERS` backbuffers; `slot` is an out-pointer.
                hr("IDXGISwapChain::GetBuffer", unsafe { get_buf(sc, i as u32, &IID_RESOURCE, slot) })?;
                self.write_rtv(RTV_SWAP + i as u32, *slot, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB);
            }
            Ok(bufs)
        }
        pub fn set_surface_transparent(&mut self, _transparent: bool) {}

        pub fn detach_surface(&mut self) {
            let _ = self.finish();
            if let Some(sc) = self.swapchain.take() { for b in sc.bufs { com_release(b); } com_release(sc.handle); }
        }

        fn ensure_target(&mut self, extent: [u32; 2], format: u32, bloom: bool) -> Result<(), FfiError> {
            let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), extent.map(u64::from));
            if let Some((e, f, _)) = self.target.as_mut() && *f == format && vw <= cw && vh <= ch && 4 * vw * vh >= cw * ch && (!bloom || self.target_cap == extent) {
                *e = extent;
                return Ok(());
            }
            let cap = if bloom { extent } else { [extent[0].div_ceil(256).max(1) * 256, extent[1].div_ceil(256).max(1) * 256] };
            let res = create_tex2d(self.device, cap[0], cap[1], format, 1, STATE_RENDER_TARGET)?;
            match self.target.replace((extent, format, res)) {
                Some((pe, pf, pr)) if pf == format => {
                    if self.fresh_target && self.grown_from.is_some() {
                        self.retire(pr);
                    } else if let Some((_, stale)) = self.grown_from.replace((pe, pr)) {
                        self.retire(stale);
                    }
                }
                Some((_, _, pr)) => {
                    if let Some((_, stale)) = self.grown_from.take() { self.retire(stale); }
                    self.retire(pr);
                }
                None => {}
            }
            (self.target_cap, self.fresh_target) = (cap, true);
            Ok(())
        }
        fn ensure_blur(&mut self, need: [u32; 2]) -> Result<(), FfiError> {
            if self.blur.0[0] >= need[0] && self.blur.0[1] >= need[1] && !self.blur.1.is_null() { return Ok(()); }
            let [w, h] = [need[0].max(64).next_multiple_of(64), need[1].max(64).next_multiple_of(64)];
            let res = create_tex2d(self.device, w, h, DXGI_FORMAT_R16G16B16A16_FLOAT, 1, STATE_PIXEL_SHADER_RESOURCE)?;
            let old = core::mem::replace(&mut self.blur, ([w, h], res)).1;
            self.retire(old);
            Ok(())
        }
        fn ensure_glyph_atlas(&mut self) -> Result<*mut c_void, FfiError> {
            if !self.glyph_atlas.is_null() { return Ok(self.glyph_atlas); }
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            let res = create_tex2d(self.device, side, side, DXGI_FORMAT_R16_FLOAT, 1, STATE_PIXEL_SHADER_RESOURCE)?;
            self.write_rtv(RTV_GLYPH_ATLAS, res, DXGI_FORMAT_R16_FLOAT);
            self.glyph_atlas = res;
            Ok(res)
        }
        fn ensure_post(&mut self, extent: [u32; 2], bloom: bool) -> Result<(), FfiError> {
            let ([cw, ch], [vw, vh]) = (self.post.cap.map(u64::from), extent.map(u64::from));
            let fits = !self.post.output.is_null() && vw <= cw && vh <= ch && 4 * vw * vh >= cw * ch && (!bloom || self.post.cap == extent);
            if fits && (!bloom || (self.post.extent == extent && !self.post.bloom[0].is_null())) {
                if self.post.extent != extent {
                    self.post.extent = extent;
                    if self.swapchain.is_none() { self.ages.set_extent(extent); }
                }
                return Ok(());
            }
            if !fits {
                let old_out = core::mem::replace(&mut self.post.output, null_mut());
                let old_bloom = core::mem::replace(&mut self.post.bloom, [null_mut(); 3]);
                self.retire(old_out);
                for b in old_bloom { self.retire(b); }
                let cap = if bloom { extent } else { [extent[0].div_ceil(256).max(1) * 256, extent[1].div_ceil(256).max(1) * 256] };
                // Use UNORM_SRGB directly so CreateRenderTargetView(..., UNORM_SRGB) is valid on non-swapchain resources.
                self.post.output = create_tex2d(self.device, cap[0], cap[1], DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 1, STATE_COMMON)?;
                (self.post.extent, self.post.cap, self.post.presented) = (extent, cap, false);
                if self.swapchain.is_none() { self.ages.reset(1, extent); }
            } else {
                let old_bloom = core::mem::replace(&mut self.post.bloom, [null_mut(); 3]);
                for b in old_bloom { self.retire(b); }
                self.post.extent = extent;
                if self.swapchain.is_none() { self.ages.set_extent(extent); }
            }
            if bloom && self.post.bloom[0].is_null() {
                let (mut w, mut h) = (extent[0], extent[1]);
                for slot in &mut self.post.bloom {
                    w = (w / 2).max(1); h = (h / 2).max(1);
                    *slot = create_tex2d(self.device, w, h, DXGI_FORMAT_R16G16B16A16_FLOAT, 1, STATE_PIXEL_SHADER_RESOURCE)?;
                }
            }
            Ok(())
        }

        // ---- Custom Shaders & Warmup ----

        fn shader_dxbc(&mut self, id: u64, hlsl: &str) -> Result<(u64, Vec<u8>), FfiError> {
            if let Some(&(_, key, ref bytes)) = self.shaders.iter().find(|s| s.0 == id) { return Ok((key, bytes.clone())); }
            let src_hash = fnv1a_mix(0xcbf2_9ce4_8422_2325, hlsl.as_bytes());
            let key = hash_u64(&[10, id, src_hash]);
            let bytes = self.compile_hlsl_cached(key, hlsl, c"PSMain", c"ps_5_1", &[])
                .map_err(|_| FfiError::Backend("custom HLSL shader rejected by D3DCompile"))?;
            self.shaders.push((id, key, bytes.clone()));
            Ok((key, bytes))
        }
        fn blend_pipe(&mut self, shader_id: u64, hlsl: Option<&str>, fmt: u32, has_clip: bool, blend: BlendMode, uncovered: bool) -> Result<*mut c_void, FfiError> {
            let hc = if shader_id == 0 { u32::from(has_clip) } else { 0 };
            if shader_id == 0 && blend == BlendMode::SrcOver && !uncovered { return self.quad_pipe(fmt, has_clip); }
            if let Some(&(_, _, _, _, _, pso)) = self.blended_pipes.iter().find(|p| p.0 == shader_id && p.1 == fmt && p.2 == hc && p.3 == blend && p.4 == uncovered) { return Ok(pso); }
            let (vk, vs) = self.ensure_quad_vs()?;
            let (pk, ps) = match hlsl {
                Some(src) => self.shader_dxbc(shader_id, src)?,
                None => self.ensure_quad_ps(has_clip)?,
            };
            let pso = self.make_pso_cached(self.quad_rs, 1, vk, &vs, pk, &ps, fmt, d3d12_blend_att(blend, uncovered))
                .map_err(|_| FfiError::Backend("custom D3D12 blend PSO failed"))?;
            self.blended_pipes.push((shader_id, fmt, hc, blend, uncovered, pso));
            Ok(pso)
        }
        /// Pre-compiles custom HLSL shaders (`PSMain` -> `ps_5_1`) and default RGBA16F SrcOver PSOs.
        pub fn warm_shaders(&mut self, shaders: &[(u64, &str)]) -> Result<(), FfiError> {
            for &(id, hlsl) in shaders {
                if hlsl.is_empty() { continue; }
                let _ = self.blend_pipe(id, Some(hlsl), DXGI_FORMAT_R16G16B16A16_FLOAT, false, BlendMode::SrcOver, false)?;
            }
            self.save_pipeline_cache();
            Ok(())
        }
        fn prepare_effect_pipes(&mut self, shaders: &[GpuShader<'_>], out: &mut Vec<*mut c_void>) -> Result<(), FfiError> {
            out.clear();
            for sh in shaders {
                if let Some(&(_, pso)) = self.effect_shaders.iter().find(|e| e.0 == sh.id) {
                    out.push(pso);
                    continue;
                }
                if sh.hlsl.is_empty() { return Err(FfiError::Backend("custom D3D12 effect shader has empty HLSL")); }
                let (vk, vs) = self.ensure_post_vs()?;
                let src_hash = fnv1a_mix(0xcbf2_9ce4_8422_2325, sh.hlsl.as_bytes());
                let pk = hash_u64(&[11, sh.id, src_hash]);
                let ps = self.compile_hlsl_cached(pk, sh.hlsl, c"EffectPS", c"ps_5_1", &[])
                    .map_err(|_| FfiError::Backend("custom HLSL effect shader rejected by D3DCompile"))?;
                let pso = self.make_pso_cached(self.post_rs, 2, vk, &vs, pk, &ps, DXGI_FORMAT_R16G16B16A16_FLOAT, rt_blend(None))?;
                self.effect_shaders.push((sh.id, pso));
                out.push(pso);
            }
            Ok(())
        }
        #[allow(clippy::too_many_arguments)]
        fn prepare_frame_pipes(&mut self, first: *mut c_void, fmt: u32, has_clip: bool, stream: &CommandStream<'_>, shaders: &[GpuShader<'_>], out: &mut Vec<*mut c_void>, out_blends: &mut Vec<(Option<u32>, BlendMode, *mut c_void, *mut c_void)>) -> Result<(), FfiError> {
            out.clear();
            out.push(first);
            out_blends.clear();
            for &cmd in stream.commands() {
                let GpuCommand::BindShader(slot, blend) = cmd else { continue };
                if out_blends.iter().any(|e| e.0 == slot && e.1 == blend) { continue; }
                let (id, hlsl) = match slot {
                    None => (0u64, None),
                    Some(s) => {
                        let sh = shaders.get(s as usize).ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?;
                        (sh.id, Some(sh.hlsl))
                    }
                };
                let p1 = self.blend_pipe(id, hlsl, fmt, has_clip, blend, false)?;
                let p2 = if blend == BlendMode::Multiply { self.blend_pipe(id, hlsl, fmt, has_clip, blend, true)? } else { null_mut() };
                out_blends.push((slot, blend, p1, p2));
            }
            Ok(())
        }
        fn atlas_res(&self, id: AtlasTextureId) -> (*mut c_void, u32) {
            self.atlases.iter().find(|(_, d)| d.id == id).map_or((self.dummy_tex, DXGI_FORMAT_R16G16B16A16_FLOAT), |&(r, d)| (r, atlas_dxgi(d.format)))
        }
        fn cmd_barrier(cmd: Cl, res: *mut c_void, before: u32, after: u32) {
            let b = D3D12_RESOURCE_BARRIER { Type: 0, Flags: 0, Transition: D3D12_RESOURCE_TRANSITION_BARRIER { pResource: res, Subresource: u32::MAX, StateBefore: before, StateAfter: after } };
            // SAFETY: `cmd` is an open recording command list and `b` is a valid stack transition barrier.
            unsafe { ((*(*cmd).lp_vtbl).ResourceBarrier)(cmd, 1, &b) };
        }
        #[allow(clippy::too_many_arguments)]
        fn write_quad_srv_table(&self, base: u32, ssbo: [(usize, usize); 2], gc: (*mut c_void, u32), cr: (*mut c_void, u32), bd: *mut c_void, im: (*mut c_void, u32), sd: (*mut c_void, u32), ga: (*mut c_void, u32)) {
            self.write_buf_srv(base, self.staging.resource, (ssbo[0].0 / 32) as u64, (ssbo[0].1 / 32).max(1) as u32, 32);
            self.write_buf_srv(base + 1, self.staging.resource, (ssbo[1].0 / 16) as u64, (ssbo[1].1 / 16).max(1) as u32, 16);
            self.write_tex_srv(base + 2, gc.0, gc.1);
            self.write_tex_srv(base + 3, cr.0, cr.1);
            self.write_tex_srv(base + 4, bd, DXGI_FORMAT_R16G16B16A16_FLOAT);
            self.write_tex_srv(base + 5, im.0, im.1);
            self.write_buf_srv(base + 6, self.records_buf, 0, (self.records_capacity / 16).max(1) as u32, 16);
            self.write_tex_srv(base + 7, ga.0, ga.1);
            self.write_tex_srv(base + 8, sd.0, sd.1);
        }

        // ---- Frame Execution (3-Slot Pipelined, Zero Per-Frame Stall) ----

        #[allow(clippy::too_many_arguments)]
        pub fn execute(&mut self, stream: &CommandStream<'_>, ssbo: [(usize, usize); 2], record_copies: &[(usize, usize, usize)], atlas: &[AtlasUploadDesc<'_>], clear_color: Option<[f32; 4]>, viewport: [u32; 2], hdr_peak: f32, damage: Option<[u32; 4]>, shaders: &[GpuShader<'_>], fx: &GpuFrameEffects<'_>) -> Result<DispatchStats, FfiError> {
            let max_ring = ssbo.iter().map(|&(o, l)| o + l).chain(record_copies.iter().map(|&(s, _, l)| s + l)).max().unwrap_or(0);
            self.ensure_staging(max_ring)?;
            let max_records = record_copies.iter().map(|&(_, d, l)| d + l).max().unwrap_or(0);
            self.ensure_records(max_records)?;
            let config = self.config.or_else(|| self.swapchain.is_some().then(PresentConfig::default));
            let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
            let has_fx = !fx.is_empty() || stream.commands().iter().any(|c| matches!(c, GpuCommand::BackdropBlur(_) | GpuCommand::PushLayer(_)));
            let effects = !shaders.is_empty() || has_fx || stream.commands().iter().any(|c| matches!(c, GpuCommand::BindShader(_, _)));
            if damage.is_none() { self.opaque = clear_color.is_some_and(|c| c[3] >= 1.0); }
            let hdr = self.needs_hdr(hdr_peak, effects);
            if hdr && changed { self.hdr_until = self.frames + HDR_HOLD; }
            let format = self.frame_format(hdr, changed);
            let bloom = config.is_some_and(|c| c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold);
            if self.switches_target(hdr_peak, effects, damage) { return Err(FfiError::NeedsFullFrame); }
            self.ensure_target(viewport, format, bloom)?;
            let ldr = format != DXGI_FORMAT_R16G16B16A16_FLOAT;

            // Fence only this slot (0..FRAMES_IN_FLIGHT), never draining all in-flight frames!
            let k = self.active_slot % FRAMES_IN_FLIGHT;
            self.wait_slot(k)?;
            if has_fx { self.fx_pools[k].reset_frame(); }

            let mut has_stroke = false;
            let mut scratch_need: Option<[u32; 2]> = None;
            for c in stream.commands() {
                if let GpuCommand::DrawStroke(s) = c {
                    has_stroke = true;
                    if s.union {
                        let e = stroke_window_extent(s.window);
                        if e[0] > 0 && e[1] > 0 {
                            scratch_need = Some(match scratch_need { Some(a) => [a[0].max(e[0]), a[1].max(e[1])], None => e });
                        }
                    }
                }
            }
            if let Some(need) = scratch_need { self.ensure_blur(need)?; }
            let glyph_bake = self.glyph_bake.take();
            let glyph_res = if glyph_bake.is_some() { self.ensure_glyph_atlas()? } else if !self.glyph_atlas.is_null() { self.glyph_atlas } else { self.dummy_tex };
            let glyph_fmt = if glyph_res == self.dummy_tex { DXGI_FORMAT_R16G16B16A16_FLOAT } else { DXGI_FORMAT_R16_FLOAT };

            let (has_clip, has_stroke_grad) = resolve_frame_spec(self.frame_spec.take());
            let first = self.quad_pipe(format, has_clip)?;
            let stroke_direct = if has_stroke { self.stroke_pipe(format, stroke_spec_flags(ldr, has_clip, has_stroke_grad))? } else { null_mut() };
            let stroke_cov = if scratch_need.is_some() { self.stroke_cov_pipe()? } else { null_mut() };
            let glyph_bake_pipe = if glyph_bake.is_some() { self.glyph_bake_pipe()? } else { null_mut() };
            if bloom || has_fx { self.ensure_post_pipes(has_fx)?; }
            let present_pso = if config.is_some() && changed && !ldr { self.present_pipe(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB)? } else { null_mut() };

            let mut pipelines = core::mem::take(&mut self.frame_pipes);
            let mut blend_pipes = core::mem::take(&mut self.frame_blend_pipes);
            let mut eff_pipes = core::mem::take(&mut self.frame_effect_pipes);
            let prep = self.prepare_frame_pipes(first, format, has_clip, stream, shaders, &mut pipelines, &mut blend_pipes)
                .and_then(|()| self.prepare_effect_pipes(fx.effect_shaders, &mut eff_pipes));
            if let Err(e) = prep {
                (self.frame_pipes, self.frame_blend_pipes, self.frame_effect_pipes) = (pipelines, blend_pipes, eff_pipes);
                return Err(e);
            }

            let mut swap_idx: Option<u32> = None;
            let mut present_res = null_mut();
            let mut present_rtv = self.rtv_at(self.slot_rtv(k, RTV_OFF_OUTPUT));
            if config.is_some() && changed {
                if let Some(mut sc) = self.swapchain.take() {
                    if sc.extent != viewport {
                        // Drain GPU before releasing swapchain backbuffer refs for ResizeBuffers.
                        self.finish()?;
                        for b in &mut sc.bufs { com_release(*b); *b = null_mut(); }
                        let sc_flags = if sc.allow_tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { 0 };
                        // SAFETY: `IDXGISwapChain::ResizeBuffers` = slot 13; GPU drained and all backbuffer refs released above.
                        let code = unsafe {
                            let resize: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> HRESULT = com_fn(sc.handle, 13);
                            resize(sc.handle, SWAPCHAIN_BUFFERS as u32, viewport[0], viewport[1], DXGI_FORMAT_R8G8B8A8_UNORM, sc_flags)
                        };
                        if let Err(e) = self.check_hr("IDXGISwapChain::ResizeBuffers", code) {
                            self.swapchain = Some(sc);
                            (self.frame_pipes, self.frame_blend_pipes, self.frame_effect_pipes) = (pipelines, blend_pipes, eff_pipes);
                            return Err(e);
                        }
                        sc.bufs = self.bind_swapchain_buffers(sc.handle)?;
                        sc.extent = viewport;
                        self.ages.reset(SWAPCHAIN_BUFFERS, viewport);
                    }
                    // SAFETY: `IDXGISwapChain3::GetCurrentBackBufferIndex` = slot 36 on live `sc.handle`.
                    let idx = unsafe {
                        let cur: unsafe extern "system" fn(*mut c_void) -> u32 = com_fn(sc.handle, 36);
                        cur(sc.handle)
                    } % (SWAPCHAIN_BUFFERS as u32);
                    swap_idx = Some(idx);
                    present_res = sc.bufs[idx as usize];
                    present_rtv = self.rtv_at(RTV_SWAP + idx);
                    self.swapchain = Some(sc);
                } else {
                    self.ensure_post(viewport, bloom)?;
                    present_res = self.post.output;
                    self.write_rtv(self.slot_rtv(k, RTV_OFF_OUTPUT), present_res, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB);
                }
                if bloom {
                    self.ensure_post(viewport, true)?;
                    for i in 0..3 {
                        self.write_rtv(self.slot_rtv(k, RTV_OFF_BLOOM + i as u32), self.post.bloom[i], DXGI_FORMAT_R16G16B16A16_FLOAT);
                    }
                }
            }

            let (_, tgt_fmt, tgt_res) = self.target.ok_or(FfiError::Backend("missing D3D12 target"))?;
            let tgt_rtv_slot = self.slot_rtv(k, RTV_OFF_TARGET);
            self.write_rtv(tgt_rtv_slot, tgt_res, tgt_fmt);
            let blur_rtv_slot = self.slot_rtv(k, RTV_OFF_BLUR);
            if !self.blur.1.is_null() { self.write_rtv(blur_rtv_slot, self.blur.1, DXGI_FORMAT_R16G16B16A16_FLOAT); }

            // Write this slot's disjoint quad SRV table (t0..t8) and, if baking glyphs, a hazard-free bake SRV table (t7 = dummy).
            let srv_base = self.slot_srv_base(k);
            let gc = self.atlas_res(AtlasTextureId::GLYPH_CURVES);
            let cr = self.atlas_res(AtlasTextureId::COLOR_RAMP);
            let im = self.atlas_res(AtlasTextureId::IMAGES);
            let sd = self.atlas_res(AtlasTextureId::SHADER_DATA);
            let bd = if self.blur.1.is_null() { self.dummy_tex } else { self.blur.1 };
            self.write_quad_srv_table(srv_base + SRV_OFF_QUAD, ssbo, gc, cr, bd, im, sd, (glyph_res, glyph_fmt));
            if glyph_bake.is_some() {
                self.write_quad_srv_table(srv_base + SRV_OFF_BAKE, ssbo, gc, cr, bd, im, sd, (self.dummy_tex, DXGI_FORMAT_R16G16B16A16_FLOAT));
            }
            if scratch_need.is_some() {
                // Hazard-free table for union-stroke coverage pass (`t4 = dummy_tex` while `blur_res` is bound as RTV).
                self.write_quad_srv_table(srv_base + SRV_OFF_STROKE_COV, ssbo, gc, cr, self.dummy_tex, im, sd, (glyph_res, glyph_fmt));
            }
            let styles_first = (ssbo[1].0 / 16) as u64;
            let styles_elems = (ssbo[1].1 / 16).max(1) as u32;

            // Reset slot `k`'s allocator & command list.
            let alloc = self.allocs[k];
            // SAFETY: `ID3D12CommandAllocator::Reset` = slot 8; `wait_slot(k)` completed above.
            hr("ID3D12CommandAllocator::Reset", unsafe {
                let alloc_reset: unsafe extern "system" fn(*mut c_void) -> HRESULT = com_fn(alloc, 8);
                alloc_reset(alloc)
            })?;
            // SAFETY: `self.cmd_list` is closed and `alloc` was just reset above.
            hr("ID3D12GraphicsCommandList::Reset", unsafe { ((*(*self.cmd_list).lp_vtbl).Reset)(self.cmd_list, alloc, null_mut()) })?;

            // GPU-timeline `records_buf` growth copy + incremental uploads (zero CPU/GPU race across 3 slots).
            // Keep `records_grown_from` intact until command-list submission succeeds so errors never lose prior data.
            let has_rec_grow = self.records_grown_from.is_some();
            let has_rec_up = record_copies.iter().any(|&(_, _, l)| l > 0);
            if has_rec_grow || has_rec_up {
                Self::cmd_barrier(self.cmd_list, self.records_buf, STATE_ALL_SHADER_RESOURCE, STATE_COPY_DEST);
                if let Some((used, old_rec)) = self.records_grown_from {
                    Self::cmd_barrier(self.cmd_list, old_rec, STATE_ALL_SHADER_RESOURCE, STATE_COPY_SOURCE);
                    // SAFETY: `CopyBufferRegion` = slot 15; `old_rec` is retired only after this frame submits and signals.
                    unsafe { ((*(*self.cmd_list).lp_vtbl).CopyBufferRegion)(self.cmd_list, self.records_buf, 0, old_rec, 0, used as u64) };
                }
                for &(src, dst, len) in record_copies {
                    if len > 0 {
                        // SAFETY: upload heap stays in `GENERIC_READ` (`COPY_SOURCE` compatible).
                        unsafe { ((*(*self.cmd_list).lp_vtbl).CopyBufferRegion)(self.cmd_list, self.records_buf, dst as u64, self.staging.resource, src as u64, len as u64) };
                    }
                }
                Self::cmd_barrier(self.cmd_list, self.records_buf, STATE_COPY_DEST, STATE_ALL_SHADER_RESOURCE);
            }

            // Target initialization / growth preservation (`grown_from` is retired only after submission succeeds).
            let tgt_rtv = self.rtv_at(tgt_rtv_slot);
            if self.fresh_target {
                if let Some(([ow, oh], old_res)) = self.grown_from {
                    if ow < viewport[0] || oh < viewport[1] {
                        // SAFETY: `self.cmd_list` is open and `tgt_rtv` is in `RENDER_TARGET` state.
                        unsafe { ((*(*self.cmd_list).lp_vtbl).ClearRenderTargetView)(self.cmd_list, tgt_rtv, &[0.0; 4], 0, null()) };
                    }
                    Self::cmd_barrier(self.cmd_list, old_res, STATE_RENDER_TARGET, STATE_COPY_SOURCE);
                    Self::cmd_barrier(self.cmd_list, tgt_res, STATE_RENDER_TARGET, STATE_COPY_DEST);
                    let zfp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: 0, Width: 0, Height: 0, Depth: 0, RowPitch: 0 } };
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION { pResource: old_res, Type: 0, PlacedFootprint: zfp };
                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION { pResource: tgt_res, Type: 0, PlacedFootprint: zfp };
                    let bx = D3D12_BOX { left: 0, top: 0, front: 0, right: ow.min(viewport[0]), bottom: oh.min(viewport[1]), back: 1 };
                    // SAFETY: `old_res` is in `COPY_SOURCE`, `tgt_res` is in `COPY_DEST`, and `bx` fits both textures.
                    unsafe { ((*(*self.cmd_list).lp_vtbl).CopyTextureRegion)(self.cmd_list, &dst_loc, 0, 0, 0, &src_loc, &bx) };
                    Self::cmd_barrier(self.cmd_list, tgt_res, STATE_COPY_DEST, STATE_RENDER_TARGET);
                } else if damage.is_some() || clear_color.is_none() {
                    // SAFETY: `self.cmd_list` is open and `tgt_rtv` is in `RENDER_TARGET` state.
                    unsafe { ((*(*self.cmd_list).lp_vtbl).ClearRenderTargetView)(self.cmd_list, tgt_rtv, &[0.0; 4], 0, null()) };
                }
            }

            let (atlas_start, atlas_end) = atlas_staging_range(self.staging.ring_capacity, k);
            let slot_staging = D3d12Staging {
                resource: self.staging.resource, ptr: self.staging.ptr,
                ring_capacity: self.staging.ring_capacity, atlas_offset: atlas_start, capacity: atlas_end,
            };
            let ctx = D3d12Context {
                target_res: tgt_res, target_rtv: tgt_rtv, target_format: tgt_fmt, target_extent: viewport,
                srv_heap: self.srv_heap, quad_rs: self.quad_rs, quad_srv: self.srv_gpu_at(srv_base + SRV_OFF_QUAD),
                stroke_cov_srv: self.srv_gpu_at(srv_base + SRV_OFF_STROKE_COV),
                blur_res: self.blur.1, blur_rtv: self.rtv_at(blur_rtv_slot),
                stroke_direct, stroke_cov, ldr,
            };
            let mut fx_pool = core::mem::take(&mut self.fx_pools[k]);
            // SAFETY: command list is open; staging, pipelines, and atlases are live.
            let mut exec = unsafe { D3d12FfiExecutor::new(self.cmd_list, &pipelines, slot_staging, &self.atlases) };
            // SAFETY: `ctx` holds live device objects.
            unsafe { exec.set_context(ctx); }
            exec.set_blend_pipes(&blend_pipes);
            if let Some((first_p, count_p, clear_p)) = glyph_bake {
                // SAFETY: `glyph_res` rests in `PIXEL_SHADER_RESOURCE`; `SRV_OFF_BAKE` binds `dummy_tex` at `t7`.
                unsafe {
                    exec.set_glyph_bake(D3d12GlyphBake {
                        atlas_res: glyph_res, atlas_rtv: self.rtv_at(RTV_GLYPH_ATLAS),
                        bake_pipe: glyph_bake_pipe, bake_srv: self.srv_gpu_at(srv_base + SRV_OFF_BAKE),
                        first: first_p, count: count_p, clear: clear_p,
                    });
                }
            }
            if has_fx {
                exec.set_fx(effects::D3d12Fx {
                    device: self.device, cmd_list: self.cmd_list, pool: &mut fx_pool,
                    post_rs: self.post_rs, post_pipes: self.post_pipes, effect_pipes: &eff_pipes,
                    rtv_cpu_start: self.rtv_cpu_start, rtv_inc: self.rtv_inc,
                    rtv_base: effects::RTV_FX_BASE + (k * effects::MAX_FX_TARGETS_PER_SLOT) as u32,
                    srv_heap: self.srv_heap, srv_cpu_start: self.srv_cpu_start, srv_gpu_start: self.srv_gpu_start,
                    srv_inc: self.srv_inc, srv_cursor: srv_base + effects::SRV_FX_OFFSET,
                    srv_limit: srv_base + effects::SRV_PER_SLOT,
                    styles_res: self.staging.resource, styles_first, styles_elems,
                    ramp_res: cr.0, ramp_fmt: cr.1, dummy_tex: self.dummy_tex, fx: *fx,
                });
            }
            // SAFETY: mapped ring holds `ring_capacity` bytes.
            let ring = unsafe { core::slice::from_raw_parts(self.staging.ptr, self.staging.ring_capacity) };
            let stats = dispatch_stream(&mut exec, stream, ring, atlas, clear_color, SurfaceId(0));
            drop(exec);
            self.fx_pools[k] = fx_pool;
            (self.frame_pipes, self.frame_blend_pipes, self.frame_effect_pipes) = (pipelines, blend_pipes, eff_pipes);
            let damage_tiles_len = core::mem::take(&mut self.damage_tiles_len);
            let stats = match stats {
                Ok(s) => s,
                Err(e) => {
                    // SAFETY: close recording command list before returning error so next frame can reset it cleanly.
                    let _ = unsafe { ((*(*self.cmd_list).lp_vtbl).Close)(self.cmd_list) };
                    self.ages.invalidate();
                    return Err(e);
                }
            };

            if let Some(cfg) = config && !present_res.is_null() {
                if bloom { self.ages.invalidate(); }
                let img = swap_idx.map_or(0, |i| i as usize);
                let area = self.ages.present(img, damage);
                let mut copy_tiles_buf = [[0u32; 4]; 16];
                let copy_tiles_n = if !bloom && damage == Some(area) && damage_tiles_len > 0 && (self.swapchain.is_some() || self.post.presented) {
                    clamp_damage_tiles(&self.damage_tiles[..damage_tiles_len], viewport, &mut copy_tiles_buf)
                } else { 0 };
                let copy_tiles = &copy_tiles_buf[..copy_tiles_n];
                if ldr {
                    let fallback = [if area[2] > 0 && area[3] > 0 { area } else { [0, 0, viewport[0], viewport[1]] }];
                    let rects: &[[u32; 4]] = if !copy_tiles.is_empty() { copy_tiles } else { &fallback };
                    Self::cmd_barrier(self.cmd_list, tgt_res, STATE_RENDER_TARGET, STATE_COPY_SOURCE);
                    Self::cmd_barrier(self.cmd_list, present_res, STATE_COMMON, STATE_COPY_DEST);
                    let zfp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: 0, Width: 0, Height: 0, Depth: 0, RowPitch: 0 } };
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION { pResource: tgt_res, Type: 0, PlacedFootprint: zfp };
                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION { pResource: present_res, Type: 0, PlacedFootprint: zfp };
                    for &[ax, ay, aw, ah] in rects {
                        let (w, h) = (aw.min(viewport[0].saturating_sub(ax)), ah.min(viewport[1].saturating_sub(ay)));
                        if w == 0 || h == 0 { continue; }
                        let bx = D3D12_BOX { left: ax, top: ay, front: 0, right: ax + w, bottom: ay + h, back: 1 };
                        // SAFETY: `tgt_res` is in `COPY_SOURCE`, `present_res` is in `COPY_DEST`, and `bx` is clamped to `viewport`.
                        unsafe { ((*(*self.cmd_list).lp_vtbl).CopyTextureRegion)(self.cmd_list, &dst_loc, ax, ay, 0, &src_loc, &bx) };
                    }
                    Self::cmd_barrier(self.cmd_list, present_res, STATE_COPY_DEST, STATE_COMMON);
                    Self::cmd_barrier(self.cmd_list, tgt_res, STATE_COPY_SOURCE, STATE_RENDER_TARGET);
                } else {
                    self.record_post(k, cfg, bloom, tgt_res, tgt_fmt, present_res, present_rtv, present_pso, viewport, area, copy_tiles, styles_first, styles_elems, cr.0, cr.1);
                }
            }

            // SAFETY: `self.cmd_list` is open and finished recording.
            hr("ID3D12GraphicsCommandList::Close", unsafe { ((*(*self.cmd_list).lp_vtbl).Close)(self.cmd_list) })?;
            let raw_cl = self.cmd_list.cast::<c_void>();
            // SAFETY: `ID3D12CommandQueue::ExecuteCommandLists` = slot 10 on live `self.queue` with closed `raw_cl`.
            unsafe {
                let exec_cl: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) = com_fn(self.queue, 10);
                exec_cl(self.queue, 1, &raw_cl);
            }
            let present_result = if let Some(sc) = self.swapchain.as_ref() && swap_idx.is_some() {
                let (sync, flags) = swapchain_present_flags(sc.allow_tearing, self.vsync);
                // SAFETY: `IDXGISwapChain::Present` = slot 8 on live `sc.handle`.
                let code = unsafe {
                    let pres: unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT = com_fn(sc.handle, 8);
                    pres(sc.handle, sync, flags)
                };
                self.check_hr("IDXGISwapChain::Present", code)
            } else {
                if config.is_some() && changed { self.post.presented = true; }
                Ok(())
            };
            self.signal_slot(k)?;
            self.active_slot = (k + 1) % FRAMES_IN_FLIGHT;
            self.records_used = self.records_used.max(max_records);
            self.frames += 1;
            self.fresh_target = false;
            self.direct = ldr;
            // Command list is now submitted and fenced at `self.fence_val`; retire growth sources at this frame's epoch.
            if let Some((_, old_rec)) = self.records_grown_from.take() { self.retire(old_rec); }
            if let Some((_, old_res)) = self.grown_from.take() { self.retire(old_res); }
            present_result?;
            Ok(stats)
        }

        #[allow(clippy::too_many_arguments)]
        fn write_post_table(&self, slot: u32, src: *mut c_void, src_fmt: u32, aux: *mut c_void, styles_first: u64, styles_elems: u32, ramp: *mut c_void, ramp_fmt: u32) {
            self.write_tex_srv(slot, src, src_fmt);
            self.write_tex_srv(slot + 1, aux, DXGI_FORMAT_R16G16B16A16_FLOAT);
            self.write_buf_srv(slot + 2, self.staging.resource, styles_first, styles_elems, 16);
            self.write_tex_srv(slot + 3, ramp, ramp_fmt);
        }

        #[allow(clippy::too_many_arguments)]
        fn record_post(&self, k: usize, cfg: PresentConfig, bloom: bool, tgt_res: *mut c_void, tgt_fmt: u32, out_res: *mut c_void, out_rtv: D3D12_CPU_DESCRIPTOR_HANDLE, present_pso: *mut c_void, ext: [u32; 2], area: [u32; 4], copy_tiles: &[[u32; 4]], styles_first: u64, styles_elems: u32, ramp: *mut c_void, ramp_fmt: u32) {
            let post_srv = self.slot_srv_base(k) + SRV_OFF_POST;
            Self::cmd_barrier(self.cmd_list, tgt_res, STATE_RENDER_TARGET, STATE_PIXEL_SHADER_RESOURCE);
            let mut bloom_res = self.dummy_tex;
            if bloom {
                let mut dims = [[0u32; 2]; 3];
                let (mut w, mut h) = (ext[0], ext[1]);
                for d in &mut dims { w = (w / 2).max(1); h = (h / 2).max(1); *d = [w, h]; }
                let mut src = tgt_res;
                for (i, &d) in dims.iter().enumerate() {
                    let sslot = post_srv + (i as u32) * 4;
                    self.write_post_table(sslot, src, DXGI_FORMAT_R16G16B16A16_FLOAT, self.dummy_tex, styles_first, styles_elems, ramp, ramp_fmt);
                    Self::cmd_barrier(self.cmd_list, self.post.bloom[i], STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET);
                    let push = [1.0 / d[0] as f32, 1.0 / d[1] as f32, if i == 0 { 0.0 } else { 1.0 }, cfg.bloom_threshold, 0.0, 0.0, 0.0, 0.0];
                    self.post_draw_rects(self.rtv_at(self.slot_rtv(k, RTV_OFF_BLOOM + i as u32)), d, &[[0, 0, d[0], d[1]]], self.post_pipes[0], self.srv_gpu_at(sslot), push);
                    Self::cmd_barrier(self.cmd_list, self.post.bloom[i], STATE_RENDER_TARGET, STATE_PIXEL_SHADER_RESOURCE);
                    src = self.post.bloom[i];
                }
                for (step, i) in (0..2).rev().enumerate() {
                    let sslot = post_srv + 12 + (step as u32) * 4;
                    let d = dims[i];
                    self.write_post_table(sslot, self.post.bloom[i + 1], DXGI_FORMAT_R16G16B16A16_FLOAT, self.dummy_tex, styles_first, styles_elems, ramp, ramp_fmt);
                    Self::cmd_barrier(self.cmd_list, self.post.bloom[i], STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET);
                    let push = [1.0 / d[0] as f32, 1.0 / d[1] as f32, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0];
                    self.post_draw_rects(self.rtv_at(self.slot_rtv(k, RTV_OFF_BLOOM + i as u32)), d, &[[0, 0, d[0], d[1]]], self.post_pipes[1], self.srv_gpu_at(sslot), push);
                    Self::cmd_barrier(self.cmd_list, self.post.bloom[i], STATE_RENDER_TARGET, STATE_PIXEL_SHADER_RESOURCE);
                }
                bloom_res = self.post.bloom[0];
            }
            let pslot = post_srv + 20;
            self.write_post_table(pslot, tgt_res, tgt_fmt, bloom_res, styles_first, styles_elems, ramp, ramp_fmt);
            Self::cmd_barrier(self.cmd_list, out_res, STATE_COMMON, STATE_RENDER_TARGET);
            // Scale UV by `viewport / target_cap` so 256px-pooled targets never stretch on non-256 viewports.
            let uv_scale = present_uv_scale(ext, self.target_cap, ext);
            let push = [uv_scale[0], uv_scale[1], 3.0, 0.0,
                if bloom { cfg.bloom_intensity } else { 0.0 }, cfg.exposure, if cfg.dither { 1.0 / 255.0 } else { 0.0 }, 0.0];
            let fallback = [if area[2] > 0 && area[3] > 0 { area } else { [0, 0, ext[0], ext[1]] }];
            let rects: &[[u32; 4]] = if !copy_tiles.is_empty() { copy_tiles } else { &fallback };
            self.post_draw_rects(out_rtv, ext, rects, present_pso, self.srv_gpu_at(pslot), push);
            Self::cmd_barrier(self.cmd_list, out_res, STATE_RENDER_TARGET, STATE_COMMON);
            Self::cmd_barrier(self.cmd_list, tgt_res, STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET);
        }

        fn post_draw_rects(&self, rtv: D3D12_CPU_DESCRIPTOR_HANDLE, [w, h]: [u32; 2], rects: &[[u32; 4]], pso: *mut c_void, srv: D3D12_GPU_DESCRIPTOR_HANDLE, push: [f32; 8]) {
            let vp = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w as f32, Height: h as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            // SAFETY: `self.cmd_list` is open; `rtv`, `self.srv_heap`, `self.post_rs`, `pso`, and `srv` are live device objects.
            unsafe {
                let v = &*(*self.cmd_list).lp_vtbl;
                (v.OMSetRenderTargets)(self.cmd_list, 1, &rtv, 0, null());
                (v.RSSetViewports)(self.cmd_list, 1, &vp);
                (v.SetDescriptorHeaps)(self.cmd_list, 1, &self.srv_heap);
                (v.SetGraphicsRootSignature)(self.cmd_list, self.post_rs);
                (v.SetGraphicsRoot32BitConstants)(self.cmd_list, 0, 8, push.as_ptr().cast(), 0);
                (v.SetGraphicsRootDescriptorTable)(self.cmd_list, 1, srv);
                (v.SetPipelineState)(self.cmd_list, pso);
                (v.IASetPrimitiveTopology)(self.cmd_list, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                for &[sx, sy, sw, sh] in rects {
                    let (rw, rh) = (sw.min(w.saturating_sub(sx)), sh.min(h.saturating_sub(sy)));
                    if rw == 0 || rh == 0 { continue; }
                    let r = D3D12_RECT { left: sx as i32, top: sy as i32, right: (sx + rw) as i32, bottom: (sy + rh) as i32 };
                    (v.RSSetScissorRects)(self.cmd_list, 1, &r);
                    (v.DrawInstanced)(self.cmd_list, 3, 1, 0, 0);
                }
            }
        }

        // ---- Readback Oracles ----

        fn read_tex(&mut self, res: *mut c_void, state: u32, [w, h]: [u32; 2], fmt: u32, bpp: usize) -> Result<Vec<u8>, FfiError> {
            self.finish()?;
            let row = (w as usize) * bpp;
            let pitch = row.next_multiple_of(PITCH_ALIGN);
            let total = pitch * (h as usize);
            let rb = Self::create_buffer(self.device, 3, total, STATE_COPY_DEST)?;
            let alloc = self.allocs[0];
            // SAFETY: `self.finish()` drained the GPU above; reset `alloc` (slot 8) and `self.cmd_list` for readback.
            hr("Reset(alloc)", unsafe {
                let alloc_reset: unsafe extern "system" fn(*mut c_void) -> HRESULT = com_fn(alloc, 8);
                alloc_reset(alloc)
            })?;
            // SAFETY: `self.cmd_list` is closed and `alloc` was just reset above.
            hr("Reset(cl)", unsafe { ((*(*self.cmd_list).lp_vtbl).Reset)(self.cmd_list, alloc, null_mut()) })?;
            Self::cmd_barrier(self.cmd_list, res, state, STATE_COPY_SOURCE);
            let zfp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: 0, Width: 0, Height: 0, Depth: 0, RowPitch: 0 } };
            let src = D3D12_TEXTURE_COPY_LOCATION { pResource: res, Type: 0, PlacedFootprint: zfp };
            let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: rb, Type: 1, PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: w, Height: h, Depth: 1, RowPitch: pitch as u32 } } };
            let bx = D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
            // SAFETY: `res` is in `COPY_SOURCE`, `rb` is in `COPY_DEST`, and `total` covers `h * pitch` bytes.
            unsafe { ((*(*self.cmd_list).lp_vtbl).CopyTextureRegion)(self.cmd_list, &dst, 0, 0, 0, &src, &bx) };
            Self::cmd_barrier(self.cmd_list, res, STATE_COPY_SOURCE, state);
            // SAFETY: `self.cmd_list` is open and ready to close.
            hr("Close", unsafe { ((*(*self.cmd_list).lp_vtbl).Close)(self.cmd_list) })?;
            let raw_cl = self.cmd_list.cast::<c_void>();
            // SAFETY: `ID3D12CommandQueue::ExecuteCommandLists` = slot 10 on live `self.queue` with closed `raw_cl`.
            unsafe {
                let exec_cl: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) = com_fn(self.queue, 10);
                exec_cl(self.queue, 1, &raw_cl);
            }
            self.finish()?;
            let (rng, mut ptr) = (D3D12_RANGE { Begin: 0, End: total }, null_mut());
            // SAFETY: `ID3D12Resource::Map` = slot 8 on completed readback buffer `rb`.
            hr("Map(rb)", unsafe {
                let map: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RANGE, *mut *mut c_void) -> HRESULT = com_fn(rb, 8);
                map(rb, 0, &rng, &mut ptr)
            })?;
            let mut out = Vec::with_capacity(row * (h as usize));
            // SAFETY: readback buffer maps `total` readable bytes.
            let mapped = unsafe { core::slice::from_raw_parts(ptr.cast::<u8>(), total) };
            for y in 0..(h as usize) { out.extend_from_slice(&mapped[y * pitch..y * pitch + row]); }
            // SAFETY: `ID3D12Resource::Unmap` = slot 9 on mapped readback buffer `rb`.
            unsafe {
                let unmap: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RANGE) = com_fn(rb, 9);
                unmap(rb, 0, &D3D12_RANGE { Begin: 0, End: 0 });
            }
            com_release(rb);
            Ok(out)
        }

        /// Reads back the linear RGBA16F offscreen target (Windows GPU-vs-CPU parity oracle).
        pub fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
            let (_, fmt, res) = self.target.ok_or(FfiError::Backend("no D3D12 render target"))?;
            if fmt != DXGI_FORMAT_R16G16B16A16_FLOAT { return Err(FfiError::Backend("D3D12 target is not RGBA16F")); }
            let raw = self.read_tex(res, STATE_RENDER_TARGET, viewport, fmt, 8)?;
            Ok(raw.as_chunks::<8>().0.iter().map(|px| [
                f16_to_f32(u16::from_le_bytes([px[0], px[1]])), f16_to_f32(u16::from_le_bytes([px[2], px[3]])),
                f16_to_f32(u16::from_le_bytes([px[4], px[5]])), f16_to_f32(u16::from_le_bytes([px[6], px[7]])),
            ]).collect())
        }

        /// Reads back the RGBA8 offscreen present image (Windows GPU-vs-CPU parity oracle).
        pub fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
            if self.post.output.is_null() || !self.post.presented { return Err(FfiError::Backend("no D3D12 offscreen present output")); }
            self.read_tex(self.post.output, STATE_COMMON, self.post.extent, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 4)
        }
    }

    impl Drop for D3d12Device {
        fn drop(&mut self) {
            let _ = self.finish();
            self.save_pipeline_cache();
            self.detach_surface();
            self.reap_graveyard(u64::MAX);
            for pool in &mut self.fx_pools { pool.destroy(); }
            for (_, _, _, _, _, p) in self.blended_pipes.drain(..) { com_release(p); }
            for (_, pso) in self.effect_shaders.drain(..) { com_release(pso); }
            for (_, _, p) in self.quad_pipes.drain(..) { com_release(p); }
            for (_, _, p) in self.stroke_pipes.drain(..) { com_release(p); }
            for (_, p) in self.present_pipes.drain(..) { com_release(p); }
            for (r, _) in self.atlases.drain(..) { com_release(r); }
            if let Some((_, _, r)) = self.target.take() { com_release(r); }
            if let Some((_, r)) = self.grown_from.take() { com_release(r); }
            if let Some((_, r)) = self.records_grown_from.take() { com_release(r); }
            com_release(self.blur.1);
            com_release(self.glyph_atlas);
            com_release(self.post.output);
            for b in self.post.bloom { com_release(b); }
            if !self.staging.resource.is_null() {
                // SAFETY: `ID3D12Resource::Unmap` = slot 9; GPU drained in `Drop::drop` before unmapping.
                unsafe {
                    let unmap: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RANGE) = com_fn(self.staging.resource, 9);
                    unmap(self.staging.resource, 0, null());
                }
                com_release(self.staging.resource);
            }
            com_release(self.records_buf);
            for o in [self.dummy_tex, self.stroke_cov_pipe, self.glyph_bake_pipe,
                self.post_pipes[0], self.post_pipes[1], self.post_pipes[2],
                self.quad_rs, self.post_rs, self.srv_heap, self.rtv_heap, self.cmd_list.cast(),
                self.allocs[0], self.allocs[1], self.allocs[2], self.fence, self.queue, self.device, self.factory] {
                com_release(o);
            }
            // SAFETY: `self.fence_event` was created in `D3d12Device::new` and is closed once on drop.
            if !self.fence_event.is_null() { unsafe { CloseHandle(self.fence_event) }; }
            // SAFETY: each non-null module handle was loaded in `D3d12Device::new` and is freed once after COM objects are released.
            for h in [self.dll_comp, self.dll_dxgi, self.dll_d3d12] { if !h.is_null() { unsafe { FreeLibrary(h) }; } }
        }
    }

    pub(crate) fn create_tex2d(device: *mut c_void, w: u32, h: u32, format: u32, flags: u32, init_state: u32) -> Result<*mut c_void, FfiError> {
        let hp = D3D12_HEAP_PROPERTIES { Type: 1, CPUPageProperty: 0, MemoryPoolPreference: 0, CreationNodeMask: 1, VisibleNodeMask: 1 };
        let rd = D3D12_RESOURCE_DESC { Dimension: 3, Alignment: 0, Width: u64::from(w), Height: h, DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleCount: 1, SampleQuality: 0, Layout: 0, Flags: flags };
        let cv = D3D12_CLEAR_VALUE { Format: format, Color: [0.0; 4] };
        let cv_ptr = if (flags & 1) != 0 { core::ptr::from_ref(&cv) } else { null() };
        let mut out = null_mut();
        // SAFETY: `ID3D12Device::CreateCommittedResource` = slot 27 on live `device`.
        hr("CreateCommittedResource(tex2d)", unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *const D3D12_HEAP_PROPERTIES, u32, *const D3D12_RESOURCE_DESC, u32, *const D3D12_CLEAR_VALUE, *const Guid, *mut *mut c_void) -> HRESULT = com_fn(device, 27);
            f(device, &hp, 0, &rd, init_state, cv_ptr, &IID_RESOURCE, &mut out)
        })?;
        Ok(out)
    }

    pub(crate) fn write_rtv_raw(device: *mut c_void, handle: D3D12_CPU_DESCRIPTOR_HANDLE, res: *mut c_void, format: u32) {
        let d = D3D12_RENDER_TARGET_VIEW_DESC { Format: format, ViewDimension: 4, Data: [0, 0] };
        // SAFETY: `ID3D12Device::CreateRenderTargetView` = slot 20 on live `device`, `res`, and `handle`.
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_RENDER_TARGET_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE) = com_fn(device, 20);
            f(device, res, &d, handle);
        }
    }

    pub(crate) fn write_tex_srv_raw(device: *mut c_void, handle: D3D12_CPU_DESCRIPTOR_HANDLE, res: *mut c_void, format: u32) {
        let d = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: format, ViewDimension: 4, Shader4ComponentMapping: 0x1688, Data: [1u64 << 32, 0, 0] };
        // SAFETY: `ID3D12Device::CreateShaderResourceView` = slot 18 on live `device`, `res`, and `handle`.
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE) = com_fn(device, 18);
            f(device, res, &d, handle);
        }
    }

    pub(crate) fn write_buf_srv_raw(device: *mut c_void, handle: D3D12_CPU_DESCRIPTOR_HANDLE, res: *mut c_void, first_elem: u64, num_elems: u32, stride: u32) {
        let d = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: 0, ViewDimension: 1, Shader4ComponentMapping: 0x1688, Data: [first_elem, u64::from(num_elems) | (u64::from(stride) << 32), 0] };
        // SAFETY: `ID3D12Device::CreateShaderResourceView` = slot 18 on live `device`, `res`, and `handle`.
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE) = com_fn(device, 18);
            f(device, res, &d, handle);
        }
    }
}

#[cfg(target_os = "windows")]
pub use device::D3d12Device;
