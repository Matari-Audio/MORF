//! Cross-platform C-ABI Direct3D 11 `FfiExecutor` recording directly into `ID3D11DeviceContext`.

use core::ffi::c_void;
use core::ptr::{null, null_mut};

use morf_hal_core::atlas::{AtlasTextureDesc, AtlasUploadDesc};
#[cfg(target_os = "windows")]
use morf_hal_core::effects::GpuLayer;
use morf_hal_core::ffi::{
    DrawCall, FfiError, FfiExecutor, PipelineId, RenderPassDesc, ScissorRect, SurfaceId,
    validate_pass_dims, validate_scissor_i32, validate_upload,
};
use morf_hal_core::{BackdropBarrier, BlendMode, StrokeDraw};

use crate::abi::{
    CB_RING_LEN, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D11_BOX, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RECT, D3D11_VIEWPORT, Dc, ID3D11DeviceContextVtbl,
    NULL_RTVS_1, NULL_SRVS_9, PUSH_CB_BYTES,
};
#[cfg(target_os = "windows")]
use crate::effects;

/// Bound D3D11 shader + blend state tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct D3d11Pipe { pub vs: *mut c_void, pub ps: *mut c_void, pub blend: *mut c_void }

impl D3d11Pipe {
    pub const NULL: Self = Self { vs: null_mut(), ps: null_mut(), blend: null_mut() };
    #[inline] #[must_use] pub fn is_null(self) -> bool { self.vs.is_null() || self.ps.is_null() }
}

/// Dynamic constant buffer ring (`D3D11_USAGE_DYNAMIC` + `Map(WRITE_DISCARD)` on FL `11_0`).
#[derive(Debug, Clone, Copy)]
pub struct D3d11CbRing { pub bufs: [*mut c_void; CB_RING_LEN], pub cursor: usize }

impl D3d11CbRing {
    /// Uploads 8 `u32` words (32 B) via `Map(WRITE_DISCARD)` and binds `b0` on VS & PS.
    /// # Safety
    /// `dc` must be a live `ID3D11DeviceContext` and every non-null handle in `self.bufs` a dynamic CB.
    pub unsafe fn upload_and_bind(&mut self, dc: Dc, vtbl: &ID3D11DeviceContextVtbl, words: [u32; 8]) -> Result<(), FfiError> {
        let cb = self.bufs[self.cursor % CB_RING_LEN];
        self.cursor = (self.cursor + 1) % CB_RING_LEN;
        if cb.is_null() { return Err(FfiError::Backend("null D3D11 dynamic constant buffer")); }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE { pData: null_mut(), RowPitch: 0, DepthPitch: 0 };
        // SAFETY: caller guarantees `dc` and `cb` are live D3D11 objects; `cb` is a 32 B dynamic CB.
        if unsafe { (vtbl.Map)(dc, cb, 0, D3D11_MAP_WRITE_DISCARD, 0, &mut mapped) } < 0 || mapped.pData.is_null() {
            return Err(FfiError::Backend("ID3D11DeviceContext::Map(CB) failed"));
        }
        // SAFETY: `mapped.pData` points to at least `PUSH_CB_BYTES` (32) writable bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), mapped.pData.cast::<u8>(), PUSH_CB_BYTES as usize);
            (vtbl.Unmap)(dc, cb, 0);
            (vtbl.VSSetConstantBuffers)(dc, 0, 1, &cb);
            (vtbl.PSSetConstantBuffers)(dc, 0, 1, &cb);
        }
        Ok(())
    }
}

/// Live `D3d11Device` context attached to [`D3d11FfiExecutor`].
#[derive(Debug, Clone, Copy)]
pub struct D3d11Context {
    pub target_tex: *mut c_void, pub target_rtv: *mut c_void, pub target_srv: *mut c_void,
    pub target_extent: [u32; 2], pub rasterizer: *mut c_void, pub sampler: *mut c_void,
    pub quad_srvs: [*mut c_void; 9], pub stroke_cov_srvs: [*mut c_void; 9],
    pub blur_rtv: *mut c_void, pub stroke_direct: D3d11Pipe, pub stroke_cov: D3d11Pipe, pub ldr: bool,
}

/// Glyph coverage atlas bake pass descriptor attached to [`D3d11FfiExecutor`].
#[derive(Debug, Clone, Copy)]
pub struct D3d11GlyphBake {
    pub atlas_rtv: *mut c_void, pub bake_pipe: D3d11Pipe, pub bake_srvs: [*mut c_void; 9],
    pub first: u32, pub count: u32, pub clear: bool,
}

#[derive(Debug)]
pub struct D3d11FfiExecutor<'a> {
    dc: Dc,
    pipelines: &'a [D3d11Pipe],
    blend_pipes: &'a [(Option<u32>, BlendMode, D3d11Pipe, D3d11Pipe)],
    ring_capacity: usize,
    atlases: &'a [(*mut c_void, *mut c_void, AtlasTextureDesc)],
    cb_ring: D3d11CbRing,
    ctx: Option<D3d11Context>,
    glyph_bake: Option<D3d11GlyphBake>,
    pass_extent: [u32; 2],
    origin: [u32; 2],
    scissor: D3D11_RECT,
    active_pipe: D3d11Pipe,
    cur_pipe: D3d11Pipe,
    multiply_pass2: D3d11Pipe,
    in_pass: bool,
    bound: bool,
    #[cfg(target_os = "windows")] layers: Vec<(usize, GpuLayer, effects::D3d11SavedTarget)>,
    #[cfg(target_os = "windows")] dfx: Option<effects::D3d11Fx<'a>>,
}

impl<'a> D3d11FfiExecutor<'a> {
    /// # Safety
    /// `dc` must be null (errors on use) or a live `ID3D11DeviceContext`; all COM handles in
    /// `pipelines`, `cb_ring`, and `atlases` must outlive this executor.
    #[must_use]
    pub unsafe fn new(dc: Dc, pipelines: &'a [D3d11Pipe], ring_capacity: usize, cb_ring: D3d11CbRing, atlases: &'a [(*mut c_void, *mut c_void, AtlasTextureDesc)]) -> Self {
        Self {
            dc, pipelines, blend_pipes: &[], ring_capacity, atlases, cb_ring, ctx: None, glyph_bake: None,
            pass_extent: [0; 2], origin: [0; 2], scissor: D3D11_RECT::default(),
            active_pipe: D3d11Pipe::NULL, cur_pipe: D3d11Pipe::NULL, multiply_pass2: D3d11Pipe::NULL,
            in_pass: false, bound: false,
            #[cfg(target_os = "windows")] layers: Vec::new(),
            #[cfg(target_os = "windows")] dfx: None,
        }
    }

    pub fn set_blend_pipes(&mut self, blend_pipes: &'a [(Option<u32>, BlendMode, D3d11Pipe, D3d11Pipe)]) { self.blend_pipes = blend_pipes; }
    #[cfg(target_os = "windows")] pub(crate) fn set_fx(&mut self, dfx: effects::D3d11Fx<'a>) { self.dfx = Some(dfx); }
    /// # Safety
    /// Every COM pointer in `bake` must outlive this executor.
    pub unsafe fn set_glyph_bake(&mut self, bake: D3d11GlyphBake) { self.glyph_bake = Some(bake); }
    /// # Safety
    /// Every COM pointer in `ctx` must outlive this executor.
    pub unsafe fn set_context(&mut self, ctx: D3d11Context) { self.ctx = Some(ctx); }
    #[must_use] pub const fn cb_cursor(&self) -> usize { self.cb_ring.cursor }

    #[inline] fn quad_push(&self, first_instance: u32, ldr: bool) -> [u32; 8] {
        [(self.pass_extent[0] as f32).to_bits(), (self.pass_extent[1] as f32).to_bits(), (self.origin[0] as f32).to_bits(), (self.origin[1] as f32).to_bits(), first_instance, u32::from(ldr), 0, 0]
    }
    #[inline] fn in_root_layer(&self) -> bool {
        #[cfg(target_os = "windows")] { self.layers.is_empty() }
        #[cfg(not(target_os = "windows"))] { true }
    }
    #[inline] fn vtbl(&self) -> Result<*const ID3D11DeviceContextVtbl, FfiError> {
        if self.dc.is_null() { return Err(FfiError::Backend("null ID3D11DeviceContext")); }
        // SAFETY: `self.dc` is non-null and points at a live COM object (constructor contract).
        let p = unsafe { (*self.dc).lp_vtbl };
        if p.is_null() { Err(FfiError::Backend("null D3D11 COM vtable")) } else { Ok(p) }
    }

    /// Hazard-free RTV bind: unbinds PS SRVs first, binds `rtv`, optionally clears, sets viewport & scissor.
    fn bind_rtv(&self, rtv: *mut c_void, ext: [u32; 2], sc: D3D11_RECT, clear: Option<[f32; 4]>) -> Result<(), FfiError> {
        let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: ext[0] as f32, Height: ext[1] as f32, MinDepth: 0.0, MaxDepth: 1.0 };
        let vtbl_ptr = self.vtbl()?;
        // SAFETY: unbinds SRVs before binding `rtv` so D3D11Debug never sees simultaneous SRV/RTV.
        unsafe {
            let v = &*vtbl_ptr;
            (v.PSSetShaderResources)(self.dc, 0, 9, NULL_SRVS_9.as_ptr());
            (v.OMSetRenderTargets)(self.dc, 1, &rtv, null_mut());
            if let Some(c) = clear { (v.ClearRenderTargetView)(self.dc, rtv, &c); }
            (v.RSSetViewports)(self.dc, 1, &vp);
            (v.RSSetScissorRects)(self.dc, 1, &sc);
        }
        Ok(())
    }

    fn bind_pipe_and_srvs(&mut self, pipe: D3d11Pipe, srvs: Option<&[*mut c_void; 9]>, push: [u32; 8]) -> Result<(), FfiError> {
        let vtbl_ptr = self.vtbl()?;
        // SAFETY: `dc`, CB ring, shaders, blend, rasterizer, sampler, and SRVs are live.
        unsafe {
            let v = &*vtbl_ptr;
            self.cb_ring.upload_and_bind(self.dc, v, push)?;
            if let Some(ctx) = self.ctx {
                let tbl = srvs.unwrap_or(&ctx.quad_srvs);
                (v.RSSetState)(self.dc, ctx.rasterizer);
                (v.PSSetSamplers)(self.dc, 0, 1, &ctx.sampler);
                (v.VSSetShaderResources)(self.dc, 0, 2, tbl.as_ptr());
                (v.VSSetShaderResources)(self.dc, 6, 1, tbl.as_ptr().add(6));
                (v.PSSetShaderResources)(self.dc, 0, 9, tbl.as_ptr());
            }
            (v.VSSetShader)(self.dc, pipe.vs, null(), 0);
            (v.PSSetShader)(self.dc, pipe.ps, null(), 0);
            (v.OMSetBlendState)(self.dc, pipe.blend, &[0.0; 4], u32::MAX);
            (v.IASetPrimitiveTopology)(self.dc, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }
        self.cur_pipe = pipe;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn reopen_parent_pass(&mut self, parent: effects::D3d11SavedTarget) -> Result<(), FfiError> {
        if let Some(c) = self.ctx.as_mut() {
            (c.target_tex, c.target_rtv, c.target_srv, c.target_extent) = (parent.tex, parent.rtv, parent.srv, parent.pass_extent);
        }
        (self.pass_extent, self.origin, self.scissor) = (parent.pass_extent, parent.origin, parent.scissor);
        self.bind_rtv(parent.rtv, parent.pass_extent, parent.scissor, None)?;
        let first = *self.pipelines.first().ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
        (self.active_pipe, self.cur_pipe, self.multiply_pass2, self.bound) = (first, D3d11Pipe::NULL, D3d11Pipe::NULL, true);
        let ldr = self.ctx.is_some_and(|c| c.ldr) && self.in_root_layer();
        self.bind_pipe_and_srvs(first, None, self.quad_push(0, ldr))
    }
}

impl FfiExecutor for D3d11FfiExecutor<'_> {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        validate_pass_dims(desc)?;
        if self.in_pass { return Err(FfiError::NestedRenderPass); }
        if let Some(bake) = self.glyph_bake.take() && self.ctx.is_some() {
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            let sc = D3D11_RECT { left: 0, top: 0, right: side as i32, bottom: side as i32 };
            self.bind_rtv(bake.atlas_rtv, [side, side], sc, bake.clear.then_some([0.0; 4]))?;
            let push = [(side as f32).to_bits(), (side as f32).to_bits(), (-1.0f32).to_bits(), 0, bake.first, 0, 0, 0];
            self.bind_pipe_and_srvs(bake.bake_pipe, Some(&bake.bake_srvs), push)?;
            let vtbl_ptr = self.vtbl()?;
            // SAFETY: glyph bake pipeline bound; unbind RTV immediately after draw.
            unsafe {
                let v = &*vtbl_ptr;
                (v.DrawInstanced)(self.dc, 6, bake.count, 0, 0);
                (v.OMSetRenderTargets)(self.dc, 1, NULL_RTVS_1.as_ptr(), null_mut());
            }
        }
        (self.pass_extent, self.origin) = ([desc.width, desc.height], [0; 2]);
        self.scissor = D3D11_RECT { left: 0, top: 0, right: desc.width as i32, bottom: desc.height as i32 };
        if let Some(ctx) = self.ctx { self.bind_rtv(ctx.target_rtv, self.pass_extent, self.scissor, desc.clear_color)?; }
        (self.in_pass, self.bound, self.cur_pipe, self.multiply_pass2) = (true, false, D3d11Pipe::NULL, D3d11Pipe::NULL);
        Ok(())
    }

    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
        let pipe = *self.pipelines.get(pipeline.0 as usize).ok_or(FfiError::UnknownPipeline(pipeline))?;
        (self.active_pipe, self.multiply_pass2, self.bound) = (pipe, D3d11Pipe::NULL, true);
        let ldr = self.ctx.is_some_and(|c| c.ldr) && self.in_root_layer();
        self.bind_pipe_and_srvs(pipe, None, self.quad_push(0, ldr))
    }

    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
        let (left, top, right, bottom) = validate_scissor_i32(rect)?;
        self.scissor = D3D11_RECT { left, top, right, bottom };
        let vtbl_ptr = self.vtbl()?;
        // SAFETY: valid device context; one stack rect.
        unsafe { ((*vtbl_ptr).RSSetScissorRects)(self.dc, 1, &self.scissor) };
        Ok(())
    }

    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
        validate_upload(offset, bytes.len(), self.ring_capacity)?;
        Ok(0)
    }

    fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
        if self.in_pass { return Err(FfiError::UploadInsideRenderPass); }
        let &(tex, _, desc) = self.atlases.iter().find(|(_, _, d)| d.id == up.texture).ok_or(FfiError::UnknownAtlas(up.texture))?;
        up.validate(&desc)?;
        let bx = D3D11_BOX { left: up.rect.x, top: up.rect.y, front: 0, right: up.rect.x + up.rect.width, bottom: up.rect.y + up.rect.height, back: 1 };
        let vtbl_ptr = self.vtbl()?;
        // SAFETY: `up.validate` verified bounds and row stride; `tex` is a live default Texture2D.
        unsafe { ((*vtbl_ptr).UpdateSubresource)(self.dc, tex, 0, &bx, up.bytes.as_ptr().cast(), up.bytes_per_row, 0) };
        Ok(())
    }

    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("DrawInstanced")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let vtbl_ptr = self.vtbl()?;
        if let Some(ctx) = self.ctx {
            let ldr = ctx.ldr && self.in_root_layer();
            let push = self.quad_push(draw.first_instance, ldr);
            if self.cur_pipe != self.active_pipe {
                self.bind_pipe_and_srvs(self.active_pipe, None, push)?;
            } else {
                // SAFETY: `dc` is live; packs `first_instance` into dynamic CB b0 for FL 11_0.
                unsafe { self.cb_ring.upload_and_bind(self.dc, &*vtbl_ptr, push)? };
            }
            if !self.multiply_pass2.is_null() {
                for k in 0..draw.instance_count {
                    let p = self.quad_push(draw.first_instance + k, ldr);
                    // SAFETY: live device context and live active/pass2 blend states.
                    unsafe {
                        let v = &*vtbl_ptr;
                        self.cb_ring.upload_and_bind(self.dc, v, p)?;
                        (v.DrawInstanced)(self.dc, draw.vertex_count, 1, draw.first_vertex, 0);
                        (v.OMSetBlendState)(self.dc, self.multiply_pass2.blend, &[0.0; 4], u32::MAX);
                        (v.DrawInstanced)(self.dc, draw.vertex_count, 1, draw.first_vertex, 0);
                        (v.OMSetBlendState)(self.dc, self.active_pipe.blend, &[0.0; 4], u32::MAX);
                    }
                }
                return Ok(());
            }
            // SAFETY: valid device context.
            unsafe { ((*vtbl_ptr).DrawInstanced)(self.dc, draw.vertex_count, draw.instance_count, draw.first_vertex, 0) };
            return Ok(());
        }
        // SAFETY: valid device context (minimal/mock path).
        unsafe { ((*vtbl_ptr).DrawInstanced)(self.dc, draw.vertex_count, draw.instance_count, draw.first_vertex, draw.first_instance) };
        Ok(())
    }

    fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("DrawStroke")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let ctx = self.ctx.ok_or(FfiError::Backend("D3D11 draw_stroke requires D3d11Device context"))?;
        let [pw, ph] = self.pass_extent;
        let ldr = u32::from(ctx.ldr && self.in_root_layer());
        let vtbl_ptr = self.vtbl()?;
        if !stroke.union {
            self.bind_pipe_and_srvs(ctx.stroke_direct, None, [(pw as f32).to_bits(), (ph as f32).to_bits(), stroke.target, if stroke.batch { 3 } else { 0 }, ldr, 0, 0, 0])?;
            // SAFETY: valid device context with stroke pipeline bound.
            unsafe { ((*vtbl_ptr).DrawInstanced)(self.dc, 6, stroke.segs, 0, 0) };
            return Ok(());
        }
        let [x0, y0, x1, y1] = stroke.window;
        if x0 >= x1 || y0 >= y1 || x1 > pw || y1 > ph || ctx.blur_rtv.is_null() {
            return Err(FfiError::InvalidDimensions { width: x1.saturating_sub(x0), height: y1.saturating_sub(y0) });
        }
        let (ww, wh) = (x1 - x0, y1 - y0);
        self.bind_rtv(ctx.blur_rtv, [ww, wh], D3D11_RECT { left: 0, top: 0, right: ww as i32, bottom: wh as i32 }, Some([0.0; 4]))?;
        self.bind_pipe_and_srvs(ctx.stroke_cov, Some(&ctx.stroke_cov_srvs), [(ww as f32).to_bits(), (wh as f32).to_bits(), stroke.prim, 1, 0, 0, 0, 0])?;
        // SAFETY: draws union coverage then unbinds `blur_rtv` before reading `blur_srv` in composite pass.
        unsafe {
            let v = &*vtbl_ptr;
            (v.DrawInstanced)(self.dc, 6, stroke.segs, 0, 0);
            (v.OMSetRenderTargets)(self.dc, 1, NULL_RTVS_1.as_ptr(), null_mut());
        }
        self.bind_rtv(ctx.target_rtv, [pw, ph], self.scissor, None)?;
        self.bind_pipe_and_srvs(ctx.stroke_direct, None, [(pw as f32).to_bits(), (ph as f32).to_bits(), stroke.prim, 2, ldr, 0, 0, 0])?;
        // SAFETY: valid device context.
        unsafe { ((*vtbl_ptr).DrawInstanced)(self.dc, 6, 1, 0, 0) };
        Ok(())
    }

    fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("BackdropBlur")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let ctx = self.ctx.ok_or(FfiError::Backend("D3D11 backdrop blur requires D3d11Device context"))?;
        #[cfg(target_os = "windows")] {
            let parent = effects::D3d11SavedTarget { tex: ctx.target_tex, rtv: ctx.target_rtv, srv: ctx.target_srv, pass_extent: self.pass_extent, origin: self.origin, scissor: self.scissor };
            let dfx = self.dfx.as_mut().ok_or(FfiError::Backend("backdrop effect without D3d11Fx"))?;
            let bd = *dfx.fx.backdrops.iter().find(|b| b.prim == barrier.prim).ok_or(FfiError::Backend("missing GpuBackdrop for barrier"))?;
            dfx.backdrop_effect(bd, parent, &mut self.cb_ring)?;
            self.reopen_parent_pass(parent)
        }
        #[cfg(not(target_os = "windows"))] { let _ = (barrier, ctx); Err(FfiError::Backend("D3D11 requires Windows")) }
    }

    fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("PushLayer")); }
        let ctx = self.ctx.ok_or(FfiError::Backend("D3D11 PushLayer requires D3d11Device context"))?;
        #[cfg(target_os = "windows")] {
            let parent = effects::D3d11SavedTarget { tex: ctx.target_tex, rtv: ctx.target_rtv, srv: ctx.target_srv, pass_extent: self.pass_extent, origin: self.origin, scissor: self.scissor };
            let dfx = self.dfx.as_mut().ok_or(FfiError::Backend("PushLayer without D3d11Fx"))?;
            let layer = *dfx.fx.layers.get(layer_id as usize).ok_or(FfiError::Backend("layer index out of range"))?;
            let (pool_idx, tex, rtv, srv, extent) = dfx.push_layer(layer)?;
            self.layers.push((pool_idx, layer, parent));
            if let Some(c) = self.ctx.as_mut() { (c.target_tex, c.target_rtv, c.target_srv, c.target_extent) = (tex, rtv, srv, extent); }
            (self.pass_extent, self.origin) = (extent, [layer.rect[0], layer.rect[1]]);
            self.scissor = D3D11_RECT { left: 0, top: 0, right: extent[0] as i32, bottom: extent[1] as i32 };
            self.bind_rtv(rtv, extent, self.scissor, Some([0.0; 4]))?;
            let first = *self.pipelines.first().ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
            (self.active_pipe, self.cur_pipe, self.multiply_pass2, self.bound) = (first, D3d11Pipe::NULL, D3d11Pipe::NULL, true);
            self.bind_pipe_and_srvs(first, None, self.quad_push(0, false))
        }
        #[cfg(not(target_os = "windows"))] { let _ = (layer_id, ctx); Err(FfiError::Backend("D3D11 requires Windows")) }
    }

    fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("PopLayer")); }
        #[cfg(target_os = "windows")] {
            let (pool_idx, layer, parent) = self.layers.pop().ok_or(FfiError::Backend("PopLayer without matching PushLayer"))?;
            let dfx = self.dfx.as_mut().ok_or(FfiError::Backend("PopLayer without D3d11Fx"))?;
            dfx.pop_layer(pool_idx, layer, parent, &mut self.cb_ring)?;
            self.reopen_parent_pass(parent)
        }
        #[cfg(not(target_os = "windows"))] { Err(FfiError::Backend("D3D11 requires Windows")) }
    }

    fn bind_shader(&mut self, slot: Option<u32>, blend: BlendMode) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("BindShader")); }
        let (pipe, pass2) = if let Some(&(_, _, p1, p2)) = self.blend_pipes.iter().find(|e| e.0 == slot && e.1 == blend) {
            (p1, p2)
        } else if blend == BlendMode::SrcOver {
            (*self.pipelines.get(slot.map_or(0usize, |s| s as usize + 1)).ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?, D3d11Pipe::NULL)
        } else {
            return Err(FfiError::Backend("shader/blend pipeline missing"));
        };
        (self.active_pipe, self.multiply_pass2, self.bound) = (pipe, pass2, true);
        let ldr = self.ctx.is_some_and(|c| c.ldr && slot.is_none()) && self.in_root_layer();
        self.bind_pipe_and_srvs(pipe, None, self.quad_push(0, ldr))
    }

    fn end_render_pass(&mut self) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::NoActiveRenderPass); }
        let vtbl_ptr = self.vtbl()?;
        // SAFETY: unbind active RTV cleanly at pass end so post-processing can sample target SRV.
        unsafe { ((*vtbl_ptr).OMSetRenderTargets)(self.dc, 1, NULL_RTVS_1.as_ptr(), null_mut()) };
        (self.in_pass, self.bound) = (false, false);
        Ok(())
    }

    fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> {
        if self.in_pass { Err(FfiError::PresentInsideRenderPass) } else { Ok(()) }
    }

    fn finish(&mut self) -> Result<(), FfiError> {
        if self.in_pass { Err(FfiError::UnclosedRenderPass) } else { Ok(()) }
    }
}
