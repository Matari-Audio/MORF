//! Per-editor native Direct3D 11 device (`D3d11Device`) backed by a shared per-DLL `ID3D11Device`.

#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::sync::Arc;

use morf_hal_core::atlas::{AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc};
use morf_hal_core::compute::{
    ComputeBufferDesc, ComputeBufferId, ComputeCapability, ComputeOp, ComputePipelineDesc,
    ComputePipelineId,
};
use morf_hal_core::effects::GpuFrameEffects;
use morf_hal_core::ffi::{
    DispatchStats, FfiError, GpuShader, NativeSurface, PresentAges, PresentConfig, SurfaceId,
    dispatch_stream, f16_to_f32,
};
use morf_hal_core::{AdapterFilter, BlendMode, CommandStream, GpuCommand};

use crate::abi::*;
use crate::cache::*;
use crate::compute::{D3D11_COMPUTE_CAPABILITY, D3d11ComputeState};
use crate::effects::{D3d11Fx, D3d11FxPool};
use crate::executor::{D3d11Context, D3d11FfiExecutor, D3d11GlyphBake, D3d11Pipe};
use crate::shared::{
    SharedD3d11, SharedState, TexRtvSrv, atlas_dxgi, com_fn, com_qi, com_release,
    create_structured_buf, create_tex_rtv, create_tex_rtv_srv, create_tex_srv, create_tex_uav,
    create_tex2d, hr,
};

const HDR_HOLD: u64 = 8;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowLongW(hwnd: *mut c_void, index: i32) -> i32;
}

#[derive(Debug)]
struct D3d11Swapchain {
    hwnd: usize,
    transparent: bool,
    mode: SwapchainMode,
    handle: *mut c_void,
    has_sc1: bool,
    buffer_count: u32,
    backbuf: *mut c_void,
    rtv: *mut c_void,
    dcomp_target: *mut c_void,
    dcomp_visual: *mut c_void,
    extent: [u32; 2],
    first_present: bool,
    present_idx: usize,
}

#[derive(Debug, Default)]
struct D3d11Post {
    extent: [u32; 2],
    cap: [u32; 2],
    bloom: [TexRtvSrv; 3],
    output: TexRtvSrv,
    presented: bool,
}

/// Native Direct3D 11 (FL `11_0`) device instance owned by `GpuPresenter` on Windows.
///
/// Multiple open editor instances of a plugin DLL share one `ID3D11Device`, serialized
/// `ID3D11DeviceContext`, dynamic CB ring, and compiled SM 5.0 shader/DXBC cache.
#[derive(Debug)]
pub struct D3d11Device {
    shared: Arc<SharedD3d11>,
    cpu_ring: Vec<u8>,
    prims_buf: (*mut c_void, *mut c_void, usize),
    styles_buf: (*mut c_void, *mut c_void, usize),
    records_buf: (*mut c_void, *mut c_void, usize),
    records_used: usize,
    atlases: Vec<(*mut c_void, *mut c_void, AtlasTextureDesc)>,
    atlas_uavs: Vec<(AtlasTextureId, *mut c_void)>,
    compute: D3d11ComputeState,
    target: Option<([u32; 2], u32, TexRtvSrv)>,
    target_cap: [u32; 2],
    grown_from: Option<([u32; 2], TexRtvSrv)>,
    fresh_target: bool,
    blur: ([u32; 2], TexRtvSrv),
    glyph_atlas: TexRtvSrv,
    glyph_bake: Option<(u32, u32, bool)>,
    frame_spec: Option<u32>,
    damage_tiles: [[u32; 4]; 16],
    damage_tiles_len: usize,
    fx_pool: D3d11FxPool,
    frame_pipes: Vec<D3d11Pipe>,
    frame_blend_pipes: Vec<(Option<u32>, BlendMode, D3d11Pipe, D3d11Pipe)>,
    frame_effect_pipes: Vec<D3d11Pipe>,
    post: D3d11Post,
    swapchain: Option<D3d11Swapchain>,
    vsync: bool,
    device_lost: bool,
    config: Option<PresentConfig>,
    ages: PresentAges,
    opaque: bool,
    hdr_until: u64,
    frames: u64,
    direct: bool,
}

impl D3d11Device {
    /// Creates (or attaches to the shared per-DLL) Direct3D 11 FL `11_0` device.
    pub fn new(filter: &AdapterFilter) -> Result<Self, FfiError> {
        let shared = SharedD3d11::acquire(filter)?;
        Ok(Self {
            shared,
            cpu_ring: Vec::new(),
            prims_buf: (null_mut(), null_mut(), 0),
            styles_buf: (null_mut(), null_mut(), 0),
            records_buf: (null_mut(), null_mut(), 0),
            records_used: 0,
            atlases: Vec::new(),
            atlas_uavs: Vec::new(),
            compute: D3d11ComputeState::default(),
            target: None,
            target_cap: [0; 2],
            grown_from: None,
            fresh_target: true,
            blur: ([0; 2], TexRtvSrv::default()),
            glyph_atlas: TexRtvSrv::default(),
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
            vsync: false,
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
    pub fn adapter_pci_ids(&self) -> (u32, u32) {
        (
            self.shared.adapter_telemetry.vendor_id,
            self.shared.adapter_telemetry.device_id,
        )
    }
    #[must_use]
    pub fn swapchain_mode_name(&self) -> &'static str {
        self.swapchain.as_ref().map_or("None", |s| s.mode.as_str())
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
    fn ldr_format(&self) -> Option<u32> {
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
    fn frame_format(&self, hdr: bool, changed: bool) -> u32 {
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
            && self.target.is_some_and(|(_, fmt, _)| {
                fmt != self.frame_format(self.needs_hdr(hdr_peak, effects), changed)
            })
    }
    fn check_hr(&mut self, call: &'static str, code: HRESULT) -> Result<(), FfiError> {
        if code >= 0 {
            return Ok(());
        }
        if is_device_lost_hr(code) {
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
        let fmt = atlas_dxgi(desc.format);
        let want_uav = desc.storage && desc.format.supports_storage_image();
        let bind = if want_uav {
            D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_UNORDERED_ACCESS
        } else {
            D3D11_BIND_SHADER_RESOURCE
        };
        let tex = create_tex2d(
            self.shared.device,
            desc.width,
            desc.height,
            fmt,
            D3D11_USAGE_DEFAULT,
            bind,
            0,
        )?;
        let srv = match create_tex_srv(self.shared.device, tex, fmt) {
            Ok(s) => s,
            Err(e) => {
                com_release(tex);
                return Err(e);
            }
        };
        let uav = if want_uav {
            match create_tex_uav(self.shared.device, tex, fmt) {
                Ok(u) => {
                    if let Ok(st) = self.shared.state.lock() {
                        // SAFETY: `st.dc` and `u` are live; clears new storage atlas to zero.
                        unsafe {
                            ((*(*st.dc).lp_vtbl).ClearUnorderedAccessViewFloat)(
                                st.dc, u, &[0.0; 4],
                            );
                        }
                    }
                    Some(u)
                }
                Err(e) => {
                    com_release(srv);
                    com_release(tex);
                    return Err(e);
                }
            }
        } else {
            None
        };
        if let Some(pos) = self.atlases.iter().position(|(_, _, d)| d.id == desc.id) {
            let (old_t, old_s, _) = self.atlases.swap_remove(pos);
            com_release(old_s);
            com_release(old_t);
        }
        if let Some(pos) = self.atlas_uavs.iter().position(|&(id, _)| id == desc.id) {
            let (_, old_u) = self.atlas_uavs.swap_remove(pos);
            com_release(old_u);
        }
        self.atlases.push((tex, srv, desc));
        if let Some(u) = uav {
            self.atlas_uavs.push((desc.id, u));
        }
        Ok(())
    }

    pub fn register_compute_pipeline(&mut self, desc: ComputePipelineDesc) -> Result<(), FfiError> {
        let shared = Arc::clone(&self.shared);
        let mut st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        self.compute.register_pipeline(&mut st, shared.device, desc)
    }

    pub fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
        self.compute.destroy_pipeline(id);
        Ok(())
    }

    pub fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
        self.compute.create_buffer(self.shared.device, desc)
    }

    pub fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
        self.compute.destroy_buffer(id);
        Ok(())
    }

    pub fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        let shared = Arc::clone(&self.shared);
        let mut st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        self.compute.queue_op(&mut st, shared.device, op)
    }

    pub fn clear_queued_compute(&mut self) {
        self.compute.clear_pending();
    }

    pub fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError> {
        if ops.is_empty() {
            return Ok(None);
        }
        let shared = Arc::clone(&self.shared);
        let mut st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        let res =
            self.compute
                .execute_ops(&mut st, shared.device, &self.atlases, &self.atlas_uavs, ops);
        // SAFETY: `st.dc` is live under `SharedState` lock.
        unsafe {
            ((*(*st.dc).lp_vtbl).Flush)(st.dc);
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
            .read_buffer(st.dc, shared.device, id, offset, size)
    }

    pub fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
        let (tex, desc) = self
            .atlases
            .iter()
            .find(|(_, _, d)| d.id == id)
            .map(|&(t, _, d)| (t, d))
            .ok_or(FfiError::UnknownAtlas(id))?;
        if desc.format != AtlasFormat::Rgba8Unorm || !desc.storage {
            return Err(FfiError::AtlasFormatMismatch(id));
        }
        self.read_tex(
            tex,
            [desc.width, desc.height],
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
        )
    }

    pub fn warm_shaders(&mut self, shaders: &[(u64, &str)]) -> Result<(), FfiError> {
        let mut st = self
            .shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        for &(id, hlsl) in shaders {
            if !hlsl.is_empty() {
                let _ = st.custom_ps(self.shared.device, false, id, hlsl)?;
            }
        }
        st.save_cache();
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
        (unsafe { GetWindowLongW(hwnd as *mut c_void, GWL_STYLE) } as u32 & WS_CHILD) != 0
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
        let (created, dcomp) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
            let created =
                self.create_swapchain_locked(&mut st, hwnd, width, height, transparent)?;
            (created, st.dcomp_dev)
        };
        let (mode, handle, has_sc1, buffer_count, dcomp_target, dcomp_visual) = created;
        let (backbuf, rtv) = match self.acquire_swapchain_rtv(handle) {
            Ok(pair) => pair,
            Err(e) => {
                Self::release_dcomp_objects(dcomp, dcomp_target, dcomp_visual);
                com_release(handle);
                return Err(e);
            }
        };
        self.swapchain = Some(D3d11Swapchain {
            hwnd,
            transparent,
            mode,
            handle,
            has_sc1,
            buffer_count,
            backbuf,
            rtv,
            dcomp_target,
            dcomp_visual,
            extent: [width, height],
            first_present: true,
            present_idx: 0,
        });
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
        if sc.transparent == transparent {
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
            let dcomp = self.shared.state.lock().map_or(null_mut(), |s| s.dcomp_dev);
            Self::drop_swapchain(dcomp, sc);
        }
    }

    fn create_swapchain_locked(
        &self,
        st: &mut SharedState,
        hwnd: usize,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<
        (
            SwapchainMode,
            *mut c_void,
            bool,
            u32,
            *mut c_void,
            *mut c_void,
        ),
        FfiError,
    > {
        match select_swapchain_mode(Self::is_child_hwnd(hwnd), transparent) {
            SwapchainMode::Composition => {
                self.create_composition_swapchain_locked(st, hwnd, width, height, transparent)
            }
            SwapchainMode::BitBltDiscard => {
                // Opaque embedded `WS_CHILD` inside DAW hosts (including cross-process hosts like
                // Bitwig/REAPER/FL `ilbridge` and `WS_EX_LAYERED` Delphi VCL wrappers): use hardware
                // BitBlt swapchain directly so DirectComposition invisible-clip bugs cannot hide it.
                self.create_bitblt_swapchain(hwnd, width, height)
            }
            SwapchainMode::FlipSequential => self.create_hwnd_swapchain(hwnd, width, height),
        }
    }

    fn create_composition_swapchain_locked(
        &self,
        st: &mut SharedState,
        hwnd: usize,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<
        (
            SwapchainMode,
            *mut c_void,
            bool,
            u32,
            *mut c_void,
            *mut c_void,
        ),
        FfiError,
    > {
        if self.shared.factory2.is_null() {
            return Err(FfiError::Backend(
                "DirectComposition requires IDXGIFactory2",
            ));
        }
        let dcomp_dev = st.ensure_dcomp_device(self.shared.device)?;
        let alpha_mode = if transparent {
            DXGI_ALPHA_MODE_PREMULTIPLIED
        } else {
            DXGI_ALPHA_MODE_IGNORE
        };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Stereo: 0,
            SampleCount: 1,
            SampleQuality: 0,
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: alpha_mode,
            Flags: 0,
        };
        let mut sc1 = null_mut();
        // SAFETY: `IDXGIFactory2::CreateSwapChainForComposition` = slot 24 on live `factory2`.
        hr("CreateSwapChainForComposition", unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const DXGI_SWAP_CHAIN_DESC1,
                    *mut c_void,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(self.shared.factory2, SLOT_FACTORY2_CREATE_SC_COMP)(
                self.shared.factory2,
                self.shared.device,
                &desc,
                null_mut(),
                &mut sc1,
            )
        })?;
        let (mut target, mut visual) = (null_mut(), null_mut());
        // SAFETY: `IDCompositionDevice` slots 6/7/3, `IDCompositionVisual::SetContent` = slot 15, `IDCompositionTarget::SetRoot` = slot 3.
        let bind_res = hr("IDCompositionDevice::CreateTargetForHwnd", unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    i32,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(dcomp_dev, SLOT_DCOMP_DEV_CREATE_TARGET)(
                dcomp_dev,
                hwnd as *mut c_void,
                1,
                &mut target,
            )
        })
        .and_then(|()| {
            hr("IDCompositionDevice::CreateVisual", unsafe {
                com_fn::<unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT>(
                    dcomp_dev,
                    SLOT_DCOMP_DEV_CREATE_VISUAL,
                )(dcomp_dev, &mut visual)
            })
        })
        .and_then(|()| {
            hr("IDCompositionVisual::SetContent", unsafe {
                com_fn::<unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT>(
                    visual,
                    SLOT_DCOMP_VISUAL_SET_CONTENT,
                )(visual, sc1)
            })
        })
        .and_then(|()| {
            hr("IDCompositionTarget::SetRoot", unsafe {
                com_fn::<unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT>(
                    target,
                    SLOT_DCOMP_TARGET_SET_ROOT,
                )(target, visual)
            })
        })
        .and_then(|()| {
            hr("IDCompositionDevice::Commit", unsafe {
                com_fn::<unsafe extern "system" fn(*mut c_void) -> HRESULT>(
                    dcomp_dev,
                    SLOT_DCOMP_DEV_COMMIT,
                )(dcomp_dev)
            })
        });
        if let Err(e) = bind_res {
            Self::release_dcomp_objects(dcomp_dev, target, visual);
            com_release(sc1);
            return Err(e);
        }
        Ok((SwapchainMode::Composition, sc1, true, 2, target, visual))
    }

    fn create_bitblt_swapchain(
        &self,
        hwnd: usize,
        width: u32,
        height: u32,
    ) -> Result<
        (
            SwapchainMode,
            *mut c_void,
            bool,
            u32,
            *mut c_void,
            *mut c_void,
        ),
        FfiError,
    > {
        if !self.shared.factory2.is_null() {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Stereo: 0,
                SampleCount: 1,
                SampleQuality: 0,
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 1,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
                Flags: 0,
            };
            let mut sc1 = null_mut();
            // SAFETY: `IDXGIFactory2::CreateSwapChainForHwnd` = slot 15 (`DXGI_SWAP_EFFECT_DISCARD`, 1 buffer).
            let code = unsafe {
                com_fn::<
                    unsafe extern "system" fn(
                        *mut c_void,
                        *mut c_void,
                        *mut c_void,
                        *const DXGI_SWAP_CHAIN_DESC1,
                        *const c_void,
                        *mut c_void,
                        *mut *mut c_void,
                    ) -> HRESULT,
                >(self.shared.factory2, SLOT_FACTORY2_CREATE_SC_HWND)(
                    self.shared.factory2,
                    self.shared.device,
                    hwnd as *mut c_void,
                    &desc,
                    null(),
                    null_mut(),
                    &mut sc1,
                )
            };
            if code >= 0 && !sc1.is_null() {
                self.disable_alt_enter(hwnd);
                return Ok((
                    SwapchainMode::BitBltDiscard,
                    sc1,
                    true,
                    1,
                    null_mut(),
                    null_mut(),
                ));
            }
        }
        let legacy = DXGI_SWAP_CHAIN_DESC {
            Width: width,
            Height: height,
            RefreshNum: 0,
            RefreshDen: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ScanlineOrdering: 0,
            Scaling: 0,
            SampleCount: 1,
            SampleQuality: 0,
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 1,
            OutputWindow: hwnd as *mut c_void,
            Windowed: 1,
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: 0,
        };
        let mut sc = null_mut();
        // SAFETY: `IDXGIFactory::CreateSwapChain` = slot 10 (legacy BitBlt fallback).
        hr("IDXGIFactory::CreateSwapChain(BitBlt)", unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const DXGI_SWAP_CHAIN_DESC,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(self.shared.factory1, SLOT_FACTORY_CREATE_SC)(
                self.shared.factory1,
                self.shared.device,
                &legacy,
                &mut sc,
            )
        })?;
        self.disable_alt_enter(hwnd);
        let has_sc1 = com_qi(sc, &IID_IDXGISWAPCHAIN1)
            .map(|p| {
                com_release(p);
                true
            })
            .unwrap_or(false);
        Ok((
            SwapchainMode::BitBltDiscard,
            sc,
            has_sc1,
            1,
            null_mut(),
            null_mut(),
        ))
    }

    fn create_hwnd_swapchain(
        &self,
        hwnd: usize,
        width: u32,
        height: u32,
    ) -> Result<
        (
            SwapchainMode,
            *mut c_void,
            bool,
            u32,
            *mut c_void,
            *mut c_void,
        ),
        FfiError,
    > {
        if !self.shared.factory2.is_null() {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Stereo: 0,
                SampleCount: 1,
                SampleQuality: 0,
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
                Flags: 0,
            };
            let mut sc1 = null_mut();
            // SAFETY: `IDXGIFactory2::CreateSwapChainForHwnd` = slot 15 (no `ALLOW_TEARING`).
            let code = unsafe {
                com_fn::<
                    unsafe extern "system" fn(
                        *mut c_void,
                        *mut c_void,
                        *mut c_void,
                        *const DXGI_SWAP_CHAIN_DESC1,
                        *const c_void,
                        *mut c_void,
                        *mut *mut c_void,
                    ) -> HRESULT,
                >(self.shared.factory2, SLOT_FACTORY2_CREATE_SC_HWND)(
                    self.shared.factory2,
                    self.shared.device,
                    hwnd as *mut c_void,
                    &desc,
                    null(),
                    null_mut(),
                    &mut sc1,
                )
            };
            if code >= 0 && !sc1.is_null() {
                self.disable_alt_enter(hwnd);
                return Ok((
                    SwapchainMode::FlipSequential,
                    sc1,
                    true,
                    2,
                    null_mut(),
                    null_mut(),
                ));
            }
        }
        self.create_bitblt_swapchain(hwnd, width, height)
    }

    fn disable_alt_enter(&self, hwnd: usize) {
        // SAFETY: `IDXGIFactory::MakeWindowAssociation` = slot 8 on live `factory1`.
        unsafe {
            let _ = com_fn::<unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HRESULT>(
                self.shared.factory1,
                SLOT_FACTORY_MWA,
            )(
                self.shared.factory1,
                hwnd as *mut c_void,
                DXGI_MWA_NO_ALT_ENTER,
            );
        }
    }

    fn acquire_swapchain_rtv(
        &self,
        sc: *mut c_void,
    ) -> Result<(*mut c_void, *mut c_void), FfiError> {
        let mut backbuf = null_mut();
        // SAFETY: `IDXGISwapChain::GetBuffer` = slot 9; backbuffer 0 in D3D11.
        hr("IDXGISwapChain::GetBuffer(0)", unsafe {
            com_fn::<
                unsafe extern "system" fn(
                    *mut c_void,
                    u32,
                    *const Guid,
                    *mut *mut c_void,
                ) -> HRESULT,
            >(sc, SLOT_SC_GET_BUFFER)(sc, 0, &IID_ID3D11TEXTURE2D, &mut backbuf)
        })?;
        let rtv = match create_tex_rtv(self.shared.device, backbuf, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB)
        {
            Ok(r) => r,
            Err(e) => {
                com_release(backbuf);
                return Err(e);
            }
        };
        Ok((backbuf, rtv))
    }

    fn release_dcomp_objects(dcomp_dev: *mut c_void, target: *mut c_void, visual: *mut c_void) {
        if !target.is_null() {
            // SAFETY: clear DirectComposition root and commit before releasing COM handles.
            unsafe {
                let _ = com_fn::<unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT>(
                    target,
                    SLOT_DCOMP_TARGET_SET_ROOT,
                )(target, null_mut());
                if !dcomp_dev.is_null() {
                    let _ = com_fn::<unsafe extern "system" fn(*mut c_void) -> HRESULT>(
                        dcomp_dev,
                        SLOT_DCOMP_DEV_COMMIT,
                    )(dcomp_dev);
                }
            }
        }
        com_release(visual);
        com_release(target);
    }

    fn drop_swapchain(dcomp_dev: *mut c_void, sc: D3d11Swapchain) {
        com_release(sc.rtv);
        com_release(sc.backbuf);
        Self::release_dcomp_objects(dcomp_dev, sc.dcomp_target, sc.dcomp_visual);
        com_release(sc.handle);
    }

    // ---- Buffers & Render Targets ----

    fn ensure_dynamic_buf(
        dev: *mut c_void,
        slot: &mut (*mut c_void, *mut c_void, usize),
        need: usize,
        stride: u32,
    ) -> Result<(), FfiError> {
        let req = need.max(stride as usize * 16);
        if req <= slot.2 && !slot.0.is_null() {
            return Ok(());
        }
        let cap = req.next_power_of_two().max(4096);
        let (buf, srv) = create_structured_buf(
            dev,
            u32::try_from(cap).map_err(|_| FfiError::Backend("D3D11 buffer too large"))?,
            stride,
            true,
        )?;
        com_release(slot.1);
        com_release(slot.0);
        *slot = (buf, srv, cap);
        Ok(())
    }

    fn upload_dynamic_buf(dc: Dc, buf: *mut c_void, bytes: &[u8]) -> Result<(), FfiError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: null_mut(),
            RowPitch: 0,
            DepthPitch: 0,
        };
        // SAFETY: `dc` and `buf` are live dynamic structured buffers; `bytes.len() <= capacity`.
        unsafe {
            let v = &*(*dc).lp_vtbl;
            let code = (v.Map)(dc, buf, 0, D3D11_MAP_WRITE_DISCARD, 0, &mut mapped);
            if code < 0 || mapped.pData.is_null() {
                return hr("ID3D11DeviceContext::Map(dynamic_buf)", code);
            }
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.pData.cast::<u8>(), bytes.len());
            (v.Unmap)(dc, buf, 0);
        }
        Ok(())
    }

    fn ensure_records(&mut self, dc: Dc, needed: usize) -> Result<(), FfiError> {
        let need = needed.max(256);
        if need <= self.records_buf.2 && !self.records_buf.0.is_null() {
            return Ok(());
        }
        let cap = need.max(64 * 1024).next_power_of_two();
        let (buf, srv) = create_structured_buf(
            self.shared.device,
            u32::try_from(cap).map_err(|_| FfiError::Backend("D3D11 records too large"))?,
            16,
            false,
        )?;
        let (old_buf, old_srv, _) = self.records_buf;
        if !old_buf.is_null() && self.records_used > 0 {
            let bx = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: self.records_used as u32,
                bottom: 1,
                back: 1,
            };
            // SAFETY: preserves cached records on GPU timeline before releasing `old_buf`.
            unsafe {
                ((*(*dc).lp_vtbl).CopySubresourceRegion)(dc, buf, 0, 0, 0, 0, old_buf, 0, &bx);
            }
        }
        com_release(old_srv);
        com_release(old_buf);
        self.records_buf = (buf, srv, cap);
        Ok(())
    }

    fn ensure_target(
        &mut self,
        extent: [u32; 2],
        format: u32,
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
        let t = create_tex_rtv_srv(self.shared.device, cap[0], cap[1], format)?;
        match self.target.replace((extent, format, t)) {
            Some((pe, pf, mut old)) if pf == format => {
                if self.fresh_target && self.grown_from.is_some() {
                    old.release();
                } else if let Some((_, mut stale)) = self.grown_from.replace((pe, old)) {
                    stale.release();
                }
            }
            Some((_, _, mut old)) => {
                if let Some((_, mut stale)) = self.grown_from.take() {
                    stale.release();
                }
                old.release();
            }
            None => {}
        }
        (self.target_cap, self.fresh_target) = (cap, true);
        Ok(())
    }

    fn ensure_blur(&mut self, need: [u32; 2]) -> Result<(), FfiError> {
        if self.blur.0[0] >= need[0] && self.blur.0[1] >= need[1] && !self.blur.1.tex.is_null() {
            return Ok(());
        }
        let [w, h] = [
            need[0].max(64).next_multiple_of(64),
            need[1].max(64).next_multiple_of(64),
        ];
        let next = create_tex_rtv_srv(self.shared.device, w, h, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
        core::mem::replace(&mut self.blur, ([w, h], next))
            .1
            .release();
        Ok(())
    }

    fn ensure_post(&mut self, extent: [u32; 2], bloom: bool) -> Result<(), FfiError> {
        let ([cw, ch], [vw, vh]) = (self.post.cap.map(u64::from), extent.map(u64::from));
        let fits = !self.post.output.tex.is_null()
            && vw <= cw
            && vh <= ch
            && 4 * vw * vh >= cw * ch
            && (!bloom || self.post.cap == extent);
        if fits && (!bloom || (self.post.extent == extent && !self.post.bloom[0].tex.is_null())) {
            if self.post.extent != extent {
                self.post.extent = extent;
                if self.swapchain.is_none() {
                    self.ages.set_extent(extent);
                }
            }
            return Ok(());
        }
        for b in &mut self.post.bloom {
            b.release();
        }
        if !fits {
            self.post.output.release();
            let cap = if bloom {
                extent
            } else {
                [
                    extent[0].div_ceil(256).max(1) * 256,
                    extent[1].div_ceil(256).max(1) * 256,
                ]
            };
            self.post.output = create_tex_rtv_srv(
                self.shared.device,
                cap[0],
                cap[1],
                DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            )?;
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
                *slot =
                    create_tex_rtv_srv(self.shared.device, w, h, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
            }
        }
        Ok(())
    }

    fn atlas_srv(&self, id: AtlasTextureId, dummy: *mut c_void) -> *mut c_void {
        self.atlases
            .iter()
            .find(|(_, _, d)| d.id == id)
            .map_or(dummy, |&(_, srv, _)| srv)
    }

    // ---- Frame Execution Helpers ----

    fn upload_frame_buffers(
        &mut self,
        dc: Dc,
        ssbo: [(usize, usize); 2],
        record_copies: &[(usize, usize, usize)],
        max_records: usize,
    ) -> Result<(), FfiError> {
        self.ensure_records(dc, max_records)?;
        for (slot, (off, len)) in [(self.prims_buf.0, ssbo[0]), (self.styles_buf.0, ssbo[1])] {
            if len > 0 && off + len <= self.cpu_ring.len() {
                Self::upload_dynamic_buf(dc, slot, &self.cpu_ring[off..off + len])?;
            }
        }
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
            // SAFETY: `records_buf.0` is sized >= `dst_off + len`.
            unsafe {
                ((*(*dc).lp_vtbl).UpdateSubresource)(
                    dc,
                    self.records_buf.0,
                    0,
                    &bx,
                    self.cpu_ring[src_off..].as_ptr().cast(),
                    len as u32,
                    0,
                );
            }
        }
        Ok(())
    }

    fn prepare_frame_pipes(
        &mut self,
        st: &mut SharedState,
        dev: *mut c_void,
        stream: &CommandStream<'_>,
        shaders: &[GpuShader<'_>],
        fx: &GpuFrameEffects<'_>,
        has_clip: bool,
    ) -> Result<(), FfiError> {
        self.frame_pipes.clear();
        self.frame_pipes
            .push(st.quad_pipe(dev, has_clip, BlendMode::SrcOver, false)?);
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
                    st.quad_pipe(dev, has_clip, blend, false)?,
                    if blend == BlendMode::Multiply {
                        st.quad_pipe(dev, has_clip, blend, true)?
                    } else {
                        D3d11Pipe::NULL
                    },
                ),
                Some(s) => {
                    let sh = shaders
                        .get(s as usize)
                        .ok_or(FfiError::Backend("shader slot outside frame shaders"))?;
                    (
                        st.custom_pipe(dev, sh.id, sh.hlsl, blend, false)?,
                        if blend == BlendMode::Multiply {
                            st.custom_pipe(dev, sh.id, sh.hlsl, blend, true)?
                        } else {
                            D3d11Pipe::NULL
                        },
                    )
                }
            };
            self.frame_blend_pipes.push((slot, blend, p1, p2));
        }
        self.frame_effect_pipes.clear();
        for sh in fx.effect_shaders {
            if sh.hlsl.is_empty() {
                return Err(FfiError::Backend(
                    "custom D3D11 effect shader has empty HLSL",
                ));
            }
            self.frame_effect_pipes
                .push(st.effect_pipe(dev, sh.id, sh.hlsl)?);
        }
        Ok(())
    }

    /// Safely resizes an attached swapchain (never retains null backbuffer pointers or leaks COM handles).
    fn prepare_present_target(
        &mut self,
        st: &mut SharedState,
        viewport: [u32; 2],
        bloom: bool,
    ) -> Result<(*mut c_void, *mut c_void, SwapchainMode, bool, usize), FfiError> {
        let dc = st.dc;
        if let Some(mut sc) = self.swapchain.take() {
            if sc.extent != viewport {
                // SAFETY: unbind all RTVs, release swapchain backbuffer/RTV refs, then flush deferred
                // destruction queue before `ResizeBuffers`.
                unsafe {
                    ((*(*dc).lp_vtbl).OMSetRenderTargets)(dc, 0, null(), null_mut());
                }
                com_release(sc.rtv);
                com_release(sc.backbuf);
                (sc.rtv, sc.backbuf) = (null_mut(), null_mut());
                // SAFETY: `dc` is live under `SharedState` lock.
                unsafe {
                    ((*(*dc).lp_vtbl).Flush)(dc);
                }
                // SAFETY: `IDXGISwapChain::ResizeBuffers` = slot 13; all backbuffer refs released and flushed above.
                let code = unsafe {
                    com_fn::<
                        unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> HRESULT,
                    >(sc.handle, SLOT_SC_RESIZE_BUFFERS)(
                        sc.handle,
                        sc.buffer_count,
                        viewport[0],
                        viewport[1],
                        DXGI_FORMAT_R8G8B8A8_UNORM,
                        0,
                    )
                };
                if code < 0 {
                    let (hwnd, transparent) = (sc.hwnd, sc.transparent);
                    Self::drop_swapchain(st.dcomp_dev, sc);
                    if is_device_lost_hr(code) {
                        self.check_hr("IDXGISwapChain::ResizeBuffers", code)?;
                    }
                    // Non-device-lost resize failure: flush released swapchain and recreate on the same HWND.
                    // SAFETY: `dc` is live under `SharedState` lock.
                    unsafe {
                        ((*(*dc).lp_vtbl).Flush)(dc);
                    }
                    let (mode, handle, has_sc1, buffer_count, dcomp_target, dcomp_visual) = self
                        .create_swapchain_locked(st, hwnd, viewport[0], viewport[1], transparent)?;
                    let (backbuf, rtv) = match self.acquire_swapchain_rtv(handle) {
                        Ok(pair) => pair,
                        Err(e) => {
                            Self::release_dcomp_objects(st.dcomp_dev, dcomp_target, dcomp_visual);
                            com_release(handle);
                            return Err(e);
                        }
                    };
                    sc = D3d11Swapchain {
                        hwnd,
                        transparent,
                        mode,
                        handle,
                        has_sc1,
                        buffer_count,
                        backbuf,
                        rtv,
                        dcomp_target,
                        dcomp_visual,
                        extent: viewport,
                        first_present: true,
                        present_idx: 0,
                    };
                    self.ages.reset(
                        if mode.supports_partial_present() {
                            buffer_count as usize
                        } else {
                            1
                        },
                        viewport,
                    );
                } else {
                    match self.acquire_swapchain_rtv(sc.handle) {
                        Ok((bb, rtv)) => {
                            (
                                sc.backbuf,
                                sc.rtv,
                                sc.extent,
                                sc.first_present,
                                sc.present_idx,
                            ) = (bb, rtv, viewport, true, 0);
                            if sc.mode == SwapchainMode::Composition && !st.dcomp_dev.is_null() {
                                // SAFETY: `IDCompositionDevice::Commit` = slot 3 on live `st.dcomp_dev`
                                // updates the composition tree after swapchain buffer resize.
                                let _ = unsafe {
                                    com_fn::<unsafe extern "system" fn(*mut c_void) -> HRESULT>(
                                        st.dcomp_dev,
                                        SLOT_DCOMP_DEV_COMMIT,
                                    )(st.dcomp_dev)
                                };
                            }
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
                            Self::drop_swapchain(st.dcomp_dev, sc);
                            return Err(e);
                        }
                    }
                }
            }
            let out = (
                sc.backbuf,
                sc.rtv,
                sc.mode,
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
            Ok((
                self.post.output.tex,
                self.post.output.rtv,
                SwapchainMode::FlipSequential,
                false,
                0,
            ))
        }
    }

    fn present_swapchain(&mut self, dirty_rects: &[D3D11_RECT]) -> Result<(), FfiError> {
        let Some(sc) = self.swapchain.as_mut() else {
            self.post.presented = true;
            return Ok(());
        };
        let sync = u32::from(self.vsync);
        let code = if sc.has_sc1 && sc.mode.supports_partial_present() {
            // Never pass `DirtyRects` when `SyncInterval == 0` (`!self.vsync`): DWM frame discard
            // under unsynchronized presents can desync `PresentAges` across flip-model buffers.
            let effective_dirty: &[D3D11_RECT] = if sync == 0 { &[] } else { dirty_rects };
            let params = DXGI_PRESENT_PARAMETERS {
                DirtyRectsCount: effective_dirty.len() as u32,
                pDirtyRects: if effective_dirty.is_empty() {
                    null()
                } else {
                    effective_dirty.as_ptr()
                },
                pScrollRect: null(),
                pScrollOffset: null(),
            };
            // SAFETY: `IDXGISwapChain1::Present1` = slot 22 (zero `ALLOW_TEARING`).
            unsafe {
                com_fn::<
                    unsafe extern "system" fn(
                        *mut c_void,
                        u32,
                        u32,
                        *const DXGI_PRESENT_PARAMETERS,
                    ) -> HRESULT,
                >(sc.handle, SLOT_SC1_PRESENT1)(sc.handle, sync, 0, &params)
            }
        } else {
            // SAFETY: `IDXGISwapChain::Present` = slot 8 for `BitBltDiscard` fallback.
            unsafe {
                com_fn::<unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT>(
                    sc.handle,
                    SLOT_SC_PRESENT,
                )(sc.handle, sync, 0)
            }
        };
        if code == DXGI_STATUS_OCCLUDED {
            self.ages.invalidate();
            return Ok(());
        }
        if code == 0 {
            sc.first_present = false;
            sc.present_idx = sc.present_idx.wrapping_add(1);
        }
        self.check_hr("IDXGISwapChain::Present", code)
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
        if has_fx {
            self.fx_pool.reset_frame();
        }

        let (mut has_stroke, mut scratch_need) = (false, None::<[u32; 2]>);
        for c in stream.commands() {
            if let GpuCommand::DrawStroke(s) = c {
                has_stroke = true;
                if s.union {
                    let e = stroke_window_extent(s.window);
                    if e[0] > 0 && e[1] > 0 {
                        scratch_need = Some(match scratch_need {
                            Some(a) => [a[0].max(e[0]), a[1].max(e[1])],
                            None => e,
                        });
                    }
                }
            }
        }
        if let Some(need) = scratch_need {
            self.ensure_blur(need)?;
        }
        let glyph_bake = self.glyph_bake.take();
        if glyph_bake.is_some() && self.glyph_atlas.tex.is_null() {
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            self.glyph_atlas =
                create_tex_rtv_srv(self.shared.device, side, side, DXGI_FORMAT_R16_FLOAT)?;
        }
        let (has_clip, has_stroke_grad) = resolve_frame_spec(self.frame_spec.take());
        Self::ensure_dynamic_buf(self.shared.device, &mut self.prims_buf, ssbo[0].1, 32)?;
        Self::ensure_dynamic_buf(self.shared.device, &mut self.styles_buf, ssbo[1].1, 16)?;
        let max_records = record_copies
            .iter()
            .map(|&(_, d, l)| d + l)
            .max()
            .unwrap_or(0);

        let shared = Arc::clone(&self.shared);
        let mut st = shared
            .state
            .lock()
            .map_err(|_| FfiError::Backend("D3D11 shared state poisoned"))?;
        let dc = st.dc;
        self.compute
            .flush_pending(&mut st, shared.device, &self.atlases, &self.atlas_uavs)?;
        self.upload_frame_buffers(dc, ssbo, record_copies, max_records)?;
        self.prepare_frame_pipes(&mut st, shared.device, stream, shaders, fx, has_clip)?;
        let stroke_direct = if has_stroke {
            st.stroke_pipe(shared.device, has_clip, has_stroke_grad, false)?
        } else {
            D3d11Pipe::NULL
        };
        let stroke_cov = if scratch_need.is_some() {
            st.stroke_pipe(shared.device, false, false, true)?
        } else {
            D3d11Pipe::NULL
        };
        let glyph_bake_pipe = if glyph_bake.is_some() {
            st.quad_pipe(shared.device, false, BlendMode::Opaque, false)?
        } else {
            D3d11Pipe::NULL
        };
        let post_pipes = if bloom || has_fx || (config.is_some() && changed && !ldr) {
            st.post_pipes(shared.device)?
        } else {
            [D3d11Pipe::NULL; 3]
        };

        let (present_tex, present_rtv, swap_mode, swap_first, swap_present_idx) =
            if config.is_some() && changed {
                self.prepare_present_target(&mut st, viewport, bloom)?
            } else {
                (
                    null_mut(),
                    null_mut(),
                    SwapchainMode::FlipSequential,
                    false,
                    0,
                )
            };

        let (_, _, tgt) = self
            .target
            .ok_or(FfiError::Backend("missing D3D11 target"))?;
        if self.fresh_target {
            if let Some(([ow, oh], mut old_t)) = self.grown_from.take() {
                // SAFETY: `tgt.rtv`, `old_t.tex`, and `tgt.tex` are live matching-format targets.
                unsafe {
                    let v = &*(*dc).lp_vtbl;
                    if ow < viewport[0] || oh < viewport[1] {
                        (v.ClearRenderTargetView)(dc, tgt.rtv, &[0.0; 4]);
                    }
                    let bx = D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: ow.min(viewport[0]),
                        bottom: oh.min(viewport[1]),
                        back: 1,
                    };
                    (v.CopySubresourceRegion)(dc, tgt.tex, 0, 0, 0, 0, old_t.tex, 0, &bx);
                }
                old_t.release();
            } else if damage.is_some() || clear_color.is_none() {
                // SAFETY: `tgt.rtv` is live.
                unsafe {
                    ((*(*dc).lp_vtbl).ClearRenderTargetView)(dc, tgt.rtv, &[0.0; 4]);
                }
            }
        }

        let dummy = st.dummy_srv;
        let (gc, cr, im, sd) = (
            self.atlas_srv(AtlasTextureId::GLYPH_CURVES, dummy),
            self.atlas_srv(AtlasTextureId::COLOR_RAMP, dummy),
            self.atlas_srv(AtlasTextureId::IMAGES, dummy),
            self.atlas_srv(AtlasTextureId::SHADER_DATA, dummy),
        );
        let bd = if self.blur.1.srv.is_null() {
            dummy
        } else {
            self.blur.1.srv
        };
        let ga = if self.glyph_atlas.srv.is_null() {
            dummy
        } else {
            self.glyph_atlas.srv
        };
        let quad_srvs = [
            self.prims_buf.1,
            self.styles_buf.1,
            gc,
            cr,
            bd,
            im,
            self.records_buf.1,
            ga,
            sd,
        ];
        let bake_srvs = [
            self.prims_buf.1,
            self.styles_buf.1,
            gc,
            cr,
            bd,
            im,
            self.records_buf.1,
            dummy,
            sd,
        ];
        let stroke_cov_srvs = [
            self.prims_buf.1,
            self.styles_buf.1,
            gc,
            cr,
            dummy,
            im,
            self.records_buf.1,
            ga,
            sd,
        ];

        let (pipes, blend_pipes, eff_pipes, mut fx_pool) = (
            core::mem::take(&mut self.frame_pipes),
            core::mem::take(&mut self.frame_blend_pipes),
            core::mem::take(&mut self.frame_effect_pipes),
            core::mem::take(&mut self.fx_pool),
        );
        // SAFETY: `dc`, `cb_ring`, pipelines, and atlases are live under `st` lock.
        let mut exec = unsafe {
            D3d11FfiExecutor::new(dc, &pipes, self.cpu_ring.len(), st.cb_ring, &self.atlases)
        };
        // SAFETY: `D3d11Context` holds live device objects.
        unsafe {
            exec.set_context(D3d11Context {
                target_tex: tgt.tex,
                target_rtv: tgt.rtv,
                target_srv: tgt.srv,
                target_extent: viewport,
                rasterizer: st.rasterizer,
                sampler: st.sampler,
                quad_srvs,
                stroke_cov_srvs,
                blur_rtv: self.blur.1.rtv,
                stroke_direct,
                stroke_cov,
                ldr,
            });
        }
        exec.set_blend_pipes(&blend_pipes);
        if let Some((first, count, clear)) = glyph_bake {
            // SAFETY: `glyph_atlas.rtv` is live and `bake_srvs` binds `dummy` at t7.
            unsafe {
                exec.set_glyph_bake(D3d11GlyphBake {
                    atlas_rtv: self.glyph_atlas.rtv,
                    bake_pipe: glyph_bake_pipe,
                    bake_srvs,
                    first,
                    count,
                    clear,
                });
            }
        }
        if has_fx {
            exec.set_fx(D3d11Fx {
                device: shared.device,
                dc,
                pool: &mut fx_pool,
                rasterizer: st.rasterizer,
                sampler: st.sampler,
                post_pipes,
                effect_pipes: &eff_pipes,
                styles_srv: self.styles_buf.1,
                ramp_srv: cr,
                dummy_srv: dummy,
                fx: *fx,
            });
        }
        let stats_res = dispatch_stream(
            &mut exec,
            stream,
            &self.cpu_ring,
            atlas,
            clear_color,
            SurfaceId(0),
        );
        st.cb_ring.cursor = exec.cb_cursor();
        drop(exec);
        (
            self.frame_pipes,
            self.frame_blend_pipes,
            self.frame_effect_pipes,
            self.fx_pool,
        ) = (pipes, blend_pipes, eff_pipes, fx_pool);
        let damage_tiles_len = core::mem::take(&mut self.damage_tiles_len);
        let stats = stats_res.inspect_err(|_| self.ages.invalidate())?;

        let (mut dirty_rects_buf, mut dirty_rects_len) = ([D3D11_RECT::default(); 16], 0usize);
        if let Some(cfg) = config
            && !present_tex.is_null()
        {
            let full_present =
                self.swapchain.is_some() && (!swap_mode.supports_partial_present() || !self.vsync);
            if bloom || full_present {
                self.ages.invalidate();
            }
            let area = self.ages.present(
                if self.swapchain.is_some() {
                    swap_present_idx
                } else {
                    0
                },
                if full_present { None } else { damage },
            );
            let mut copy_tiles_buf = [[0u32; 4]; 16];
            // Partial tile copy is safe only on single-buffered offscreen (`post.output`), never on
            // multi-buffered swapchains or first-present backbuffers where `PresentAges` tracks one bbox.
            let copy_tiles_n = if !bloom
                && !full_present
                && damage == Some(area)
                && damage_tiles_len > 0
                && self.swapchain.is_none()
                && self.post.presented
            {
                clamp_damage_tiles(
                    &self.damage_tiles[..damage_tiles_len],
                    viewport,
                    &mut copy_tiles_buf,
                )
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
            if self.swapchain.is_some() && self.vsync {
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
                    let v = &*(*dc).lp_vtbl;
                    (v.PSSetShaderResources)(dc, 0, 9, NULL_SRVS_9.as_ptr());
                    (v.OMSetRenderTargets)(dc, 1, NULL_RTVS_1.as_ptr(), null_mut());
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
                            (v.CopySubresourceRegion)(
                                dc,
                                present_tex,
                                0,
                                ax,
                                ay,
                                0,
                                tgt.tex,
                                0,
                                &bx,
                            );
                        }
                    }
                }
            } else {
                let transparent = self.is_transparent_surface();
                self.record_post(
                    &mut st,
                    cfg,
                    bloom,
                    transparent,
                    tgt.srv,
                    present_rtv,
                    post_pipes,
                    viewport,
                    rects,
                    cr,
                )?;
            }
        }

        drop(st);
        let present_res = if config.is_some() && changed {
            self.present_swapchain(&dirty_rects_buf[..dirty_rects_len])
        } else {
            Ok(())
        };
        self.records_used = self.records_used.max(max_records);
        (self.frames, self.fresh_target, self.direct) = (self.frames + 1, false, ldr);
        present_res?;
        self.shared.drain_debug_messages()?;
        Ok(stats)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_post(
        &self,
        st: &mut SharedState,
        cfg: PresentConfig,
        bloom: bool,
        transparent: bool,
        tgt_srv: *mut c_void,
        out_rtv: *mut c_void,
        post_pipes: [D3d11Pipe; 3],
        ext: [u32; 2],
        rects: &[[u32; 4]],
        ramp_srv: *mut c_void,
    ) -> Result<(), FfiError> {
        let mut bloom_srv = st.dummy_srv;
        if bloom {
            let (mut dims, mut w, mut h) = ([[0u32; 2]; 3], ext[0], ext[1]);
            for d in &mut dims {
                w = (w / 2).max(1);
                h = (h / 2).max(1);
                *d = [w, h];
            }
            let mut src_srv = tgt_srv;
            for (i, &d) in dims.iter().enumerate() {
                self.post_draw_rects(
                    st,
                    self.post.bloom[i].rtv,
                    d,
                    &[[0, 0, d[0], d[1]]],
                    post_pipes[0],
                    [src_srv, st.dummy_srv, self.styles_buf.1, ramp_srv],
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
                src_srv = self.post.bloom[i].srv;
            }
            for i in (0..2).rev() {
                let d = dims[i];
                self.post_draw_rects(
                    st,
                    self.post.bloom[i].rtv,
                    d,
                    &[[0, 0, d[0], d[1]]],
                    post_pipes[1],
                    [
                        self.post.bloom[i + 1].srv,
                        st.dummy_srv,
                        self.styles_buf.1,
                        ramp_srv,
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
            bloom_srv = self.post.bloom[0].srv;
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
            post_pipes[0],
            [tgt_srv, bloom_srv, self.styles_buf.1, ramp_srv],
            push,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn post_draw_rects(
        &self,
        st: &mut SharedState,
        rtv: *mut c_void,
        [w, h]: [u32; 2],
        rects: &[[u32; 4]],
        pipe: D3d11Pipe,
        srvs: [*mut c_void; 4],
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let dc = st.dc;
        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: w as f32,
            Height: h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        // SAFETY: unbind SRVs -> bind RTV -> upload CB -> bind SRVs -> draw -> unbind SRVs & RTV.
        unsafe {
            let v = &*(*dc).lp_vtbl;
            (v.PSSetShaderResources)(dc, 0, 4, NULL_SRVS_4.as_ptr());
            (v.OMSetRenderTargets)(dc, 1, &rtv, null_mut());
            (v.RSSetState)(dc, st.rasterizer);
            (v.RSSetViewports)(dc, 1, &vp);
            st.cb_ring.upload_and_bind(dc, v, push.map(f32::to_bits))?;
            (v.PSSetSamplers)(dc, 0, 1, &st.sampler);
            (v.PSSetShaderResources)(dc, 0, 4, srvs.as_ptr());
            (v.VSSetShader)(dc, pipe.vs, null(), 0);
            (v.PSSetShader)(dc, pipe.ps, null(), 0);
            (v.OMSetBlendState)(dc, pipe.blend, &[0.0; 4], u32::MAX);
            (v.IASetPrimitiveTopology)(dc, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            for &[sx, sy, sw, sh] in rects {
                let (rw, rh) = (sw.min(w.saturating_sub(sx)), sh.min(h.saturating_sub(sy)));
                if rw > 0 && rh > 0 {
                    let r = D3D11_RECT {
                        left: sx as i32,
                        top: sy as i32,
                        right: (sx + rw) as i32,
                        bottom: (sy + rh) as i32,
                    };
                    (v.RSSetScissorRects)(dc, 1, &r);
                    (v.DrawInstanced)(dc, 3, 1, 0, 0);
                }
            }
            (v.PSSetShaderResources)(dc, 0, 4, NULL_SRVS_4.as_ptr());
            (v.OMSetRenderTargets)(dc, 1, NULL_RTVS_1.as_ptr(), null_mut());
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Result<(), FfiError> {
        // SAFETY: `st.dc` is live under lock.
        if let Ok(st) = self.shared.state.lock() {
            unsafe {
                ((*(*st.dc).lp_vtbl).Flush)(st.dc);
            }
        }
        if self.is_device_lost() {
            return Err(FfiError::Backend("D3D11 device removed"));
        }
        self.shared.drain_debug_messages()
    }

    fn read_tex(
        &mut self,
        src_tex: *mut c_void,
        [w, h]: [u32; 2],
        fmt: u32,
        bpp: usize,
    ) -> Result<Vec<u8>, FfiError> {
        let staging = create_tex2d(
            self.shared.device,
            w,
            h,
            fmt,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ,
        )?;
        let st = self.shared.state.lock().map_err(|_| {
            com_release(staging);
            FfiError::Backend("D3D11 shared state poisoned")
        })?;
        let (dc, bx) = (
            st.dc,
            D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            },
        );
        let mut mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: null_mut(),
            RowPitch: 0,
            DepthPitch: 0,
        };
        // SAFETY: `staging` is CPU-readable texture matching `src_tex`; copies `[0..w, 0..h]`.
        let code = unsafe {
            let v = &*(*dc).lp_vtbl;
            (v.CopySubresourceRegion)(dc, staging, 0, 0, 0, 0, src_tex, 0, &bx);
            (v.Map)(dc, staging, 0, D3D11_MAP_READ, 0, &mut mapped)
        };
        if code < 0 || mapped.pData.is_null() {
            com_release(staging);
            return hr("ID3D11DeviceContext::Map(staging)", code).map(|()| Vec::new());
        }
        let (row, pitch) = ((w as usize) * bpp, mapped.RowPitch as usize);
        let mut out = Vec::with_capacity(row * (h as usize));
        for y in 0..(h as usize) {
            // SAFETY: `mapped.pData` maps `h` rows spaced by `pitch` bytes.
            out.extend_from_slice(unsafe {
                core::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y * pitch), row)
            });
        }
        // SAFETY: unmaps `staging` before releasing it.
        unsafe {
            ((*(*dc).lp_vtbl).Unmap)(dc, staging, 0);
        }
        com_release(staging);
        Ok(out)
    }

    pub fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
        let (_, fmt, tgt) = self
            .target
            .ok_or(FfiError::Backend("no D3D11 render target"))?;
        if fmt != DXGI_FORMAT_R16G16B16A16_FLOAT {
            return Err(FfiError::Backend("D3D11 target is not RGBA16F"));
        }
        let raw = self.read_tex(tgt.tex, viewport, fmt, 8)?;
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
        if self.post.output.tex.is_null() || !self.post.presented {
            return Err(FfiError::Backend("no D3D11 offscreen present output"));
        }
        self.read_tex(
            self.post.output.tex,
            self.post.extent,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            4,
        )
    }
}

impl Drop for D3d11Device {
    fn drop(&mut self) {
        self.detach_surface();
        self.compute.destroy();
        self.fx_pool.destroy();
        for (_, u) in self.atlas_uavs.drain(..) {
            com_release(u);
        }
        for (t, s, _) in self.atlases.drain(..) {
            com_release(s);
            com_release(t);
        }
        if let Some((_, _, mut t)) = self.target.take() {
            t.release();
        }
        if let Some((_, mut t)) = self.grown_from.take() {
            t.release();
        }
        self.blur.1.release();
        self.glyph_atlas.release();
        self.post.output.release();
        for b in &mut self.post.bloom {
            b.release();
        }
        for (b, s, _) in [self.prims_buf, self.styles_buf, self.records_buf] {
            com_release(s);
            com_release(b);
        }
        if let Ok(mut st) = self.shared.state.lock() {
            // SAFETY: `st.dc` is live under `SharedState` lock; clear bindings and flush so
            // released per-instance textures/buffers reclaim VRAM immediately.
            unsafe {
                let v = &*(*st.dc).lp_vtbl;
                (v.ClearState)(st.dc);
                (v.Flush)(st.dc);
            }
            st.save_cache();
        }
    }
}
