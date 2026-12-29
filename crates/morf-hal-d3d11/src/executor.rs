//! Cross-platform Direct3D 11 `FfiExecutor` recording through [`D3d11CmdSink`] into
//! `ID3D11DeviceContext` (on Windows) or a safe mock sink (on Linux/unit tests).

use core::fmt::Debug;

use morf_hal_core::atlas::{AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc};
use morf_hal_core::effects::GpuLayer;
use morf_hal_core::ffi::{
    DrawCall, FfiError, FfiExecutor, LayerOrigin, PipelineId, RenderPassDesc, ScissorRect,
    SurfaceId, validate_pass_dims, validate_scissor_i32, validate_stroke_window, validate_upload,
};
use morf_hal_core::{BackdropBarrier, BlendEntry, BlendMode, StrokeDraw};

use crate::abi::{CB_RING_LEN, D3d11Box, D3d11Rect};

/// Typed Direct3D 11 immediate-context command sink implemented by `ID3D11DeviceContext` on Windows
/// and by pure-Rust mock recorders in cross-platform parity tests.
pub trait D3d11CmdSink {
    type Buffer: Clone + Debug;
    type Texture: Clone + Debug;
    type Rtv: Clone + Debug;
    type Srv: Clone + Debug;
    type Vs: Clone + PartialEq + Debug;
    type Ps: Clone + PartialEq + Debug;
    type Blend: Clone + PartialEq + Debug;
    type Rasterizer: Clone + Debug;
    type Sampler: Clone + Debug;

    fn upload_and_bind_cb(&self, cb: &Self::Buffer, words: [u32; 8]) -> Result<(), FfiError>;
    fn unbind_ps_srvs(&self, count: usize);
    fn set_render_target(&self, rtv: Option<&Self::Rtv>);
    fn clear_render_target(&self, rtv: &Self::Rtv, color: [f32; 4]);
    fn set_viewport(&self, width: f32, height: f32);
    fn set_scissor(&self, rect: D3d11Rect);
    fn set_rasterizer_and_sampler(&self, rasterizer: &Self::Rasterizer, sampler: &Self::Sampler);
    fn set_quad_srvs(&self, srvs: &[Option<Self::Srv>; 9]);
    fn set_shaders_and_blend(&self, vs: &Self::Vs, ps: &Self::Ps, blend: &Self::Blend);
    fn set_blend(&self, blend: &Self::Blend);
    fn draw_instanced(
        &self,
        vertex_count: u32,
        instance_count: u32,
        start_vertex: u32,
        start_instance: u32,
    );
    fn update_texture_subresource(
        &self,
        dst: &Self::Texture,
        bx: D3d11Box,
        bytes: &[u8],
        row_pitch: u32,
    ) -> Result<(), FfiError>;
}

#[cfg(target_os = "windows")]
impl D3d11CmdSink for windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext {
    type Buffer = windows::Win32::Graphics::Direct3D11::ID3D11Buffer;
    type Texture = windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
    type Rtv = windows::Win32::Graphics::Direct3D11::ID3D11RenderTargetView;
    type Srv = windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView;
    type Vs = windows::Win32::Graphics::Direct3D11::ID3D11VertexShader;
    type Ps = windows::Win32::Graphics::Direct3D11::ID3D11PixelShader;
    type Blend = windows::Win32::Graphics::Direct3D11::ID3D11BlendState;
    type Rasterizer = windows::Win32::Graphics::Direct3D11::ID3D11RasterizerState;
    type Sampler = windows::Win32::Graphics::Direct3D11::ID3D11SamplerState;

    fn upload_and_bind_cb(&self, cb: &Self::Buffer, words: [u32; 8]) -> Result<(), FfiError> {
        // SAFETY: words is a contiguous array of initialized u32 values.
        let bytes =
            unsafe { core::slice::from_raw_parts(words.as_ptr().cast(), size_of_val(&words)) };
        crate::shared::write_dynamic(self, cb, bytes)?;
        // SAFETY: the guard released the mapping before binding.
        unsafe {
            let cbs = [Some(cb.clone())];
            self.VSSetConstantBuffers(0, Some(&cbs));
            self.PSSetConstantBuffers(0, Some(&cbs));
        }
        Ok(())
    }

    fn unbind_ps_srvs(&self, count: usize) {
        const NONE_SRVS_9: [Option<
            windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView,
        >; 9] = [const { None }; 9];
        let n = count.min(NONE_SRVS_9.len());
        // SAFETY: `self` is a live `ID3D11DeviceContext`; unbinds `n` PS SRV slots.
        unsafe { self.PSSetShaderResources(0, Some(&NONE_SRVS_9[..n])) };
    }

    fn set_render_target(&self, rtv: Option<&Self::Rtv>) {
        let rtvs = [rtv.cloned()];
        // SAFETY: `self` is a live `ID3D11DeviceContext`; binds or unbinds RTV slot 0.
        unsafe { self.OMSetRenderTargets(Some(&rtvs), None) };
    }

    fn clear_render_target(&self, rtv: &Self::Rtv, color: [f32; 4]) {
        // SAFETY: `self` and `rtv` are live D3D11 COM objects.
        unsafe { self.ClearRenderTargetView(rtv, &color) };
    }

    fn set_viewport(&self, width: f32, height: f32) {
        let vp = [windows::Win32::Graphics::Direct3D11::D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width,
            Height: height,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }];
        // SAFETY: `self` is a live `ID3D11DeviceContext`.
        unsafe { self.RSSetViewports(Some(&vp)) };
    }

    fn set_scissor(&self, rect: D3d11Rect) {
        let r = [windows::Win32::Foundation::RECT {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }];
        // SAFETY: `self` is a live `ID3D11DeviceContext`.
        unsafe { self.RSSetScissorRects(Some(&r)) };
    }

    fn set_rasterizer_and_sampler(&self, rasterizer: &Self::Rasterizer, sampler: &Self::Sampler) {
        let samps = [Some(sampler.clone())];
        // SAFETY: `self`, `rasterizer`, and `sampler` are live D3D11 COM objects.
        unsafe {
            self.RSSetState(rasterizer);
            self.PSSetSamplers(0, Some(&samps));
        }
    }

    fn set_quad_srvs(&self, srvs: &[Option<Self::Srv>; 9]) {
        // SAFETY: `self` and all SRVs in `srvs` are live D3D11 COM objects.
        unsafe {
            self.VSSetShaderResources(0, Some(&srvs[..2]));
            self.VSSetShaderResources(6, Some(&srvs[6..7]));
            self.PSSetShaderResources(0, Some(&srvs[..9]));
        }
    }

    fn set_shaders_and_blend(&self, vs: &Self::Vs, ps: &Self::Ps, blend: &Self::Blend) {
        // SAFETY: `self`, `vs`, `ps`, and `blend` are live D3D11 COM objects.
        unsafe {
            self.VSSetShader(vs, None);
            self.PSSetShader(ps, None);
            self.OMSetBlendState(blend, Some(&[0.0; 4]), u32::MAX);
            self.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
        }
    }

    fn set_blend(&self, blend: &Self::Blend) {
        // SAFETY: `self` and `blend` are live D3D11 COM objects.
        unsafe { self.OMSetBlendState(blend, Some(&[0.0; 4]), u32::MAX) };
    }

    fn draw_instanced(
        &self,
        vertex_count: u32,
        instance_count: u32,
        start_vertex: u32,
        start_instance: u32,
    ) {
        // SAFETY: `self` is a live `ID3D11DeviceContext` with a bound pipeline.
        unsafe { self.DrawInstanced(vertex_count, instance_count, start_vertex, start_instance) };
    }

    fn update_texture_subresource(
        &self,
        dst: &Self::Texture,
        bx: D3d11Box,
        bytes: &[u8],
        row_pitch: u32,
    ) -> Result<(), FfiError> {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let mut desc = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
        // SAFETY: query the actual destination, independent of caller-provided atlas metadata.
        unsafe {
            dst.GetDesc(&mut desc);
        }
        let bpp = match desc.Format {
            DXGI_FORMAT_R8_UNORM => 1,
            DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R32_FLOAT => 4,
            DXGI_FORMAT_R16G16B16A16_FLOAT => 8,
            DXGI_FORMAT_R32G32B32A32_FLOAT => 16,
            _ => return Err(FfiError::Backend("unsupported D3D11 atlas format")),
        };
        let row = u64::from(bx.right.saturating_sub(bx.left)) * bpp;
        let pitch = u64::from(row_pitch);
        if bx.front != 0
            || bx.back != 1
            || row == 0
            || bx.bottom <= bx.top
            || bx.right > desc.Width
            || bx.bottom > desc.Height
            || row > pitch
            || u64::from(bx.bottom - bx.top - 1) * pitch + row > bytes.len() as u64
        {
            return Err(FfiError::Backend("invalid D3D11 texture upload"));
        }
        let d3d_box = windows::Win32::Graphics::Direct3D11::D3D11_BOX {
            left: bx.left,
            top: bx.top,
            front: bx.front,
            right: bx.right,
            bottom: bx.bottom,
            back: bx.back,
        };
        // SAFETY: caller validated atlas bounds and row stride; `dst` is a live default `ID3D11Texture2D`.
        unsafe {
            self.UpdateSubresource(dst, 0, Some(&d3d_box), bytes.as_ptr().cast(), row_pitch, 0);
        }
        Ok(())
    }
}

/// Bound D3D11 shader + blend state tuple.
pub struct D3d11Pipe<S: D3d11CmdSink> {
    pub vs: S::Vs,
    pub ps: S::Ps,
    pub blend: S::Blend,
}

impl<S: D3d11CmdSink> Clone for D3d11Pipe<S> {
    fn clone(&self) -> Self {
        Self {
            vs: self.vs.clone(),
            ps: self.ps.clone(),
            blend: self.blend.clone(),
        }
    }
}

impl<S: D3d11CmdSink> PartialEq for D3d11Pipe<S> {
    fn eq(&self, other: &Self) -> bool {
        self.vs == other.vs && self.ps == other.ps && self.blend == other.blend
    }
}

impl<S: D3d11CmdSink> Debug for D3d11Pipe<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("D3d11Pipe")
            .field("vs", &self.vs)
            .field("ps", &self.ps)
            .field("blend", &self.blend)
            .finish()
    }
}

/// Dynamic constant buffer ring (`D3D11_USAGE_DYNAMIC` + `Map(WRITE_DISCARD)` on FL `11_0`).
#[derive(Debug, Clone)]
pub struct D3d11CbRing<B> {
    pub bufs: [B; CB_RING_LEN],
    pub cursor: usize,
}

impl<B> D3d11CbRing<B> {
    /// Uploads 8 `u32` words (32 B) via `Map(WRITE_DISCARD)` and binds `b0` on VS & PS.
    pub fn upload_and_bind<S: D3d11CmdSink<Buffer = B>>(
        &mut self,
        sink: &S,
        words: [u32; 8],
    ) -> Result<(), FfiError> {
        let cb = &self.bufs[self.cursor % CB_RING_LEN];
        self.cursor = (self.cursor + 1) % CB_RING_LEN;
        sink.upload_and_bind_cb(cb, words)
    }
}

/// Live `D3d11Device` context attached to [`D3d11FfiExecutor`].
pub struct D3d11Context<S: D3d11CmdSink> {
    pub target_tex: S::Texture,
    pub target_rtv: S::Rtv,
    pub target_srv: S::Srv,
    pub target_extent: [u32; 2],
    pub rasterizer: S::Rasterizer,
    pub sampler: S::Sampler,
    pub quad_srvs: [Option<S::Srv>; 9],
    pub stroke_cov_srvs: [Option<S::Srv>; 9],
    pub blur_rtv: Option<S::Rtv>,
    pub blur_extent: [u32; 2],
    pub stroke_direct: Option<D3d11Pipe<S>>,
    pub stroke_cov: Option<D3d11Pipe<S>>,
    pub ldr: bool,
}

impl<S: D3d11CmdSink> Debug for D3d11Context<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("D3d11Context")
            .field("target_extent", &self.target_extent)
            .field("ldr", &self.ldr)
            .finish_non_exhaustive()
    }
}

/// Glyph coverage atlas bake pass descriptor attached to [`D3d11FfiExecutor`].
pub struct D3d11GlyphBake<S: D3d11CmdSink> {
    pub atlas_rtv: S::Rtv,
    pub bake_pipe: D3d11Pipe<S>,
    pub bake_srvs: [Option<S::Srv>; 9],
    pub first: u32,
    pub count: u32,
    pub clear: bool,
}

impl<S: D3d11CmdSink> Debug for D3d11GlyphBake<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("D3d11GlyphBake")
            .field("first", &self.first)
            .field("count", &self.count)
            .field("clear", &self.clear)
            .finish_non_exhaustive()
    }
}

/// Saved render target state across nested `PushLayer` / `BackdropBlur` effect passes.
pub struct D3d11SavedTarget<S: D3d11CmdSink> {
    pub tex: S::Texture,
    pub rtv: S::Rtv,
    pub srv: S::Srv,
    pub pass_extent: [u32; 2],
    pub origin: [u32; 2],
    pub scissor: D3d11Rect,
}

impl<S: D3d11CmdSink> Debug for D3d11SavedTarget<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("D3d11SavedTarget")
            .field("pass_extent", &self.pass_extent)
            .field("origin", &self.origin)
            .field("scissor", &self.scissor)
            .finish_non_exhaustive()
    }
}

/// Allocated pooled layer target returned by [`D3d11FxHooks::push_layer`].
pub struct PushedLayer<S: D3d11CmdSink> {
    pub pool_idx: usize,
    pub layer: GpuLayer,
    pub tex: S::Texture,
    pub rtv: S::Rtv,
    pub srv: S::Srv,
    pub extent: [u32; 2],
}

impl<S: D3d11CmdSink> Debug for PushedLayer<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PushedLayer")
            .field("pool_idx", &self.pool_idx)
            .field("layer", &self.layer)
            .field("extent", &self.extent)
            .finish_non_exhaustive()
    }
}

/// Effects hook implemented by `effects::D3d11Fx` for `ID3D11DeviceContext` on Windows
/// and by mock effect recorders in cross-platform parity tests.
pub trait D3d11FxHooks<S: D3d11CmdSink> {
    fn push_layer(&mut self, layer_id: u32) -> Result<PushedLayer<S>, FfiError>;
    fn pop_layer(
        &mut self,
        layer_idx: usize,
        layer: GpuLayer,
        parent: &D3d11SavedTarget<S>,
        cb_ring: &mut D3d11CbRing<S::Buffer>,
    ) -> Result<(), FfiError>;
    fn backdrop_effect(
        &mut self,
        prim: u32,
        parent: &D3d11SavedTarget<S>,
        cb_ring: &mut D3d11CbRing<S::Buffer>,
    ) -> Result<(), FfiError>;
}

pub struct D3d11FfiExecutor<'a, S: D3d11CmdSink> {
    sink: &'a S,
    pipelines: &'a [D3d11Pipe<S>],
    blend_pipes: &'a [BlendEntry<D3d11Pipe<S>>],
    ring_capacity: usize,
    atlases: &'a [(S::Texture, S::Srv, AtlasTextureDesc)],
    cb_ring: &'a mut D3d11CbRing<S::Buffer>,
    ctx: Option<D3d11Context<S>>,
    default_image_srv: Option<S::Srv>,
    glyph_bake: Option<D3d11GlyphBake<S>>,
    pass_extent: [u32; 2],
    origin: LayerOrigin,
    scissor: D3d11Rect,
    active_pipe: Option<D3d11Pipe<S>>,
    cur_pipe: Option<D3d11Pipe<S>>,
    multiply_pass2: Option<D3d11Pipe<S>>,
    in_pass: bool,
    bound: bool,
    layers: Vec<(usize, GpuLayer, D3d11SavedTarget<S>)>,
    dfx: Option<&'a mut dyn D3d11FxHooks<S>>,
}

impl<S: D3d11CmdSink> Debug for D3d11FfiExecutor<'_, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("D3d11FfiExecutor")
            .field("ring_capacity", &self.ring_capacity)
            .field("pass_extent", &self.pass_extent)
            .field("origin", &self.origin)
            .field("scissor", &self.scissor)
            .field("in_pass", &self.in_pass)
            .field("bound", &self.bound)
            .finish_non_exhaustive()
    }
}

impl<'a, S: D3d11CmdSink> D3d11FfiExecutor<'a, S> {
    #[must_use]
    pub fn new(
        sink: &'a S,
        pipelines: &'a [D3d11Pipe<S>],
        ring_capacity: usize,
        cb_ring: &'a mut D3d11CbRing<S::Buffer>,
        atlases: &'a [(S::Texture, S::Srv, AtlasTextureDesc)],
    ) -> Self {
        Self {
            sink,
            pipelines,
            blend_pipes: &[],
            ring_capacity,
            atlases,
            cb_ring,
            ctx: None,
            default_image_srv: None,
            glyph_bake: None,
            pass_extent: [0; 2],
            origin: LayerOrigin::ZERO,
            scissor: D3d11Rect::default(),
            active_pipe: None,
            cur_pipe: None,
            multiply_pass2: None,
            in_pass: false,
            bound: false,
            layers: Vec::new(),
            dfx: None,
        }
    }

    pub fn set_blend_pipes(&mut self, blend_pipes: &'a [BlendEntry<D3d11Pipe<S>>]) {
        self.blend_pipes = blend_pipes;
    }

    pub fn set_fx(&mut self, dfx: &'a mut dyn D3d11FxHooks<S>) {
        self.dfx = Some(dfx);
    }

    pub fn set_glyph_bake(&mut self, bake: D3d11GlyphBake<S>) {
        self.glyph_bake = Some(bake);
    }

    pub fn set_context(&mut self, ctx: D3d11Context<S>) {
        self.default_image_srv = ctx.quad_srvs[5].clone();
        self.ctx = Some(ctx);
    }

    #[must_use]
    pub const fn cb_cursor(&self) -> usize {
        self.cb_ring.cursor
    }

    #[inline]
    fn quad_push(&self, first_instance: u32, ldr: bool) -> [u32; 8] {
        [
            (self.pass_extent[0] as f32).to_bits(),
            (self.pass_extent[1] as f32).to_bits(),
            (self.origin.x as f32).to_bits(),
            (self.origin.y as f32).to_bits(),
            first_instance,
            u32::from(ldr),
            0,
            0,
        ]
    }

    #[inline]
    fn root_extent(&self) -> [u32; 2] {
        self.layers
            .first()
            .map_or(self.pass_extent, |l| l.2.pass_extent)
    }

    #[inline]
    fn in_root_layer(&self) -> bool {
        self.layers.is_empty()
    }

    /// Hazard-free RTV bind: unbinds PS SRVs first, binds `rtv`, optionally clears, sets viewport & scissor.
    fn bind_rtv(&self, rtv: &S::Rtv, ext: [u32; 2], sc: D3d11Rect, clear: Option<[f32; 4]>) {
        self.sink.unbind_ps_srvs(9);
        self.sink.set_render_target(Some(rtv));
        if let Some(c) = clear {
            self.sink.clear_render_target(rtv, c);
        }
        self.sink.set_viewport(ext[0] as f32, ext[1] as f32);
        self.sink.set_scissor(sc);
    }

    fn bind_pipe_and_srvs(
        &mut self,
        pipe: &D3d11Pipe<S>,
        srvs: Option<&[Option<S::Srv>; 9]>,
        push: [u32; 8],
    ) -> Result<(), FfiError> {
        self.cb_ring.upload_and_bind(self.sink, push)?;
        if let Some(ctx) = self.ctx.as_ref() {
            let tbl = srvs.unwrap_or(&ctx.quad_srvs);
            self.sink
                .set_rasterizer_and_sampler(&ctx.rasterizer, &ctx.sampler);
            self.sink.set_quad_srvs(tbl);
        }
        self.sink
            .set_shaders_and_blend(&pipe.vs, &pipe.ps, &pipe.blend);
        self.cur_pipe = Some(pipe.clone());
        Ok(())
    }

    fn reopen_parent_pass(&mut self, parent: D3d11SavedTarget<S>) -> Result<(), FfiError> {
        let rtv = parent.rtv.clone();
        let (ext, origin, scissor) = (parent.pass_extent, parent.origin, parent.scissor);
        if let Some(c) = self.ctx.as_mut() {
            (c.target_tex, c.target_rtv, c.target_srv, c.target_extent) =
                (parent.tex, parent.rtv, parent.srv, parent.pass_extent);
        }
        (self.pass_extent, self.origin, self.scissor) =
            (ext, LayerOrigin::new(origin[0], origin[1]), scissor);
        self.bind_rtv(&rtv, ext, scissor, None);
        let first = self
            .pipelines
            .first()
            .ok_or(FfiError::UnknownPipeline(PipelineId(0)))?
            .clone();
        (
            self.active_pipe,
            self.cur_pipe,
            self.multiply_pass2,
            self.bound,
        ) = (Some(first.clone()), None, None, true);
        let ldr = self.ctx.as_ref().is_some_and(|c| c.ldr) && self.in_root_layer();
        let push = self.quad_push(0, ldr);
        self.bind_pipe_and_srvs(&first, None, push)
    }
}

impl<S: D3d11CmdSink> FfiExecutor for D3d11FfiExecutor<'_, S> {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        validate_pass_dims(desc)?;
        if self.in_pass {
            return Err(FfiError::NestedRenderPass);
        }
        if let Some(bake) = self.glyph_bake.take()
            && self.ctx.is_some()
        {
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            let sc = D3d11Rect {
                left: 0,
                top: 0,
                right: side as i32,
                bottom: side as i32,
            };
            self.bind_rtv(
                &bake.atlas_rtv,
                [side, side],
                sc,
                bake.clear.then_some([0.0; 4]),
            );
            let push = [
                (side as f32).to_bits(),
                (side as f32).to_bits(),
                (-1.0f32).to_bits(),
                0,
                bake.first,
                0,
                0,
                0,
            ];
            self.bind_pipe_and_srvs(&bake.bake_pipe, Some(&bake.bake_srvs), push)?;
            self.sink.draw_instanced(6, bake.count, 0, 0);
            self.sink.set_render_target(None);
        }
        (self.pass_extent, self.origin) = ([desc.width, desc.height], LayerOrigin::ZERO);
        self.scissor = D3d11Rect {
            left: 0,
            top: 0,
            right: desc.width as i32,
            bottom: desc.height as i32,
        };
        if let Some(ctx) = self.ctx.as_mut() {
            ctx.quad_srvs[5] = self.default_image_srv.clone();
        }
        if let Some(ctx) = self.ctx.as_ref() {
            self.bind_rtv(
                &ctx.target_rtv,
                self.pass_extent,
                self.scissor,
                desc.clear_color,
            );
        }
        (self.in_pass, self.bound, self.cur_pipe, self.multiply_pass2) = (true, false, None, None);
        Ok(())
    }

    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
        let pipe = self
            .pipelines
            .get(pipeline.0 as usize)
            .ok_or(FfiError::UnknownPipeline(pipeline))?
            .clone();
        (self.active_pipe, self.multiply_pass2, self.bound) = (Some(pipe.clone()), None, true);
        let ldr = self.ctx.as_ref().is_some_and(|c| c.ldr) && self.in_root_layer();
        let push = self.quad_push(0, ldr);
        self.bind_pipe_and_srvs(&pipe, None, push)
    }

    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
        let (left, top, right, bottom) = validate_scissor_i32(rect)?;
        self.scissor = D3d11Rect {
            left,
            top,
            right,
            bottom,
        };
        self.sink.set_scissor(self.scissor);
        Ok(())
    }

    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
        validate_upload(offset, bytes.len(), self.ring_capacity)?;
        Ok(0)
    }

    fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
        if self.in_pass {
            return Err(FfiError::UploadInsideRenderPass);
        }
        let (tex, _, desc) = self
            .atlases
            .iter()
            .find(|(_, _, d)| d.id == up.texture)
            .ok_or(FfiError::UnknownAtlas(up.texture))?;
        up.validate(desc)?;
        let bx = D3d11Box {
            left: up.rect.x,
            top: up.rect.y,
            front: 0,
            right: up.rect.x + up.rect.width,
            bottom: up.rect.y + up.rect.height,
            back: 1,
        };
        self.sink
            .update_texture_subresource(tex, bx, up.bytes, up.bytes_per_row)
    }

    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("DrawInstanced"));
        }
        if !self.bound {
            return Err(FfiError::NoPipelineBound);
        }
        if let Some(ctx) = self.ctx.as_ref() {
            let ldr = ctx.ldr && self.in_root_layer();
            let push = self.quad_push(draw.first_instance, ldr);
            let active = self
                .active_pipe
                .as_ref()
                .ok_or(FfiError::NoPipelineBound)?
                .clone();
            if self.cur_pipe.as_ref() != Some(&active) {
                self.bind_pipe_and_srvs(&active, None, push)?;
            } else {
                self.cb_ring.upload_and_bind(self.sink, push)?;
            }
            if let Some(pass2) = self.multiply_pass2.as_ref() {
                for k in 0..draw.instance_count {
                    let p = self.quad_push(draw.first_instance + k, ldr);
                    self.cb_ring.upload_and_bind(self.sink, p)?;
                    self.sink
                        .draw_instanced(draw.vertex_count, 1, draw.first_vertex, 0);
                    self.sink.set_blend(&pass2.blend);
                    self.sink
                        .draw_instanced(draw.vertex_count, 1, draw.first_vertex, 0);
                    self.sink.set_blend(&active.blend);
                }
                return Ok(());
            }
            self.sink
                .draw_instanced(draw.vertex_count, draw.instance_count, draw.first_vertex, 0);
            return Ok(());
        }
        self.sink.draw_instanced(
            draw.vertex_count,
            draw.instance_count,
            draw.first_vertex,
            draw.first_instance,
        );
        Ok(())
    }

    fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("DrawStroke"));
        }
        if !self.bound {
            return Err(FfiError::NoPipelineBound);
        }
        let (ldr_flag, stroke_direct, stroke_cov, blur_rtv, blur_extent, target_rtv, cov_srvs) = {
            let ctx = self.ctx.as_ref().ok_or(FfiError::Backend(
                "D3D11 draw_stroke requires D3d11Device context",
            ))?;
            (
                ctx.ldr,
                ctx.stroke_direct.clone(),
                ctx.stroke_cov.clone(),
                ctx.blur_rtv.clone(),
                ctx.blur_extent,
                ctx.target_rtv.clone(),
                ctx.stroke_cov_srvs.clone(),
            )
        };
        let [pw, ph] = self.pass_extent;
        let ldr_bit = if ldr_flag && self.in_root_layer() {
            0x8000_0000u32
        } else {
            0
        };
        let direct_pipe =
            stroke_direct.ok_or(FfiError::Backend("missing D3D11 direct stroke pipeline"))?;
        if !stroke.union {
            let mode = if stroke.batch { 3 } else { 0 };
            self.bind_pipe_and_srvs(
                &direct_pipe,
                None,
                [
                    (pw as f32).to_bits(),
                    (ph as f32).to_bits(),
                    stroke.target,
                    mode | ldr_bit,
                    self.origin.x,
                    self.origin.y,
                    0,
                    0,
                ],
            )?;
            self.sink.draw_instanced(6, stroke.segs, 0, 0);
            return Ok(());
        }
        let scratch_extent = if blur_rtv.is_some() {
            blur_extent
        } else {
            [0; 2]
        };
        let win = validate_stroke_window(stroke.window, self.root_extent(), scratch_extent)?;
        let Some(blur_rtv) = blur_rtv else {
            return Err(FfiError::InvalidDimensions {
                width: win.width,
                height: win.height,
            });
        };
        if stroke.segs == 0 {
            return Ok(());
        }
        let cov_pipe =
            stroke_cov.ok_or(FfiError::Backend("missing D3D11 coverage stroke pipeline"))?;
        let (ww, wh) = (win.width, win.height);
        self.bind_rtv(
            &blur_rtv,
            [ww, wh],
            D3d11Rect {
                left: 0,
                top: 0,
                right: ww as i32,
                bottom: wh as i32,
            },
            Some([0.0; 4]),
        );
        self.bind_pipe_and_srvs(
            &cov_pipe,
            Some(&cov_srvs),
            [
                (ww as f32).to_bits(),
                (wh as f32).to_bits(),
                stroke.prim,
                1,
                0,
                0,
                win.origin.x,
                win.origin.y,
            ],
        )?;
        self.sink.draw_instanced(6, stroke.segs, 0, 0);
        self.sink.set_render_target(None);
        self.bind_rtv(&target_rtv, [pw, ph], self.scissor, None);
        self.bind_pipe_and_srvs(
            &direct_pipe,
            None,
            [
                (pw as f32).to_bits(),
                (ph as f32).to_bits(),
                stroke.prim,
                2 | ldr_bit,
                self.origin.x,
                self.origin.y,
                win.origin.x,
                win.origin.y,
            ],
        )?;
        self.sink.draw_instanced(6, 1, 0, 0);
        Ok(())
    }

    fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("BackdropBlur"));
        }
        if !self.bound {
            return Err(FfiError::NoPipelineBound);
        }
        let ctx = self.ctx.as_ref().ok_or(FfiError::Backend(
            "D3D11 backdrop blur requires D3d11Device context",
        ))?;
        let parent = D3d11SavedTarget {
            tex: ctx.target_tex.clone(),
            rtv: ctx.target_rtv.clone(),
            srv: ctx.target_srv.clone(),
            pass_extent: self.pass_extent,
            origin: self.origin.as_array(),
            scissor: self.scissor,
        };
        let dfx = self
            .dfx
            .as_mut()
            .ok_or(FfiError::Backend("backdrop effect without D3d11Fx"))?;
        dfx.backdrop_effect(barrier.prim, &parent, self.cb_ring)?;
        self.reopen_parent_pass(parent)
    }

    fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("PushLayer"));
        }
        let ctx = self.ctx.as_ref().ok_or(FfiError::Backend(
            "D3D11 PushLayer requires D3d11Device context",
        ))?;
        let parent = D3d11SavedTarget {
            tex: ctx.target_tex.clone(),
            rtv: ctx.target_rtv.clone(),
            srv: ctx.target_srv.clone(),
            pass_extent: self.pass_extent,
            origin: self.origin.as_array(),
            scissor: self.scissor,
        };
        let dfx = self
            .dfx
            .as_mut()
            .ok_or(FfiError::Backend("PushLayer without D3d11Fx"))?;
        let pushed = dfx.push_layer(layer_id)?;
        self.layers.push((pushed.pool_idx, pushed.layer, parent));
        if let Some(c) = self.ctx.as_mut() {
            (c.target_tex, c.target_rtv, c.target_srv, c.target_extent) =
                (pushed.tex, pushed.rtv.clone(), pushed.srv, pushed.extent);
        }
        (self.pass_extent, self.origin) = (
            pushed.extent,
            LayerOrigin::new(pushed.layer.rect[0], pushed.layer.rect[1]),
        );
        self.scissor = D3d11Rect {
            left: 0,
            top: 0,
            right: pushed.extent[0] as i32,
            bottom: pushed.extent[1] as i32,
        };
        self.bind_rtv(&pushed.rtv, pushed.extent, self.scissor, Some([0.0; 4]));
        let first = self
            .pipelines
            .first()
            .ok_or(FfiError::UnknownPipeline(PipelineId(0)))?
            .clone();
        (
            self.active_pipe,
            self.cur_pipe,
            self.multiply_pass2,
            self.bound,
        ) = (Some(first.clone()), None, None, true);
        let push = self.quad_push(0, false);
        self.bind_pipe_and_srvs(&first, None, push)
    }

    fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("PopLayer"));
        }
        let (pool_idx, layer, parent) = self
            .layers
            .pop()
            .ok_or(FfiError::Backend("PopLayer without matching PushLayer"))?;
        let dfx = self
            .dfx
            .as_mut()
            .ok_or(FfiError::Backend("PopLayer without D3d11Fx"))?;
        dfx.pop_layer(pool_idx, layer, &parent, self.cb_ring)?;
        self.reopen_parent_pass(parent)
    }

    fn bind_image_atlas(&mut self, atlas: AtlasTextureId) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("BindImageAtlas"));
        }
        let Some(ctx) = self.ctx.as_mut() else {
            if atlas != AtlasTextureId::IMAGES
                && !self.atlases.iter().any(|(_, _, desc)| desc.id == atlas)
            {
                return Err(FfiError::UnknownAtlas(atlas));
            }
            return Ok(());
        };
        if atlas == AtlasTextureId::IMAGES {
            ctx.quad_srvs[5] = self.default_image_srv.clone();
        } else {
            let srv = self
                .atlases
                .iter()
                .find(|(_, _, desc)| desc.id == atlas)
                .map(|(_, srv, _)| srv.clone())
                .ok_or(FfiError::UnknownAtlas(atlas))?;
            ctx.quad_srvs[5] = Some(srv);
        }
        self.cur_pipe = None;
        Ok(())
    }

    fn bind_shader(&mut self, slot: Option<u32>, blend: BlendMode) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("BindShader"));
        }
        let (pipe, pass2) =
            morf_hal_core::frame::binding(self.pipelines, self.blend_pipes, slot, blend)?;
        (self.active_pipe, self.multiply_pass2, self.bound) = (Some(pipe.clone()), pass2, true);
        let ldr =
            self.ctx.as_ref().is_some_and(|c| c.ldr && slot.is_none()) && self.in_root_layer();
        let push = self.quad_push(0, ldr);
        self.bind_pipe_and_srvs(&pipe, None, push)
    }

    fn end_render_pass(&mut self) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::NoActiveRenderPass);
        }
        self.sink.set_render_target(None);
        (self.in_pass, self.bound) = (false, false);
        Ok(())
    }

    fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> {
        if self.in_pass {
            Err(FfiError::PresentInsideRenderPass)
        } else {
            Ok(())
        }
    }

    fn finish(&mut self) -> Result<(), FfiError> {
        if self.in_pass {
            Err(FfiError::UnclosedRenderPass)
        } else {
            Ok(())
        }
    }
}
