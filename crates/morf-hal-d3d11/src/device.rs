//! Per-editor native Direct3D 11 device (`D3d11Device`) backed by a shared per-DLL `ID3D11Device`.

#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]

use core::ffi::c_void;
use core::ptr::null_mut;
use std::sync::Arc;

use morf_hal_core::atlas::{AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc};
use morf_hal_core::compute::{
    ComputeBufferDesc, ComputeBufferId, ComputeCapability, ComputeOp, ComputePipelineDesc,
    ComputePipelineId,
};
use morf_hal_core::effects::GpuFrameEffects;
use morf_hal_core::ffi::{
    DispatchStats, FfiError, GpuShader, NativeSurface, PresentAges, PresentConfig, SurfaceId,
    dispatch_stream, f16_to_f32, grow_stroke_scratch_extent, scan_stroke_requirements,
};
use morf_hal_core::{AdapterFilter, BlendMode, CommandStream, GpuCommand};
use windows::Win32::Foundation::{DXGI_STATUS_OCCLUDED, HWND, RECT, S_OK};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIEWPORT, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11UnorderedAccessView,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_ALPHA_MODE_UNSPECIFIED,
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
    DXGI_FORMAT_R16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_DESC,
    DXGI_MODE_SCALING_UNSPECIFIED, DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED, DXGI_RATIONAL,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_INVALID_CALL, DXGI_ERROR_WAS_STILL_DRAWING, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_PRESENT_DO_NOT_WAIT, DXGI_PRESENT_PARAMETERS, DXGI_PRESENT_TEST, DXGI_SCALING_NONE,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGISwapChain, IDXGISwapChain1,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GWL_STYLE, GetAncestor, GetWindowLongW, IsIconic, WS_CHILD,
};
use windows_core::{BOOL, HRESULT, Interface};

use crate::abi::D3d11Rect;
use crate::cache::*;
use crate::compute::{D3D11_COMPUTE_CAPABILITY, D3d11ComputeState};
use crate::effects::{D3d11Fx, D3d11FxPool};
use crate::executor::{D3d11BlendPipe, D3d11Context, D3d11FfiExecutor, D3d11GlyphBake, D3d11Pipe};
#[cfg(feature = "scene3d")]
use crate::scene3d::D3d11Scene3dState;
use crate::shared::{
    CacheFlush, SharedD3d11, SharedState, TexRtvSrv, atlas_dxgi, bind_flags, create_structured_buf,
    create_tex_rtv, create_tex_rtv_srv, create_tex_srv, create_tex_uav, create_tex2d, hr, hr_err,
};

const HDR_HOLD: u64 = 8;
const NONE_RTV_1: [Option<ID3D11RenderTargetView>; 1] = [None];
const NONE_SRVS_4: [Option<ID3D11ShaderResourceView>; 4] = [const { None }; 4];
const NONE_SRVS_9: [Option<ID3D11ShaderResourceView>; 9] = [const { None }; 9];

type CreatedSwapchain = (
    SwapchainMode,
    IDXGISwapChain,
    Option<IDXGISwapChain1>,
    u32,
    Option<IDCompositionTarget>,
    Option<IDCompositionVisual>,
);

/// Active DXGI swapchain + optional DirectComposition visual tree.
///
/// Backbuffer RTV/texture and DComp handles are declared before the swapchain so implicit drop
/// order releases them before `IDXGISwapChain`.
#[derive(Debug)]
struct D3d11Swapchain {
    hwnd: usize,
    is_child: bool,
    requested_transparent: bool,
    transparent: bool,
    mode: SwapchainMode,
    buffer_count: u32,
    rtv: Option<ID3D11RenderTargetView>,
    backbuf: Option<ID3D11Texture2D>,
    dcomp_visual: Option<IDCompositionVisual>,
    dcomp_target: Option<IDCompositionTarget>,
    swapchain1: Option<IDXGISwapChain1>,
    swapchain: IDXGISwapChain,
    extent: [u32; 2],
    first_present: bool,
    present_idx: usize,
}

#[derive(Debug, Default)]
struct D3d11Post {
    extent: [u32; 2],
    cap: [u32; 2],
    bloom: [Option<TexRtvSrv>; 3],
    output: Option<TexRtvSrv>,
    presented: bool,
}

/// Native Direct3D 11 (FL `11_0`) device instance owned by `GpuPresenter` on Windows.
///
/// Multiple open editor instances of a plugin DLL share one `ID3D11Device`, serialized
/// `ID3D11DeviceContext`, dynamic CB ring, and compiled SM 5.0 shader/DXBC cache.
#[derive(Debug)]
pub struct D3d11Device {
    cpu_ring: Vec<u8>,
    prims_buf: Option<(ID3D11Buffer, ID3D11ShaderResourceView, usize)>,
    styles_buf: Option<(ID3D11Buffer, ID3D11ShaderResourceView, usize)>,
    records_buf: Option<(ID3D11Buffer, ID3D11ShaderResourceView, usize)>,
    records_used: usize,
    pub(crate) atlases: Vec<(ID3D11Texture2D, ID3D11ShaderResourceView, AtlasTextureDesc)>,
    pub(crate) atlas_uavs: Vec<(AtlasTextureId, ID3D11UnorderedAccessView)>,
    compute: D3d11ComputeState,
    #[cfg(feature = "scene3d")]
    pub(crate) scene3d: D3d11Scene3dState,
    target: Option<([u32; 2], DXGI_FORMAT, TexRtvSrv)>,
    target_cap: [u32; 2],
    grown_from: Option<([u32; 2], TexRtvSrv)>,
    fresh_target: bool,
    blur: ([u32; 2], Option<TexRtvSrv>),
    glyph_atlas: Option<TexRtvSrv>,
    glyph_bake: Option<(u32, u32, bool)>,
    frame_spec: Option<u32>,
    damage_tiles: [[u32; 4]; 16],
    damage_tiles_len: usize,
    fx_pool: D3d11FxPool,
    frame_pipes: Vec<D3d11Pipe<ID3D11DeviceContext>>,
    frame_blend_pipes: Vec<D3d11BlendPipe<ID3D11DeviceContext>>,
    frame_effect_pipes: Vec<D3d11Pipe<ID3D11DeviceContext>>,
    post: D3d11Post,
    swapchain: Option<D3d11Swapchain>,
    present: PresentState,
    gdi_policy: GdiFallbackPolicy,
    vsync: bool,
    device_lost: bool,
    config: Option<PresentConfig>,
    ages: PresentAges,
    opaque: bool,
    hdr_until: u64,
    frames: u64,
    direct: bool,
    // Keep LAST so every COM smart pointer on `D3d11Device` drops before `SharedD3d11`
    // (and its backing System32 `HMODULE`s) can unload.
    pub(crate) shared: Arc<SharedD3d11>,
}

impl D3d11Device {
    /// Creates (or attaches to the shared per-DLL) Direct3D 11 FL `11_0` device.
    pub fn new(filter: &AdapterFilter) -> Result<Self, FfiError> {
        let shared = SharedD3d11::acquire(filter)?;
        Ok(Self {
            shared,
            cpu_ring: Vec::new(),
            prims_buf: None,
            styles_buf: None,
            records_buf: None,
            records_used: 0,
            atlases: Vec::new(),
            atlas_uavs: Vec::new(),
            compute: D3d11ComputeState::default(),
            #[cfg(feature = "scene3d")]
            scene3d: D3d11Scene3dState::default(),
            target: None,
            target_cap: [0; 2],
            grown_from: None,
            fresh_target: true,
            blur: ([0; 2], None),
            glyph_atlas: None,
            glyph_bake: None,
            frame_spec: None,
            damage_tiles: [[0; 4]; 16],
            damage_tiles_len: 0,
            fx_pool: D3d11FxPool::default(),
            frame_pipes: Vec::new(),
            frame_blend_pipes: Vec::new(),
            frame_effect_pipes: Vec::new(),
            post: D3d11Post::default(),
            swapchain: None,
            present: PresentState::new(),
            gdi_policy: default_gdi_fallback_policy(crate::shared::env_truthy("MORF_REQUIRE_GPU")),
            vsync: true,
            device_lost: false,
            config: None,
            ages: PresentAges::default(),
            opaque: false,
            hdr_until: 0,
            frames: 0,
            direct: false,
        })
    }

    #[must_use]
    pub fn tier_label(&self) -> &'static str {
        self.shared.tier_label
    }
    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.shared.adapter_name
    }
    #[must_use]
    pub fn adapter_driver_version(&self) -> &str {
        &self.shared.adapter_telemetry.driver_version
    }
    #[must_use]
    pub fn adapter_memory_mb(&self) -> (u64, u64) {
        (
            self.shared.adapter_telemetry.dedicated_vram_mb,
            self.shared.adapter_telemetry.shared_mem_mb,
        )
    }
    #[must_use]
    pub fn local_budget_remaining(&self) -> Option<u64> {
        use windows::Win32::Graphics::Dxgi::{
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
            IDXGIDevice,
        };

        let device = self.shared.device().cast::<IDXGIDevice>().ok()?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: the retained device owns this adapter; node 0 is the D3D11 device node
        // and `info` is writable for the duration of the synchronous query.
        unsafe {
            let adapter = device.GetAdapter().ok()?.cast::<IDXGIAdapter3>().ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                .ok()?;
        }
        (info.Budget > 0).then(|| info.Budget.saturating_sub(info.CurrentUsage))
    }
    #[must_use]
    pub fn adapter_pci_ids(&self) -> (u32, u32) {
        (
            self.shared.adapter_telemetry.vendor_id,
            self.shared.adapter_telemetry.device_id,
        )
    }

    /// Evicts transient render-target pools and bloom/blur scratch textures under memory pressure
    /// and flushes deferred COM destruction on the immediate context (matching Metal/Vulkan).
    pub fn shrink_caches_for_oom(&mut self) {
        self.fx_pool = D3d11FxPool::default();
        self.post = D3d11Post::default();
        self.blur = ([0; 2], None);
        self.ages.invalidate();
        if let Ok(st) = self.shared.state.lock()
            && let Ok(dc) = st.dc()
        {
            // SAFETY: `dc` is a live `ID3D11DeviceContext` protected by `SharedState`; flushing
            // prompts the driver to release deferred memory for evicted render targets immediately.
            unsafe { dc.Flush() };
        }
    }

    /// Forces full swapchain redraw on the next present.
    pub fn invalidate_swapchain(&mut self) {
        self.ages.invalidate();
    }
    #[must_use]
    pub fn swapchain_mode_name(&self) -> &'static str {
        self.swapchain.as_ref().map_or("None", |s| s.mode.as_str())
    }
    #[must_use]
    pub fn is_software_rasterizer(&self) -> bool {
        self.shared.tier_label.contains("WARP") || self.shared.adapter_name.contains("WARP")
    }
    #[must_use]
    pub const fn compute_capability(&self) -> ComputeCapability {
        D3D11_COMPUTE_CAPABILITY
    }
    #[must_use]
    pub const fn supports_compute(&self) -> bool {
        D3D11_COMPUTE_CAPABILITY.supported
    }
    #[must_use]
    pub fn has_pending_compute(&self) -> bool {
        self.compute.has_pending()
    }
    #[must_use]
    pub const fn last_gpu_ns(&self) -> Option<u64> {
        None
    }
    #[must_use]
    pub const fn direct(&self) -> bool {
        self.direct
    }
    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_lost || self.shared.is_device_lost()
    }
    #[must_use]
    pub fn swapchain_mode(&self) -> Option<SwapchainMode> {
        self.swapchain.as_ref().map(|s| s.mode)
    }
    #[must_use]
    pub fn pipeline_cache_loaded_bytes(&self) -> usize {
        self.shared.state.lock().map_or(0, |s| s.cache_loaded_bytes)
    }
    #[must_use]
    pub fn compiled_shader_count(&self) -> usize {
        self.shared
            .state
            .lock()
            .map_or(0, |s| s.compiled_shader_count())
    }
    pub fn set_glyph_bake(&mut self, bake: Option<(u32, u32, bool)>) {
        self.glyph_bake = bake;
    }
    pub fn set_frame_spec(&mut self, has_clip: bool, has_stroke_grad: bool) {
        self.frame_spec = Some((u32::from(has_clip) << 1) | (u32::from(has_stroke_grad) << 2));
    }
    pub fn set_damage_tiles(&mut self, tiles: &[[u32; 4]]) {
        let n = tiles.len().min(self.damage_tiles.len());
        self.damage_tiles[..n].copy_from_slice(&tiles[..n]);
        self.damage_tiles_len = n;
    }
    pub fn set_vsync(&mut self, vsync: bool) {
        self.vsync = vsync;
    }
    pub fn set_gdi_fallback_policy(&mut self, policy: GdiFallbackPolicy) {
        self.gdi_policy = policy;
    }
    pub fn set_present_config(&mut self, config: Option<PresentConfig>) {
        if self.config != config {
            self.ages.invalidate();
            self.config = config;
        }
    }
    #[must_use]
    pub fn keeps_target(&self, viewport: [u32; 2]) -> bool {
        let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), viewport.map(u64::from));
        self.target.is_some() && vw <= cw && vh <= ch && 4 * vw * vh >= cw * ch
    }
    fn is_transparent_surface(&self) -> bool {
        self.swapchain.as_ref().is_some_and(|s| s.transparent)
    }
    fn ldr_format(&self) -> Option<DXGI_FORMAT> {
        let cfg = self
            .config
            .or_else(|| self.swapchain.is_some().then(PresentConfig::default))?;
        if !cfg.direct
            || cfg.bloom_intensity > 0.0
            || (cfg.exposure - 1.0).abs() > 1e-4
            || !self.opaque
            || self.is_transparent_surface()
        {
            return None;
        }
        Some(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB)
    }
    fn needs_hdr(&self, hdr_peak: f32, effects: bool) -> bool {
        effects || hdr_peak > 1.0 || self.ldr_format().is_none()
    }
    fn frame_format(&self, hdr: bool, changed: bool) -> DXGI_FORMAT {
        if hdr || (changed && self.frames < self.hdr_until) {
            return DXGI_FORMAT_R16G16B16A16_FLOAT;
        }
        self.ldr_format().unwrap_or(DXGI_FORMAT_R16G16B16A16_FLOAT)
    }
    #[must_use]
    pub fn switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool {
        let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
        damage.is_some()
            && changed
            && self.target.as_ref().is_some_and(|(_, fmt, _)| {
                *fmt != self.frame_format(self.needs_hdr(hdr_peak, effects), changed)
            })
    }
    fn check_hr(&mut self, call: &'static str, code: HRESULT) -> Result<(), FfiError> {
        if code.is_ok() {
            return Ok(());
        }
        if morf_hal_core::resilience::classify_d3d11_hresult(code.0)
            == morf_hal_core::resilience::GpuErrorClass::DeviceLost
        {
            self.device_lost = true;
            self.shared
                .device_lost
                .store(true, core::sync::atomic::Ordering::Relaxed);
        }
        hr(call, code)
    }

    pub fn ring_slot_mut(&mut self, len: usize, _slot: usize) -> Result<&mut [u8], FfiError> {
        if self.cpu_ring.len() < len {
            self.cpu_ring.resize(len, 0);
        }
        Ok(&mut self.cpu_ring[..len])
    }

    pub fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
        morf_hal_core::validate_texture_extent_2d(
            desc.width,
            desc.height,
            D3D11_MAX_TEXTURE_DIM_2D,
        )?;
        let dev = self.shared.device();
        let fmt = atlas_dxgi(desc.format);
        let want_uav = desc.storage && desc.format.supports_storage_image();
        let bind = if want_uav {
            bind_flags(D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS)
        } else {
            D3D11_BIND_SHADER_RESOURCE.0 as u32
        };
        let tex = create_tex2d(
            dev,
            desc.width,
            desc.height,
            fmt,
            D3D11_USAGE_DEFAULT,
            bind,
            0,
        )?;
        let srv = create_tex_srv(dev, &tex, fmt)?;
        let uav = if want_uav {
            let u = create_tex_uav(dev, &tex, fmt)?;
            if let Ok(st) = self.shared.state.lock()
                && let Ok(dc) = st.dc()
            {
                // SAFETY: `dc` and `u` are live; clears new storage atlas to zero.
                unsafe { dc.ClearUnorderedAccessViewFloat(&u, &[0.0; 4]) };
            }
            Some(u)
        } else {
            None
        };
        if let Some(pos) = self.atlases.iter().position(|(_, _, d)| d.id == desc.id) {
            self.atlases.swap_remove(pos);
        }
        if let Some(pos) = self.atlas_uavs.iter().position(|(id, _)| *id == desc.id) {
            self.atlas_uavs.swap_remove(pos);
        }
        self.atlases.push((tex, srv, desc));
        if let Some(u) = uav {
            self.atlas_uavs.push((desc.id, u));
        }
        Ok(())
    }

    pub fn register_compute_pipeline(&mut self, desc: ComputePipelineDesc) -> Result<(), FfiError> {
        let shared = Arc::clone(&self.shared);
        self.compute
            .register_pipeline(&shared, desc, CacheFlush::Immediate)
    }

    pub fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
        self.compute.destroy_pipeline(id);
        Ok(())
    }

    pub fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
        self.compute.create_buffer(self.shared.device(), desc)
    }

    pub fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
        self.compute.destroy_buffer(id);
        Ok(())
    }

    pub fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        let shared = Arc::clone(&self.shared);
        self.compute.queue_op(&shared, op)
    }

    pub fn clear_queued_compute(&mut self) {
        self.compute.clear_pending();
    }

    pub fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError> {
        if ops.is_empty() {
            return Ok(None);
        }
        let shared = Arc::clone(&self.shared);
        let mut precompiled = D3d11ComputeState::precompile_ops(&shared, &ops)?;
        let mut st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        let res = self.compute.execute_ops_locked(
            &mut st,
            shared.device(),
            &self.atlases,
            &self.atlas_uavs,
            ops,
            &mut precompiled,
        );
        if let Ok(dc) = st.dc() {
            // SAFETY: `dc` is live under `SharedState` lock.
            unsafe { dc.Flush() };
        }
        drop(st);
        res?;
        shared.drain_debug_messages()?;
        Ok(None)
    }

    #[must_use]
    pub fn compute_buffer_bytes(&self) -> (usize, usize) {
        self.compute.buffer_bytes()
    }

    pub fn read_compute_buffer(
        &mut self,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>, FfiError> {
        let shared = Arc::clone(&self.shared);
        let st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        self.compute
            .read_buffer(st.dc()?, shared.device(), id, offset, size)
    }

    pub fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
        let (tex, desc) = self
            .atlases
            .iter()
            .find(|(_, _, d)| d.id == id)
            .map(|(t, _, d)| (t.clone(), *d))
            .ok_or(FfiError::UnknownAtlas(id))?;
        if desc.format != AtlasFormat::Rgba8Unorm || !desc.storage {
            return Err(FfiError::AtlasFormatMismatch(id));
        }
        self.read_tex(
            &tex,
            [desc.width, desc.height],
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
        )
    }

    pub fn warm_shaders(&mut self, shaders: &[(u64, &str)]) -> Result<(), FfiError> {
        let _flush = self.shared.defer_cache_flush();
        for &(id, hlsl) in shaders {
            if !hlsl.is_empty()
                && let Err(err) = self.shared.custom_ps(false, id, hlsl, CacheFlush::Defer)
                && (!is_non_retiring_custom_shader_error(&err) || self.shared.is_device_lost())
            {
                return Err(err);
            }
        }
        Ok(())
    }

    // ---- Swapchain Management (Composition / FlipSequential / BitBltDiscard) ----

    pub fn attach_surface(
        &mut self,
        surface: NativeSurface,
        width: u32,
        height: u32,
    ) -> Result<(), FfiError> {
        self.attach_surface_with_alpha(surface, width, height, false)
    }

    fn is_child_hwnd(hwnd: usize) -> bool {
        // SAFETY: `GetWindowLongW(hwnd, GWL_STYLE)` is safe for any valid HWND; returns 0 on failure.
        (unsafe { GetWindowLongW(HWND(hwnd as *mut c_void), GWL_STYLE) } as u32 & WS_CHILD.0) != 0
    }

    fn is_root_window_iconic(hwnd: usize) -> bool {
        let hwnd = HWND(hwnd as *mut c_void);
        // SAFETY: `GetAncestor` and `IsIconic` are read-only Win32 queries safe for any HWND.
        unsafe {
            let root = GetAncestor(hwnd, GA_ROOT);
            let target = if root.0.is_null() { hwnd } else { root };
            IsIconic(target).0 != 0
        }
    }

    #[inline]
    fn classify_hr(code: HRESULT) -> PresentHr {
        if code == S_OK {
            PresentHr::Ok
        } else if code == DXGI_STATUS_OCCLUDED {
            PresentHr::Occluded
        } else if code == DXGI_ERROR_WAS_STILL_DRAWING {
            PresentHr::WasStillDrawing
        } else if code == DXGI_ERROR_INVALID_CALL {
            PresentHr::InvalidCall
        } else {
            PresentHr::Other(code.0)
        }
    }

    pub fn attach_surface_with_alpha(
        &mut self,
        surface: NativeSurface,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(), FfiError> {
        let NativeSurface::Win32 { hwnd, .. } = surface else {
            return Err(FfiError::Backend("D3D11 requires NativeSurface::Win32"));
        };
        if hwnd == 0 {
            return Err(FfiError::Backend("null HWND"));
        }
        if width == 0 || height == 0 {
            return Err(FfiError::InvalidDimensions { width, height });
        }
        self.detach_surface();
        let is_child = Self::is_child_hwnd(hwnd);
        // Create swapchain strictly outside `SharedD3d11::state` so DXGI window/HWND calls
        // (`CreateSwapChainForHwnd` / `MakeWindowAssociation`) never deadlock sibling instances.
        let (created, dcomp) = self.create_swapchain(hwnd, is_child, width, height, transparent)?;
        let (mode, swapchain, swapchain1, buffer_count, dcomp_target, dcomp_visual) = created;
        let (backbuf, rtv) = match self.acquire_swapchain_rtv(&swapchain) {
            Ok(pair) => pair,
            Err(e) => {
                Self::release_dcomp_objects(dcomp.as_ref(), dcomp_target, dcomp_visual);
                return Err(e);
            }
        };
        let actual_transparent = effective_transparent(transparent, mode);
        self.swapchain = Some(D3d11Swapchain {
            hwnd,
            is_child,
            requested_transparent: transparent,
            transparent: actual_transparent,
            mode,
            buffer_count,
            rtv: Some(rtv),
            backbuf: Some(backbuf),
            dcomp_visual,
            dcomp_target,
            swapchain1,
            swapchain,
            extent: [width, height],
            first_present: true,
            present_idx: 0,
        });
        self.present.on_surface_changed();
        self.ages.reset(
            if mode.supports_partial_present() {
                buffer_count as usize
            } else {
                1
            },
            [width, height],
        );
        Ok(())
    }

    pub fn set_surface_transparent(&mut self, transparent: bool) {
        let Some(sc) = self.swapchain.as_ref() else {
            return;
        };
        if sc.requested_transparent == transparent {
            return;
        }
        let (hwnd, [w, h]) = (sc.hwnd, sc.extent);
        let _ = self.attach_surface_with_alpha(
            NativeSurface::Win32 { hinstance: 0, hwnd },
            w,
            h,
            transparent,
        );
    }

    pub fn detach_surface(&mut self) {
        let _ = self.finish();
        if let Some(sc) = self.swapchain.take() {
            let dcomp = self
                .shared
                .state
                .lock()
                .ok()
                .and_then(|s| s.dcomp_dev.clone());
            Self::drop_swapchain(dcomp.as_ref(), sc);
        }
        self.present.on_surface_changed();
    }

    fn create_swapchain(
        &self,
        hwnd: usize,
        is_child: bool,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(CreatedSwapchain, Option<IDCompositionDevice>), FfiError> {
        let ladder = swapchain_fallback_ladder(is_child, transparent, self.gdi_policy);
        let mut last_err = None;
        for (step, &mode) in ladder.iter().enumerate() {
            let attempt = match mode {
                SwapchainMode::Composition => {
                    self.create_composition_swapchain(hwnd, width, height, transparent)
                }
                SwapchainMode::FlipSequential => self
                    .create_flip_sequential_swapchain(hwnd, width, height)
                    .map(|created| (created, None)),
                SwapchainMode::BitBltDiscard => self
                    .create_bitblt_swapchain(hwnd, width, height)
                    .map(|created| (created, None)),
            };
            match attempt {
                Ok(res) => return Ok(res),
                Err(err) => {
                    if matches!(
                        err,
                        FfiError::D3d11 { hresult, .. }
                            if morf_hal_core::resilience::classify_d3d11_hresult(hresult)
                                == morf_hal_core::resilience::GpuErrorClass::DeviceLost
                    ) {
                        return Err(err);
                    }
                    if let Some(&next) = ladder.get(step + 1) {
                        eprintln!(
                            "[morf-hal-d3d11] {} swapchain creation failed ({err}); falling back to {}",
                            mode.as_str(),
                            next.as_str(),
                        );
                    }
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or(FfiError::Backend("D3D11 swapchain creation failed")))
    }

    fn create_composition_swapchain(
        &self,
        hwnd: usize,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(CreatedSwapchain, Option<IDCompositionDevice>), FfiError> {
        let factory2 = self.shared.factory2().ok_or(FfiError::Backend(
            "DirectComposition requires IDXGIFactory2",
        ))?;
        let dcomp_dev = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
            st.ensure_dcomp_device(self.shared.device())?
        };
        let alpha_mode = if transparent {
            DXGI_ALPHA_MODE_PREMULTIPLIED
        } else {
            DXGI_ALPHA_MODE_IGNORE
        };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: alpha_mode,
            Flags: 0,
        };
        // SAFETY: `factory2` and `device` are live COM interfaces.
        let sc1 =
            unsafe { factory2.CreateSwapChainForComposition(self.shared.device(), &desc, None) }
                .map_err(|e| hr_err("CreateSwapChainForComposition", e))?;
        let mut target: Option<IDCompositionTarget> = None;
        let mut visual: Option<IDCompositionVisual> = None;
        let bind_res = (|| -> Result<(), FfiError> {
            // SAFETY: `dcomp_dev` is live and `hwnd` is a valid Win32 window handle.
            let t = unsafe { dcomp_dev.CreateTargetForHwnd(HWND(hwnd as *mut c_void), true) }
                .map_err(|e| hr_err("IDCompositionDevice::CreateTargetForHwnd", e))?;
            // Assign immediately so any later failure (`CreateVisual`/`SetContent`/`SetRoot`/`Commit`)
            // still runs `release_dcomp_objects` (`SetRoot(None)` + `Commit()`) before fallback.
            let t_ref = target.insert(t);
            // SAFETY: `dcomp_dev` is live.
            let v = unsafe { dcomp_dev.CreateVisual() }
                .map_err(|e| hr_err("IDCompositionDevice::CreateVisual", e))?;
            let v_ref = visual.insert(v);
            // SAFETY: binds composition swapchain to visual, attaches visual to target, commits tree.
            unsafe { v_ref.SetContent(&sc1) }
                .map_err(|e| hr_err("IDCompositionVisual::SetContent", e))?;
            // SAFETY: `t_ref` and `v_ref` are live DirectComposition objects.
            unsafe { t_ref.SetRoot(&*v_ref) }
                .map_err(|e| hr_err("IDCompositionTarget::SetRoot", e))?;
            // SAFETY: commits the DirectComposition visual tree.
            unsafe { dcomp_dev.Commit() }.map_err(|e| hr_err("IDCompositionDevice::Commit", e))?;
            Ok(())
        })();
        if let Err(e) = bind_res {
            Self::release_dcomp_objects(Some(&dcomp_dev), target, visual);
            return Err(e);
        }
        let sc: IDXGISwapChain = sc1.clone().into();
        Ok((
            (SwapchainMode::Composition, sc, Some(sc1), 2, target, visual),
            Some(dcomp_dev),
        ))
    }

    fn create_bitblt_swapchain(
        &self,
        hwnd: usize,
        width: u32,
        height: u32,
    ) -> Result<CreatedSwapchain, FfiError> {
        if let Some(factory2) = self.shared.factory2() {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Stereo: BOOL(0),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 1,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
                Flags: 0,
            };
            // SAFETY: `CreateSwapChainForHwnd` (`DXGI_SWAP_EFFECT_DISCARD`, 1 buffer) on live `factory2`.
            if let Ok(sc1) = unsafe {
                factory2.CreateSwapChainForHwnd(
                    self.shared.device(),
                    HWND(hwnd as *mut c_void),
                    &desc,
                    None,
                    None,
                )
            } {
                self.disable_alt_enter(hwnd);
                let sc: IDXGISwapChain = sc1.clone().into();
                return Ok((SwapchainMode::BitBltDiscard, sc, Some(sc1), 1, None, None));
            }
        }
        let legacy = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: width,
                Height: height,
                RefreshRate: DXGI_RATIONAL {
                    Numerator: 0,
                    Denominator: 1,
                },
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
                Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 1,
            OutputWindow: HWND(hwnd as *mut c_void),
            Windowed: BOOL(1),
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: 0,
        };
        let mut sc = None;
        // SAFETY: `IDXGIFactory::CreateSwapChain` legacy BitBlt fallback on live `factory1`.
        hr("IDXGIFactory::CreateSwapChain(BitBlt)", unsafe {
            self.shared
                .factory1()
                .CreateSwapChain(self.shared.device(), &legacy, &mut sc)
        })?;
        let sc = sc.ok_or(FfiError::Backend(
            "IDXGIFactory::CreateSwapChain returned null",
        ))?;
        self.disable_alt_enter(hwnd);
        let sc1: Option<IDXGISwapChain1> = sc.cast().ok();
        Ok((SwapchainMode::BitBltDiscard, sc, sc1, 1, None, None))
    }

    fn create_flip_sequential_swapchain(
        &self,
        hwnd: usize,
        width: u32,
        height: u32,
    ) -> Result<CreatedSwapchain, FfiError> {
        let factory2 = self
            .shared
            .factory2()
            .ok_or(FfiError::Backend("FlipSequential requires IDXGIFactory2"))?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            // Keep the last frame at 1:1 until the next one, instead of stretching it to a new size.
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
            Flags: 0,
        };
        // SAFETY: `CreateSwapChainForHwnd` (`FLIP_SEQUENTIAL`, zero `ALLOW_TEARING`) on live `factory2`.
        let sc1 = unsafe {
            factory2.CreateSwapChainForHwnd(
                self.shared.device(),
                HWND(hwnd as *mut c_void),
                &desc,
                None,
                None,
            )
        }
        .map_err(|e| hr_err("CreateSwapChainForHwnd(FlipSequential)", e))?;
        self.disable_alt_enter(hwnd);
        let sc: IDXGISwapChain = sc1.clone().into();
        Ok((SwapchainMode::FlipSequential, sc, Some(sc1), 2, None, None))
    }

    fn disable_alt_enter(&self, hwnd: usize) {
        // SAFETY: `MakeWindowAssociation` on live `factory1` disables DXGI Alt+Enter takeover.
        unsafe {
            let _ = self
                .shared
                .factory1()
                .MakeWindowAssociation(HWND(hwnd as *mut c_void), DXGI_MWA_NO_ALT_ENTER);
        }
    }

    fn acquire_swapchain_rtv(
        &self,
        sc: &IDXGISwapChain,
    ) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView), FfiError> {
        // SAFETY: `IDXGISwapChain::GetBuffer(0)` returns the swapchain backbuffer texture.
        let backbuf: ID3D11Texture2D =
            unsafe { sc.GetBuffer(0) }.map_err(|e| hr_err("IDXGISwapChain::GetBuffer(0)", e))?;
        let rtv = create_tex_rtv(
            self.shared.device(),
            &backbuf,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        )?;
        Ok((backbuf, rtv))
    }

    fn release_dcomp_objects(
        dcomp_dev: Option<&IDCompositionDevice>,
        target: Option<IDCompositionTarget>,
        visual: Option<IDCompositionVisual>,
    ) {
        if let Some(t) = target.as_ref() {
            // SAFETY: clear DirectComposition root and commit before releasing COM handles.
            unsafe {
                let _ = t.SetRoot(None);
                if let Some(dcomp) = dcomp_dev {
                    let _ = dcomp.Commit();
                }
            }
        }
        drop(visual);
        drop(target);
    }

    fn drop_swapchain(dcomp_dev: Option<&IDCompositionDevice>, mut sc: D3d11Swapchain) {
        sc.rtv = None;
        sc.backbuf = None;
        Self::release_dcomp_objects(dcomp_dev, sc.dcomp_target.take(), sc.dcomp_visual.take());
        drop(sc);
    }

    // ---- Buffers & Render Targets ----

    fn ensure_dynamic_buf(
        dev: &ID3D11Device,
        slot: &mut Option<(ID3D11Buffer, ID3D11ShaderResourceView, usize)>,
        need: usize,
        stride: u32,
    ) -> Result<(), FfiError> {
        let req = need.max(stride as usize * 16);
        if slot.as_ref().is_some_and(|(_, _, cap)| req <= *cap) {
            return Ok(());
        }
        let cap = req.next_power_of_two().max(4096);
        let (buf, srv) = create_structured_buf(
            dev,
            u32::try_from(cap).map_err(|_| FfiError::Backend("D3D11 buffer too large"))?,
            stride,
            true,
        )?;
        *slot = Some((buf, srv, cap));
        Ok(())
    }

    fn upload_dynamic_buf(
        dc: &ID3D11DeviceContext,
        buf: &ID3D11Buffer,
        bytes: &[u8],
    ) -> Result<(), FfiError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `dc` and `buf` are live dynamic structured buffers; `bytes.len() <= capacity`.
        unsafe {
            dc.Map(buf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| hr_err("ID3D11DeviceContext::Map(dynamic_buf)", e))?;
            if mapped.pData.is_null() {
                dc.Unmap(buf, 0);
                return Err(FfiError::Backend(
                    "ID3D11DeviceContext::Map(dynamic_buf) returned null",
                ));
            }
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.pData.cast::<u8>(), bytes.len());
            dc.Unmap(buf, 0);
        }
        Ok(())
    }

    fn ensure_records(&mut self, dc: &ID3D11DeviceContext, needed: usize) -> Result<(), FfiError> {
        let need = needed.max(256);
        if self
            .records_buf
            .as_ref()
            .is_some_and(|(_, _, cap)| need <= *cap)
        {
            return Ok(());
        }
        let cap = need.max(64 * 1024).next_power_of_two();
        let (buf, srv) = create_structured_buf(
            self.shared.device(),
            u32::try_from(cap).map_err(|_| FfiError::Backend("D3D11 records too large"))?,
            16,
            false,
        )?;
        if let Some((old_buf, _, _)) = self.records_buf.as_ref()
            && self.records_used > 0
        {
            let bx = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: self.records_used as u32,
                bottom: 1,
                back: 1,
            };
            // SAFETY: preserves cached records on GPU timeline before replacing `old_buf`.
            unsafe {
                dc.CopySubresourceRegion(&buf, 0, 0, 0, 0, old_buf, 0, Some(&bx));
            }
        }
        self.records_buf = Some((buf, srv, cap));
        Ok(())
    }

    fn ensure_target(
        &mut self,
        extent: [u32; 2],
        format: DXGI_FORMAT,
        bloom: bool,
    ) -> Result<(), FfiError> {
        let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), extent.map(u64::from));
        if let Some((e, f, _)) = self.target.as_mut()
            && *f == format
            && vw <= cw
            && vh <= ch
            && 4 * vw * vh >= cw * ch
            && (!bloom || self.target_cap == extent)
        {
            *e = extent;
            return Ok(());
        }
        let cap = if bloom {
            extent
        } else {
            [
                extent[0].div_ceil(256).max(1) * 256,
                extent[1].div_ceil(256).max(1) * 256,
            ]
        };
        let t = create_tex_rtv_srv(self.shared.device(), cap[0], cap[1], format)?;
        match self.target.replace((extent, format, t)) {
            Some((pe, pf, old)) if pf == format => {
                if !(self.fresh_target && self.grown_from.is_some()) {
                    self.grown_from = Some((pe, old));
                }
            }
            Some(_) => {
                self.grown_from = None;
            }
            None => {}
        }
        (self.target_cap, self.fresh_target) = (cap, true);
        Ok(())
    }

    fn ensure_blur(&mut self, need: [u32; 2]) -> Result<(), FfiError> {
        let have = if self.blur.1.is_some() {
            self.blur.0
        } else {
            [0; 2]
        };
        let Some([w, h]) = grow_stroke_scratch_extent(have, need) else {
            return Ok(());
        };
        let next = create_tex_rtv_srv(self.shared.device(), w, h, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
        self.blur = ([w, h], Some(next));
        Ok(())
    }

    fn ensure_post(&mut self, extent: [u32; 2], bloom: bool) -> Result<(), FfiError> {
        let ([cw, ch], [vw, vh]) = (self.post.cap.map(u64::from), extent.map(u64::from));
        let fits = self.post.output.is_some()
            && vw <= cw
            && vh <= ch
            && 4 * vw * vh >= cw * ch
            && (!bloom || self.post.cap == extent);
        if fits && (!bloom || (self.post.extent == extent && self.post.bloom[0].is_some())) {
            if self.post.extent != extent {
                self.post.extent = extent;
                if self.swapchain.is_none() {
                    self.ages.set_extent(extent);
                }
            }
            return Ok(());
        }
        self.post.bloom = [None, None, None];
        if !fits {
            self.post.output = None;
            let cap = if bloom {
                extent
            } else {
                [
                    extent[0].div_ceil(256).max(1) * 256,
                    extent[1].div_ceil(256).max(1) * 256,
                ]
            };
            self.post.output = Some(create_tex_rtv_srv(
                self.shared.device(),
                cap[0],
                cap[1],
                DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            )?);
            (self.post.extent, self.post.cap, self.post.presented) = (extent, cap, false);
            if self.swapchain.is_none() {
                self.ages.reset(1, extent);
            }
        } else {
            self.post.extent = extent;
            if self.swapchain.is_none() {
                self.ages.set_extent(extent);
            }
        }
        if bloom {
            let (mut w, mut h) = (extent[0], extent[1]);
            for slot in &mut self.post.bloom {
                w = (w / 2).max(1);
                h = (h / 2).max(1);
                *slot = Some(create_tex_rtv_srv(
                    self.shared.device(),
                    w,
                    h,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                )?);
            }
        }
        Ok(())
    }

    fn atlas_srv(
        &self,
        id: AtlasTextureId,
        dummy: &ID3D11ShaderResourceView,
    ) -> ID3D11ShaderResourceView {
        self.atlases
            .iter()
            .find(|(_, _, d)| d.id == id)
            .map_or_else(|| dummy.clone(), |(_, srv, _)| srv.clone())
    }

    // ---- Frame Execution Helpers ----

    fn upload_frame_buffers(
        &mut self,
        dc: &ID3D11DeviceContext,
        ssbo: [(usize, usize); 2],
        record_copies: &[(usize, usize, usize)],
        max_records: usize,
    ) -> Result<(), FfiError> {
        self.ensure_records(dc, max_records)?;
        if let Some((buf, _, _)) = self.prims_buf.as_ref() {
            let (off, len) = ssbo[0];
            if len > 0 && off + len <= self.cpu_ring.len() {
                Self::upload_dynamic_buf(dc, buf, &self.cpu_ring[off..off + len])?;
            }
        }
        if let Some((buf, _, _)) = self.styles_buf.as_ref() {
            let (off, len) = ssbo[1];
            if len > 0 && off + len <= self.cpu_ring.len() {
                Self::upload_dynamic_buf(dc, buf, &self.cpu_ring[off..off + len])?;
            }
        }
        if let Some((rec_buf, _, _)) = self.records_buf.as_ref() {
            for &(src_off, dst_off, len) in record_copies {
                if len == 0 || src_off + len > self.cpu_ring.len() {
                    continue;
                }
                let bx = D3D11_BOX {
                    left: dst_off as u32,
                    top: 0,
                    front: 0,
                    right: (dst_off + len) as u32,
                    bottom: 1,
                    back: 1,
                };
                // SAFETY: `rec_buf` is sized >= `dst_off + len`.
                unsafe {
                    dc.UpdateSubresource(
                        rec_buf,
                        0,
                        Some(&bx),
                        self.cpu_ring[src_off..].as_ptr().cast(),
                        len as u32,
                        0,
                    );
                }
            }
        }
        Ok(())
    }

    fn prepare_frame_pipes(
        &mut self,
        stream: &CommandStream<'_>,
        shaders: &[GpuShader<'_>],
        fx: &GpuFrameEffects<'_>,
        has_clip: bool,
    ) -> Result<(), FfiError> {
        let shared = Arc::clone(&self.shared);
        let _flush = shared.defer_cache_flush();
        self.frame_pipes.clear();
        self.frame_pipes
            .push(shared.quad_pipe(has_clip, BlendMode::SrcOver, false)?);
        self.frame_blend_pipes.clear();
        for &cmd in stream.commands() {
            let GpuCommand::BindShader(slot, blend) = cmd else {
                continue;
            };
            if self
                .frame_blend_pipes
                .iter()
                .any(|e| e.0 == slot && e.1 == blend)
            {
                continue;
            }
            let (p1, p2) = match slot {
                None => (
                    shared.quad_pipe(has_clip, blend, false)?,
                    if blend == BlendMode::Multiply {
                        Some(shared.quad_pipe(has_clip, blend, true)?)
                    } else {
                        None
                    },
                ),
                Some(s) => {
                    let sh = shaders
                        .get(s as usize)
                        .ok_or(FfiError::Backend("shader slot outside frame shaders"))?;
                    let resolve_custom = |uncovered: bool| -> Result<_, FfiError> {
                        if sh.hlsl.is_empty() {
                            return shared.quad_pipe(has_clip, blend, uncovered);
                        }
                        match shared.custom_pipe(
                            sh.id,
                            sh.hlsl,
                            blend,
                            uncovered,
                            CacheFlush::Defer,
                        ) {
                            Ok(pipe) => Ok(pipe),
                            Err(err)
                                if is_non_retiring_custom_shader_error(&err)
                                    && !shared.is_device_lost() =>
                            {
                                shared.quad_pipe(has_clip, blend, uncovered)
                            }
                            Err(err) => Err(err),
                        }
                    };
                    (
                        resolve_custom(false)?,
                        if blend == BlendMode::Multiply {
                            Some(resolve_custom(true)?)
                        } else {
                            None
                        },
                    )
                }
            };
            self.frame_blend_pipes.push((slot, blend, p1, p2));
        }
        self.frame_effect_pipes.clear();
        for sh in fx.effect_shaders {
            let pipe = if sh.hlsl.is_empty() {
                shared.fallback_effect_pipe(CacheFlush::Defer)?
            } else {
                match shared.effect_pipe(sh.id, sh.hlsl, CacheFlush::Defer) {
                    Ok(pipe) => pipe,
                    Err(err)
                        if is_non_retiring_custom_shader_error(&err)
                            && !shared.is_device_lost() =>
                    {
                        shared.fallback_effect_pipe(CacheFlush::Defer)?
                    }
                    Err(err) => return Err(err),
                }
            };
            self.frame_effect_pipes.push(pipe);
        }
        Ok(())
    }

    /// Safely resizes an attached swapchain outside `SharedD3d11::state` (never retains null
    /// backbuffer pointers, never leaks COM handles, and never holds `SharedState` across DXGI
    /// `ResizeBuffers` or fallback swapchain recreation).
    fn prepare_present_target(
        &mut self,
        viewport: [u32; 2],
        bloom: bool,
    ) -> Result<
        (
            ID3D11Texture2D,
            ID3D11RenderTargetView,
            SwapchainMode,
            bool,
            bool,
            usize,
        ),
        FfiError,
    > {
        if let Some(mut sc) = self.swapchain.take() {
            if sc.extent != viewport {
                // Acquire `SharedState` only long enough to unbind RTVs, drop backbuffer/RTV refs,
                // and flush deferred destruction before releasing the lock for `ResizeBuffers`.
                let dcomp = {
                    let st = self
                        .shared
                        .state
                        .lock()
                        .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
                    let dc = st.dc()?;
                    // SAFETY: unbind all RTVs, drop backbuffer/RTV refs, then flush before `ResizeBuffers`.
                    unsafe { dc.OMSetRenderTargets(None, None) };
                    sc.rtv = None;
                    sc.backbuf = None;
                    // SAFETY: `dc` is live under `SharedState` lock.
                    unsafe { dc.Flush() };
                    st.dcomp_dev.clone()
                };
                // SAFETY: all backbuffer refs were released and flushed above; `SharedState` is unlocked.
                let resize_res = unsafe {
                    sc.swapchain.ResizeBuffers(
                        sc.buffer_count,
                        viewport[0],
                        viewport[1],
                        DXGI_FORMAT_R8G8B8A8_UNORM,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )
                };
                if let Err(err) = resize_res {
                    let code = err.code();
                    let (hwnd, is_child, requested_transparent) =
                        (sc.hwnd, sc.is_child, sc.requested_transparent);
                    Self::drop_swapchain(dcomp.as_ref(), sc);
                    self.present.on_surface_changed();
                    if morf_hal_core::resilience::classify_d3d11_hresult(code.0)
                        == morf_hal_core::resilience::GpuErrorClass::DeviceLost
                    {
                        self.check_hr("IDXGISwapChain::ResizeBuffers", code)?;
                    }
                    // Non-device-lost resize failure: flush released swapchain briefly under lock,
                    // then recreate on the same HWND strictly outside `SharedState`.
                    {
                        let st = self
                            .shared
                            .state
                            .lock()
                            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
                        // SAFETY: `dc` is live under `SharedState` lock.
                        unsafe { st.dc()?.Flush() };
                    }
                    let (created, new_dcomp) = self.create_swapchain(
                        hwnd,
                        is_child,
                        viewport[0],
                        viewport[1],
                        requested_transparent,
                    )?;
                    let (mode, swapchain, swapchain1, buffer_count, dcomp_target, dcomp_visual) =
                        created;
                    let (backbuf, rtv) = match self.acquire_swapchain_rtv(&swapchain) {
                        Ok(pair) => pair,
                        Err(e) => {
                            Self::release_dcomp_objects(
                                new_dcomp.as_ref().or(dcomp.as_ref()),
                                dcomp_target,
                                dcomp_visual,
                            );
                            return Err(e);
                        }
                    };
                    sc = D3d11Swapchain {
                        hwnd,
                        is_child,
                        requested_transparent,
                        transparent: effective_transparent(requested_transparent, mode),
                        mode,
                        buffer_count,
                        rtv: Some(rtv),
                        backbuf: Some(backbuf),
                        dcomp_visual,
                        dcomp_target,
                        swapchain1,
                        swapchain,
                        extent: viewport,
                        first_present: true,
                        present_idx: 0,
                    };
                    self.present.on_surface_changed();
                    self.ages.reset(
                        if mode.supports_partial_present() {
                            buffer_count as usize
                        } else {
                            1
                        },
                        viewport,
                    );
                } else {
                    match self.acquire_swapchain_rtv(&sc.swapchain) {
                        Ok((bb, rtv)) => {
                            sc.backbuf = Some(bb);
                            sc.rtv = Some(rtv);
                            sc.extent = viewport;
                            sc.first_present = true;
                            sc.present_idx = 0;
                            if sc.mode == SwapchainMode::Composition
                                && let Some(dcomp) = dcomp.as_ref()
                            {
                                // SAFETY: updates the DirectComposition tree after swapchain buffer resize.
                                let _ = unsafe { dcomp.Commit() };
                            }
                            self.present.on_surface_changed();
                            self.ages.reset(
                                if sc.mode.supports_partial_present() {
                                    sc.buffer_count as usize
                                } else {
                                    1
                                },
                                viewport,
                            );
                        }
                        Err(e) => {
                            Self::drop_swapchain(dcomp.as_ref(), sc);
                            self.present.on_surface_changed();
                            return Err(e);
                        }
                    }
                }
            }
            let bb = sc
                .backbuf
                .clone()
                .ok_or(FfiError::Backend("missing D3D11 swapchain backbuffer"))?;
            let rtv = sc
                .rtv
                .clone()
                .ok_or(FfiError::Backend("missing D3D11 swapchain RTV"))?;
            let out = (
                bb,
                rtv,
                sc.mode,
                sc.is_child,
                sc.first_present,
                sc.present_idx % (sc.buffer_count as usize),
            );
            self.swapchain = Some(sc);
            if bloom {
                self.ensure_post(viewport, true)?;
            }
            Ok(out)
        } else {
            self.ensure_post(viewport, bloom)?;
            let post_out = self
                .post
                .output
                .as_ref()
                .ok_or(FfiError::Backend("missing D3D11 post output"))?;
            Ok((
                post_out.tex.clone(),
                post_out.rtv.clone(),
                SwapchainMode::FlipSequential,
                false,
                false,
                0,
            ))
        }
    }

    fn present_swapchain(&mut self, dirty_rects: &[D3d11Rect]) -> Result<(), FfiError> {
        let Some(sc) = self.swapchain.as_mut() else {
            self.post.presented = true;
            self.present.on_headless_present();
            return Ok(());
        };
        let sync = resolve_present_sync(self.vsync, sc.mode, sc.is_child);
        let has_sc1 = sc.swapchain1.is_some();
        let call_present = |sc: &D3d11Swapchain, flags: DXGI_PRESENT| -> HRESULT {
            if let Some(sc1) = sc.swapchain1.as_ref()
                && sc.mode.supports_partial_present()
            {
                // Never pass `DirtyRects` when `SyncInterval == 0` (`!self.vsync`): DWM frame discard
                // under unsynchronized presents can desync `PresentAges` across flip-model buffers.
                let mut win_rects = [RECT::default(); 16];
                let effective_len = if sync == 0 {
                    0
                } else {
                    let n = dirty_rects.len().min(win_rects.len());
                    for (dst, src) in win_rects[..n].iter_mut().zip(&dirty_rects[..n]) {
                        *dst = RECT {
                            left: src.left,
                            top: src.top,
                            right: src.right,
                            bottom: src.bottom,
                        };
                    }
                    n
                };
                let params = DXGI_PRESENT_PARAMETERS {
                    DirtyRectsCount: effective_len as u32,
                    pDirtyRects: if effective_len == 0 {
                        null_mut()
                    } else {
                        win_rects.as_mut_ptr()
                    },
                    pScrollRect: null_mut(),
                    pScrollOffset: null_mut(),
                };
                // SAFETY: `IDXGISwapChain1::Present1` (zero `ALLOW_TEARING`) on live `sc1`.
                unsafe { sc1.Present1(sync, flags, &params) }
            } else {
                // SAFETY: `IDXGISwapChain::Present` for `BitBltDiscard` fallback.
                unsafe { sc.swapchain.Present(sync, flags) }
            }
        };

        let policy = self.present.present_flags(has_sc1);
        let used_do_not_wait = policy == PresentFlagPolicy::DoNotWait;
        let flags = match policy {
            PresentFlagPolicy::DoNotWait => DXGI_PRESENT_DO_NOT_WAIT,
            PresentFlagPolicy::Normal => DXGI_PRESENT(0),
        };
        let mut code = call_present(sc, flags);
        let mut outcome = self.present.on_present_result(
            Self::classify_hr(code),
            used_do_not_wait,
            &mut sc.first_present,
            &mut sc.present_idx,
        );
        if outcome == DxgiPresentAction::RetryWithoutDoNotWait {
            code = call_present(sc, DXGI_PRESENT(0));
            outcome = self.present.on_present_result(
                Self::classify_hr(code),
                false,
                &mut sc.first_present,
                &mut sc.present_idx,
            );
        }
        match outcome {
            DxgiPresentAction::Shown => Ok(()),
            DxgiPresentAction::Skipped { invalidate_ages } => {
                if invalidate_ages {
                    self.ages.invalidate();
                }
                Ok(())
            }
            DxgiPresentAction::RetryWithoutDoNotWait | DxgiPresentAction::Error => {
                self.ages.invalidate();
                self.check_hr("IDXGISwapChain::Present", code)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute(
        &mut self,
        stream: &CommandStream<'_>,
        ssbo: [(usize, usize); 2],
        record_copies: &[(usize, usize, usize)],
        atlas: &[AtlasUploadDesc<'_>],
        clear_color: Option<[f32; 4]>,
        viewport: [u32; 2],
        hdr_peak: f32,
        damage: Option<[u32; 4]>,
        shaders: &[GpuShader<'_>],
        fx: &GpuFrameEffects<'_>,
    ) -> Result<DispatchStats, FfiError> {
        // Decide up front whether to skip swapchain target/present while still executing compute,
        // atlas/record uploads, glyph bakes, and offscreen target draws so persistent GPU state
        // stays consistent with `GpuPresenter` / `MorfEditor` across minimize/occlusion restore.
        let mut skip_swapchain_present = false;
        if let Some(sc) = self.swapchain.as_ref() {
            if should_skip_minimized(sc.first_present, Self::is_root_window_iconic(sc.hwnd)) {
                self.present.on_minimized_skip();
                skip_swapchain_present = true;
            } else if self.present.occlusion_probe_action() == OcclusionProbeAction::ProbeTest {
                // SAFETY: `DXGI_PRESENT_TEST` probes occlusion before locking `SharedState` or rendering.
                let code = unsafe { sc.swapchain.Present(0, DXGI_PRESENT_TEST) };
                match self.present.on_occlusion_probe(Self::classify_hr(code)) {
                    OcclusionProbeOutcome::Recovered => {}
                    OcclusionProbeOutcome::StillOccluded => {
                        skip_swapchain_present = true;
                    }
                    OcclusionProbeOutcome::Error => {
                        self.ages.invalidate();
                        self.check_hr("IDXGISwapChain::Present(TEST)", code)?;
                        skip_swapchain_present = true;
                    }
                }
            }
        }
        let config = self
            .config
            .or_else(|| self.swapchain.is_some().then(PresentConfig::default));
        let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
        let has_fx = !fx.is_empty()
            || stream
                .commands()
                .iter()
                .any(|c| matches!(c, GpuCommand::BackdropBlur(_) | GpuCommand::PushLayer(_)));
        let effects = !shaders.is_empty()
            || has_fx
            || stream
                .commands()
                .iter()
                .any(|c| matches!(c, GpuCommand::BindShader(_, _)));
        if damage.is_none() {
            self.opaque = clear_color.is_some_and(|c| c[3] >= 1.0);
        }
        let hdr = self.needs_hdr(hdr_peak, effects);
        if hdr && changed {
            self.hdr_until = self.frames + HDR_HOLD;
        }
        let format = self.frame_format(hdr, changed);
        let bloom = config.is_some_and(|c| c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold);
        if self.switches_target(hdr_peak, effects, damage) {
            return Err(FfiError::NeedsFullFrame);
        }
        self.ensure_target(viewport, format, bloom)?;
        let ldr = format != DXGI_FORMAT_R16G16B16A16_FLOAT;
        if has_fx || !self.fx_pool.targets.is_empty() {
            self.fx_pool.reset_frame();
        }

        let stroke_req = scan_stroke_requirements(stream);
        let (has_stroke, scratch_need) = (stroke_req.has_stroke, stroke_req.union_scratch_extent);
        if let Some(need) = scratch_need {
            self.ensure_blur(need)?;
        }
        let glyph_bake = self.glyph_bake.take();
        if glyph_bake.is_some() && self.glyph_atlas.is_none() {
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            self.glyph_atlas = Some(create_tex_rtv_srv(
                self.shared.device(),
                side,
                side,
                DXGI_FORMAT_R16_FLOAT,
            )?);
        }
        let (has_clip, has_stroke_grad) = resolve_frame_spec(self.frame_spec.take());
        Self::ensure_dynamic_buf(self.shared.device(), &mut self.prims_buf, ssbo[0].1, 32)?;
        Self::ensure_dynamic_buf(self.shared.device(), &mut self.styles_buf, ssbo[1].1, 16)?;
        let max_records = record_copies
            .iter()
            .map(|&(_, d, l)| d + l)
            .max()
            .unwrap_or(0);

        // Compile custom shaders and resize/recreate swapchains BEFORE acquiring the draw-recording
        // `SharedState` lock so `cb_ring` and immediate-context draw state remain 100% atomic.
        self.prepare_frame_pipes(stream, shaders, fx, has_clip)?;
        let will_present = config.is_some() && changed && !skip_swapchain_present;
        let present_target = if will_present {
            Some(self.prepare_present_target(viewport, bloom)?)
        } else {
            None
        };

        let shared = Arc::clone(&self.shared);
        let dev = shared.device();
        let mut st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        let dc = st.dc()?.clone();
        self.compute
            .flush_pending(&mut st, dev, &self.atlases, &self.atlas_uavs)?;
        self.upload_frame_buffers(&dc, ssbo, record_copies, max_records)?;
        let stroke_direct = if has_stroke {
            Some(st.stroke_pipe(dev, has_clip, has_stroke_grad, false)?)
        } else {
            None
        };
        let stroke_cov = if scratch_need.is_some() {
            Some(st.stroke_pipe(dev, false, false, true)?)
        } else {
            None
        };
        let glyph_bake_pipe = if glyph_bake.is_some() {
            Some(st.quad_pipe(dev, false, BlendMode::Opaque, false)?)
        } else {
            None
        };
        let post_pipes = if has_fx || (will_present && (bloom || !ldr)) {
            Some(st.post_pipes(dev)?)
        } else {
            None
        };

        let tgt = self
            .target
            .as_ref()
            .ok_or(FfiError::Backend("missing D3D11 target"))?
            .2
            .clone();
        if self.fresh_target {
            if let Some(([ow, oh], old_t)) = self.grown_from.take() {
                // SAFETY: `tgt.rtv`, `old_t.tex`, and `tgt.tex` are live matching-format targets.
                unsafe {
                    if ow < viewport[0] || oh < viewport[1] {
                        dc.ClearRenderTargetView(&tgt.rtv, &[0.0; 4]);
                    }
                    let bx = D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: ow.min(viewport[0]),
                        bottom: oh.min(viewport[1]),
                        back: 1,
                    };
                    dc.CopySubresourceRegion(&tgt.tex, 0, 0, 0, 0, &old_t.tex, 0, Some(&bx));
                }
            } else if damage.is_some() || clear_color.is_none() {
                // SAFETY: `tgt.rtv` is live.
                unsafe { dc.ClearRenderTargetView(&tgt.rtv, &[0.0; 4]) };
            }
        }

        let dummy = st.dummy_srv()?.clone();
        let rasterizer = st.rasterizer()?.clone();
        let sampler = st.sampler()?.clone();
        let prims_srv = self
            .prims_buf
            .as_ref()
            .ok_or(FfiError::Backend("missing D3D11 prims buffer"))?
            .1
            .clone();
        let styles_srv = self
            .styles_buf
            .as_ref()
            .ok_or(FfiError::Backend("missing D3D11 styles buffer"))?
            .1
            .clone();
        let records_srv = self
            .records_buf
            .as_ref()
            .ok_or(FfiError::Backend("missing D3D11 records buffer"))?
            .1
            .clone();
        let (gc, cr, im, sd) = (
            self.atlas_srv(AtlasTextureId::GLYPH_CURVES, &dummy),
            self.atlas_srv(AtlasTextureId::COLOR_RAMP, &dummy),
            self.atlas_srv(AtlasTextureId::IMAGES, &dummy),
            self.atlas_srv(AtlasTextureId::SHADER_DATA, &dummy),
        );
        let bd = self
            .blur
            .1
            .as_ref()
            .map_or_else(|| dummy.clone(), |b| b.srv.clone());
        let ga = self
            .glyph_atlas
            .as_ref()
            .map_or_else(|| dummy.clone(), |g| g.srv.clone());
        let quad_srvs = [
            Some(prims_srv.clone()),
            Some(styles_srv.clone()),
            Some(gc.clone()),
            Some(cr.clone()),
            Some(bd.clone()),
            Some(im.clone()),
            Some(records_srv.clone()),
            Some(ga.clone()),
            Some(sd.clone()),
        ];
        let bake_srvs = [
            Some(prims_srv.clone()),
            Some(styles_srv.clone()),
            Some(gc.clone()),
            Some(cr.clone()),
            Some(bd),
            Some(im.clone()),
            Some(records_srv.clone()),
            Some(dummy.clone()),
            Some(sd.clone()),
        ];
        let stroke_cov_srvs = [
            Some(prims_srv),
            Some(styles_srv.clone()),
            Some(gc),
            Some(cr.clone()),
            Some(dummy.clone()),
            Some(im),
            Some(records_srv),
            Some(ga),
            Some(sd),
        ];

        let (pipes, blend_pipes, eff_pipes, mut fx_pool) = (
            core::mem::take(&mut self.frame_pipes),
            core::mem::take(&mut self.frame_blend_pipes),
            core::mem::take(&mut self.frame_effect_pipes),
            core::mem::take(&mut self.fx_pool),
        );
        let mut dfx_opt = if has_fx {
            let pp = post_pipes
                .as_ref()
                .ok_or(FfiError::Backend("missing D3D11 post pipes for fx"))?;
            Some(D3d11Fx {
                device: dev,
                dc: &dc,
                pool: &mut fx_pool,
                rasterizer: &rasterizer,
                sampler: &sampler,
                post_pipes: pp,
                effect_pipes: &eff_pipes,
                styles_srv: &styles_srv,
                ramp_srv: &cr,
                dummy_srv: &dummy,
                fx: *fx,
            })
        } else {
            None
        };
        let cb_ring = st
            .cb_ring
            .as_mut()
            .ok_or(FfiError::Backend("missing D3D11 CB ring"))?;
        let mut exec =
            D3d11FfiExecutor::new(&dc, &pipes, self.cpu_ring.len(), cb_ring, &self.atlases);
        exec.set_context(D3d11Context {
            target_tex: tgt.tex.clone(),
            target_rtv: tgt.rtv.clone(),
            target_srv: tgt.srv.clone(),
            target_extent: viewport,
            rasterizer: rasterizer.clone(),
            sampler: sampler.clone(),
            quad_srvs,
            stroke_cov_srvs,
            blur_rtv: self.blur.1.as_ref().map(|b| b.rtv.clone()),
            blur_extent: self.blur.0,
            stroke_direct,
            stroke_cov,
            ldr,
        });
        exec.set_blend_pipes(&blend_pipes);
        if let (Some((first, count, clear)), Some(bake_pipe), Some(ga_target)) =
            (glyph_bake, glyph_bake_pipe, self.glyph_atlas.as_ref())
        {
            exec.set_glyph_bake(D3d11GlyphBake {
                atlas_rtv: ga_target.rtv.clone(),
                bake_pipe,
                bake_srvs,
                first,
                count,
                clear,
            });
        }
        if let Some(dfx) = dfx_opt.as_mut() {
            exec.set_fx(dfx);
        }
        let stats_res = dispatch_stream(
            &mut exec,
            stream,
            &self.cpu_ring,
            atlas,
            clear_color,
            SurfaceId(0),
        );
        drop(exec);
        (
            self.frame_pipes,
            self.frame_blend_pipes,
            self.frame_effect_pipes,
            self.fx_pool,
        ) = (pipes, blend_pipes, eff_pipes, fx_pool);
        let damage_tiles_len = core::mem::take(&mut self.damage_tiles_len);
        let mut stats = stats_res.inspect_err(|_| self.ages.invalidate())?;

        let (mut dirty_rects_buf, mut dirty_rects_len) = ([D3d11Rect::default(); 16], 0usize);
        if let (
            Some(cfg),
            Some((
                present_tex,
                present_rtv,
                swap_mode,
                swap_is_child,
                swap_first,
                swap_present_idx,
            )),
        ) = (config, present_target)
        {
            let sync = resolve_present_sync(self.vsync, swap_mode, swap_is_child);
            let full_present =
                self.swapchain.is_some() && (!swap_mode.supports_partial_present() || sync == 0);
            if bloom || full_present {
                self.ages.invalidate();
            }
            let frame_rects: Option<&[[u32; 4]]> = if full_present {
                None
            } else if damage.is_some() && damage_tiles_len > 0 {
                Some(&self.damage_tiles[..damage_tiles_len])
            } else {
                damage.as_ref().map(core::slice::from_ref)
            };
            let present_dmg = self.ages.present_rects(
                if self.swapchain.is_some() {
                    swap_present_idx
                } else {
                    0
                },
                frame_rects,
            );
            let area = present_dmg.bbox(viewport);
            let mut copy_tiles_buf = [[0u32; 4]; 16];
            let copy_tiles_n =
                if !bloom && !full_present && (self.swapchain.is_some() || self.post.presented) {
                    let rects = present_dmg.rects();
                    let count = rects.len().min(copy_tiles_buf.len());
                    copy_tiles_buf[..count].copy_from_slice(&rects[..count]);
                    count
                } else {
                    0
                };
            let fallback = [if area[2] > 0 && area[3] > 0 {
                area
            } else {
                [0, 0, viewport[0], viewport[1]]
            }];
            let rects: &[[u32; 4]] = if copy_tiles_n > 0 {
                &copy_tiles_buf[..copy_tiles_n]
            } else {
                &fallback
            };
            if self.swapchain.is_some() && sync != 0 {
                dirty_rects_len = build_present_dirty_rects(
                    swap_mode,
                    swap_first,
                    rects,
                    viewport,
                    &mut dirty_rects_buf,
                );
            }
            if ldr {
                // SAFETY: unbinds SRVs/RTVs before `CopySubresourceRegion` between typeless-compatible RGBA8 formats.
                unsafe {
                    dc.PSSetShaderResources(0, Some(&NONE_SRVS_9));
                    dc.OMSetRenderTargets(Some(&NONE_RTV_1), None);
                    for &[ax, ay, aw, ah] in rects {
                        let (w, h) = (
                            aw.min(viewport[0].saturating_sub(ax)),
                            ah.min(viewport[1].saturating_sub(ay)),
                        );
                        if w > 0 && h > 0 {
                            let bx = D3D11_BOX {
                                left: ax,
                                top: ay,
                                front: 0,
                                right: ax + w,
                                bottom: ay + h,
                                back: 1,
                            };
                            dc.CopySubresourceRegion(
                                &present_tex,
                                0,
                                ax,
                                ay,
                                0,
                                &tgt.tex,
                                0,
                                Some(&bx),
                            );
                        }
                    }
                }
            } else {
                let transparent = self.is_transparent_surface();
                let pp = post_pipes
                    .as_ref()
                    .ok_or(FfiError::Backend("missing D3D11 post pipes"))?;
                self.record_post(
                    &mut st,
                    cfg,
                    bloom,
                    transparent,
                    &tgt.srv,
                    &present_rtv,
                    pp,
                    viewport,
                    rects,
                    &styles_srv,
                    &cr,
                )?;
            }
        }

        // Release `SharedState` mutex BEFORE `Present` to prevent Win32 re-entrant lock deadlocks.
        drop(st);
        let present_res = if skip_swapchain_present {
            self.ages.invalidate();
            Ok(())
        } else if will_present {
            self.present_swapchain(&dirty_rects_buf[..dirty_rects_len])
        } else {
            self.present.on_no_present_needed();
            Ok(())
        };
        self.records_used = self.records_used.max(max_records);
        (self.frames, self.fresh_target, self.direct) = (self.frames + 1, false, ldr);
        present_res?;
        self.shared.drain_debug_messages()?;
        stats.present_outcome = self.present.last_outcome();
        Ok(stats)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_post(
        &self,
        st: &mut SharedState,
        cfg: PresentConfig,
        bloom: bool,
        transparent: bool,
        tgt_srv: &ID3D11ShaderResourceView,
        out_rtv: &ID3D11RenderTargetView,
        post_pipes: &[D3d11Pipe<ID3D11DeviceContext>; 3],
        ext: [u32; 2],
        rects: &[[u32; 4]],
        styles_srv: &ID3D11ShaderResourceView,
        ramp_srv: &ID3D11ShaderResourceView,
    ) -> Result<(), FfiError> {
        let dummy = st.dummy_srv()?.clone();
        let mut bloom_srv = dummy.clone();
        if bloom {
            let (mut dims, mut w, mut h) = ([[0u32; 2]; 3], ext[0], ext[1]);
            for d in &mut dims {
                w = (w / 2).max(1);
                h = (h / 2).max(1);
                *d = [w, h];
            }
            let mut src_srv = tgt_srv.clone();
            for (i, &d) in dims.iter().enumerate() {
                let dst = self.post.bloom[i]
                    .as_ref()
                    .ok_or(FfiError::Backend("missing D3D11 bloom target"))?;
                self.post_draw_rects(
                    st,
                    &dst.rtv,
                    d,
                    &[[0, 0, d[0], d[1]]],
                    &post_pipes[0],
                    [
                        Some(src_srv),
                        Some(dummy.clone()),
                        Some(styles_srv.clone()),
                        Some(ramp_srv.clone()),
                    ],
                    [
                        1.0 / d[0] as f32,
                        1.0 / d[1] as f32,
                        if i == 0 { 0.0 } else { 1.0 },
                        cfg.bloom_threshold,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                    ],
                )?;
                src_srv = dst.srv.clone();
            }
            for i in (0..2).rev() {
                let d = dims[i];
                let dst = self.post.bloom[i]
                    .as_ref()
                    .ok_or(FfiError::Backend("missing D3D11 bloom target"))?;
                let prev = self.post.bloom[i + 1]
                    .as_ref()
                    .ok_or(FfiError::Backend("missing D3D11 bloom mip"))?;
                self.post_draw_rects(
                    st,
                    &dst.rtv,
                    d,
                    &[[0, 0, d[0], d[1]]],
                    &post_pipes[1],
                    [
                        Some(prev.srv.clone()),
                        Some(dummy.clone()),
                        Some(styles_srv.clone()),
                        Some(ramp_srv.clone()),
                    ],
                    [
                        1.0 / d[0] as f32,
                        1.0 / d[1] as f32,
                        2.0,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                    ],
                )?;
            }
            if let Some(b0) = self.post.bloom[0].as_ref() {
                bloom_srv = b0.srv.clone();
            }
        }
        let uv = present_uv_scale(ext, self.target_cap, ext);
        let push = [
            uv[0],
            uv[1],
            3.0,
            if transparent { 1.0 } else { 0.0 },
            if bloom { cfg.bloom_intensity } else { 0.0 },
            cfg.exposure,
            if cfg.dither { 1.0 / 255.0 } else { 0.0 },
            0.0,
        ];
        self.post_draw_rects(
            st,
            out_rtv,
            ext,
            rects,
            &post_pipes[0],
            [
                Some(tgt_srv.clone()),
                Some(bloom_srv),
                Some(styles_srv.clone()),
                Some(ramp_srv.clone()),
            ],
            push,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn post_draw_rects(
        &self,
        st: &mut SharedState,
        rtv: &ID3D11RenderTargetView,
        [w, h]: [u32; 2],
        rects: &[[u32; 4]],
        pipe: &D3d11Pipe<ID3D11DeviceContext>,
        srvs: [Option<ID3D11ShaderResourceView>; 4],
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let dc = st.dc()?.clone();
        let rasterizer = st.rasterizer()?.clone();
        let sampler = st.sampler()?.clone();
        let vp = [D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: w as f32,
            Height: h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }];
        let rtvs = [Some(rtv.clone())];
        let samps = [Some(sampler)];
        // SAFETY: unbind SRVs -> bind RTV -> upload CB -> bind SRVs -> draw -> unbind SRVs & RTV.
        unsafe {
            dc.PSSetShaderResources(0, Some(&NONE_SRVS_4));
            dc.OMSetRenderTargets(Some(&rtvs), None);
            dc.RSSetState(&rasterizer);
            dc.RSSetViewports(Some(&vp));
        }
        st.cb_ring
            .as_mut()
            .ok_or(FfiError::Backend("missing D3D11 CB ring"))?
            .upload_and_bind(&dc, push.map(f32::to_bits))?;
        // SAFETY: all COM objects are live; unbinds SRVs & RTVs after draw.
        unsafe {
            dc.PSSetSamplers(0, Some(&samps));
            dc.PSSetShaderResources(0, Some(&srvs));
            dc.VSSetShader(&pipe.vs, None);
            dc.PSSetShader(&pipe.ps, None);
            dc.OMSetBlendState(&pipe.blend, Some(&[0.0; 4]), u32::MAX);
            dc.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            for &[sx, sy, sw, sh] in rects {
                let (rw, rh) = (sw.min(w.saturating_sub(sx)), sh.min(h.saturating_sub(sy)));
                if rw > 0 && rh > 0 {
                    let r = [RECT {
                        left: sx as i32,
                        top: sy as i32,
                        right: (sx + rw) as i32,
                        bottom: (sy + rh) as i32,
                    }];
                    dc.RSSetScissorRects(Some(&r));
                    dc.DrawInstanced(3, 1, 0, 0);
                }
            }
            dc.PSSetShaderResources(0, Some(&NONE_SRVS_4));
            dc.OMSetRenderTargets(Some(&NONE_RTV_1), None);
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Result<(), FfiError> {
        if let Ok(st) = self.shared.state.lock()
            && let Ok(dc) = st.dc()
        {
            // SAFETY: `dc` is live under lock.
            unsafe { dc.Flush() };
        }
        if self.is_device_lost() {
            return Err(FfiError::Backend("D3D11 device removed"));
        }
        self.shared.drain_debug_messages()
    }

    fn read_tex(
        &mut self,
        src_tex: &ID3D11Texture2D,
        [w, h]: [u32; 2],
        fmt: DXGI_FORMAT,
        bpp: usize,
    ) -> Result<Vec<u8>, FfiError> {
        let staging = create_tex2d(
            self.shared.device(),
            w,
            h,
            fmt,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;
        let st = self
            .shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        let dc = st.dc()?;
        let bx = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: w,
            bottom: h,
            back: 1,
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` is CPU-readable texture matching `src_tex`; copies `[0..w, 0..h]`.
        unsafe {
            dc.CopySubresourceRegion(&staging, 0, 0, 0, 0, src_tex, 0, Some(&bx));
            dc.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| hr_err("ID3D11DeviceContext::Map(staging)", e))?;
        }
        if mapped.pData.is_null() {
            // SAFETY: `Map` succeeded; unmap before returning error.
            unsafe { dc.Unmap(&staging, 0) };
            return Err(FfiError::Backend(
                "ID3D11DeviceContext::Map(staging) returned null",
            ));
        }
        let (row, pitch) = ((w as usize) * bpp, mapped.RowPitch as usize);
        let mut out = Vec::with_capacity(row * (h as usize));
        for y in 0..(h as usize) {
            // SAFETY: `mapped.pData` maps `h` rows spaced by `pitch` bytes.
            out.extend_from_slice(unsafe {
                core::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y * pitch), row)
            });
        }
        // SAFETY: unmaps `staging` before RAII drops it.
        unsafe { dc.Unmap(&staging, 0) };
        Ok(out)
    }

    pub fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
        let (_, fmt, tgt) = self
            .target
            .as_ref()
            .ok_or(FfiError::Backend("no D3D11 render target"))?;
        if *fmt != DXGI_FORMAT_R16G16B16A16_FLOAT {
            return Err(FfiError::Backend("D3D11 target is not RGBA16F"));
        }
        let tex = tgt.tex.clone();
        let raw = self.read_tex(&tex, viewport, *fmt, 8)?;
        Ok(raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|px| {
                [
                    f16_to_f32(u16::from_le_bytes([px[0], px[1]])),
                    f16_to_f32(u16::from_le_bytes([px[2], px[3]])),
                    f16_to_f32(u16::from_le_bytes([px[4], px[5]])),
                    f16_to_f32(u16::from_le_bytes([px[6], px[7]])),
                ]
            })
            .collect())
    }

    pub fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
        let Some(out) = self.post.output.as_ref().filter(|_| self.post.presented) else {
            return Err(FfiError::Backend("no D3D11 offscreen present output"));
        };
        let tex = out.tex.clone();
        self.read_tex(&tex, self.post.extent, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 4)
    }
}

impl morf_hal_core::GpuDevice for D3d11Device {
    fn tier_label(&self) -> &'static str {
        Self::tier_label(self)
    }

    fn adapter_name(&self) -> &str {
        Self::adapter_name(self)
    }

    fn adapter_driver_version(&self) -> &str {
        Self::adapter_driver_version(self)
    }

    fn adapter_memory_mb(&self) -> (u64, u64) {
        Self::adapter_memory_mb(self)
    }

    fn local_budget_remaining(&self) -> Option<u64> {
        Self::local_budget_remaining(self)
    }

    fn adapter_pci_ids(&self) -> (u32, u32) {
        Self::adapter_pci_ids(self)
    }

    fn swapchain_mode_name(&self) -> &'static str {
        Self::swapchain_mode_name(self)
    }

    fn last_gpu_ns(&self) -> Option<u64> {
        Self::last_gpu_ns(self)
    }

    fn direct(&self) -> bool {
        Self::direct(self)
    }

    fn is_device_lost(&self) -> bool {
        Self::is_device_lost(self)
    }

    fn limits(&self) -> morf_hal_core::GpuLimits {
        morf_hal_core::GpuLimits {
            max_texture_dim_2d: D3D11_MAX_TEXTURE_DIM_2D,
        }
    }

    fn invalidate_swapchain(&mut self) {
        Self::invalidate_swapchain(self);
    }

    fn shrink_caches_for_oom(&mut self) {
        Self::shrink_caches_for_oom(self);
    }

    fn set_present_config(&mut self, config: Option<PresentConfig>) {
        Self::set_present_config(self, config);
    }

    fn attach_surface_with_alpha(
        &mut self,
        surface: NativeSurface,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(), FfiError> {
        Self::attach_surface_with_alpha(self, surface, width, height, transparent)
    }

    fn set_surface_transparent(&mut self, transparent: bool) {
        Self::set_surface_transparent(self, transparent);
    }

    fn detach_surface(&mut self) {
        Self::detach_surface(self);
    }

    fn warm_shaders(&mut self, shaders: &[GpuShader<'_>]) -> Result<(), FfiError> {
        let pairs: Vec<(u64, &str)> = shaders
            .iter()
            .filter(|s| !s.hlsl.is_empty())
            .map(|s| (s.id, s.hlsl))
            .collect();
        Self::warm_shaders(self, &pairs)
    }

    fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
        Self::register_atlas(self, desc)
    }

    fn keeps_target(&self, viewport: [u32; 2]) -> bool {
        Self::keeps_target(self, viewport)
    }

    fn switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool {
        Self::switches_target(self, hdr_peak, effects, damage)
    }

    fn set_glyph_bake(&mut self, bake: Option<(u32, u32, bool)>) {
        Self::set_glyph_bake(self, bake);
    }

    fn set_frame_spec(&mut self, has_clip: bool, has_stroke_grad: bool) {
        Self::set_frame_spec(self, has_clip, has_stroke_grad);
    }

    fn set_damage_tiles(&mut self, tiles: &[[u32; 4]]) {
        Self::set_damage_tiles(self, tiles);
    }

    fn has_pending_compute(&self) -> bool {
        Self::has_pending_compute(self)
    }

    fn ring_slot_mut(
        &mut self,
        len: usize,
        slot: usize,
        _atlas_bytes: usize,
    ) -> Result<&mut [u8], FfiError> {
        Self::ring_slot_mut(self, len, slot)
    }

    fn execute_frame(
        &mut self,
        frame: &morf_hal_core::FrameExecDesc<'_, '_>,
    ) -> Result<DispatchStats, FfiError> {
        Self::execute(
            self,
            frame.stream,
            frame.ssbo,
            frame.record_copies,
            frame.atlas,
            frame.clear_color,
            frame.viewport,
            frame.hdr_peak,
            frame.damage,
            frame.shaders,
            frame.fx,
        )
    }

    fn finish(&mut self) -> Result<(), FfiError> {
        Self::finish(self)
    }

    fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
        Self::read_target_linear(self, viewport)
    }

    fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
        Self::read_present_rgba8(self)
    }

    fn compute_capability(&self) -> ComputeCapability {
        Self::compute_capability(self)
    }

    fn register_compute_pipeline(&mut self, desc: ComputePipelineDesc) -> Result<(), FfiError> {
        Self::register_compute_pipeline(self, desc)
    }

    fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
        Self::destroy_compute_pipeline(self, id)
    }

    fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
        Self::create_compute_buffer(self, desc)
    }

    fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
        Self::destroy_compute_buffer(self, id)
    }

    fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        Self::queue_compute_op(self, op)
    }

    fn clear_queued_compute(&mut self) {
        Self::clear_queued_compute(self);
    }

    fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError> {
        Self::execute_compute_ops(self, ops)
    }

    fn compute_buffer_bytes(&self) -> (usize, usize) {
        Self::compute_buffer_bytes(self)
    }

    fn read_compute_buffer(
        &mut self,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>, FfiError> {
        Self::read_compute_buffer(self, id, offset, size)
    }

    fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
        Self::read_atlas_rgba8(self, id)
    }

    #[cfg(feature = "scene3d")]
    fn as_scene3d(&self) -> &dyn morf_hal_core::scene3d::Scene3dExecutor {
        self
    }

    #[cfg(feature = "scene3d")]
    fn as_scene3d_mut(&mut self) -> &mut dyn morf_hal_core::scene3d::Scene3dExecutor {
        self
    }
}

impl Drop for D3d11Device {
    fn drop(&mut self) {
        self.detach_surface();
        self.compute.destroy();
        #[cfg(feature = "scene3d")]
        self.scene3d.destroy();
        self.fx_pool.destroy();
        self.atlas_uavs.clear();
        self.atlases.clear();
        self.target = None;
        self.grown_from = None;
        self.blur = ([0; 2], None);
        self.glyph_atlas = None;
        self.post.output = None;
        self.post.bloom = [None, None, None];
        self.prims_buf = None;
        self.styles_buf = None;
        self.records_buf = None;
        self.frame_pipes.clear();
        self.frame_blend_pipes.clear();
        self.frame_effect_pipes.clear();
        if let Ok(st) = self.shared.state.lock()
            && let Ok(dc) = st.dc()
        {
            // SAFETY: `dc` is live under `SharedState` lock; clear bindings and flush so
            // released per-instance textures/buffers reclaim VRAM immediately.
            unsafe {
                dc.ClearState();
                dc.Flush();
            }
        }
        self.shared.save_cache();
    }
}
