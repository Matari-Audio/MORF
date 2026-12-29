//! Direct3D 11 pooled RGBA16F layers, Gaussian mirror backdrop, and built-in/custom effect chains.

#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]

use morf_hal_core::effects::{EffectOps, GpuFrameEffects, GpuLayer, ParentPass, TargetPool};
use morf_hal_core::ffi::FfiError;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_VIEWPORT, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11RasterizerState,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;

use crate::executor::{D3d11CbRing, D3d11FxHooks, D3d11Pipe, D3d11SavedTarget, PushedLayer};
use crate::shared::{TexRtvSrv, create_tex_rtv_srv};

const MAX_FX_TARGETS: usize = 48;
const NONE_RTV_1: [Option<ID3D11RenderTargetView>; 1] = [None];
const NONE_SRVS_4: [Option<ID3D11ShaderResourceView>; 4] = [const { None }; 4];

#[derive(Debug, Default)]
pub(crate) struct D3d11FxPool {
    pub targets: TargetPool<TexRtvSrv>,
}

pub(crate) const FX_TARGET_IDLE_FRAMES: u64 = 120;

impl D3d11FxPool {
    pub(crate) fn reset_frame(&mut self) {
        self.targets
            .reset_frame_and_evict(FX_TARGET_IDLE_FRAMES, drop);
    }

    pub(crate) fn trim_idle(&mut self) -> usize {
        self.targets.trim_idle(drop)
    }

    pub(crate) fn acquire(
        &mut self,
        device: &ID3D11Device,
        w: u32,
        h: u32,
    ) -> Result<usize, FfiError> {
        self.targets.acquire(
            w,
            h,
            Some(MAX_FX_TARGETS),
            "D3D11 fx render target pool exhausted",
            |bw, bh, _| create_tex_rtv_srv(device, bw, bh, DXGI_FORMAT_R16G16B16A16_FLOAT),
            drop,
        )
    }

    pub(crate) fn destroy(&mut self) {
        self.targets.drain_with(drop);
    }
}

fn saved_as_parent_pass(saved: &D3d11SavedTarget<ID3D11DeviceContext>) -> ParentPass {
    ParentPass {
        pass_extent: saved.pass_extent,
        origin: saved.origin,
        scissor: [
            saved.scissor.left.max(0) as u32,
            saved.scissor.top.max(0) as u32,
            saved
                .scissor
                .right
                .saturating_sub(saved.scissor.left)
                .max(0) as u32,
            saved
                .scissor
                .bottom
                .saturating_sub(saved.scissor.top)
                .max(0) as u32,
        ],
    }
}

#[derive(Debug)]
pub(crate) struct D3d11Fx<'a> {
    pub device: &'a ID3D11Device,
    pub dc: &'a ID3D11DeviceContext,
    pub pool: &'a mut D3d11FxPool,
    pub rasterizer: &'a ID3D11RasterizerState,
    pub sampler: &'a ID3D11SamplerState,
    pub post_pipes: &'a [D3d11Pipe<ID3D11DeviceContext>; 3],
    pub effect_pipes: &'a [D3d11Pipe<ID3D11DeviceContext>],
    pub styles_srv: &'a ID3D11ShaderResourceView,
    pub ramp_srv: &'a ID3D11ShaderResourceView,
    pub dummy_srv: &'a ID3D11ShaderResourceView,
    pub fx: GpuFrameEffects<'a>,
}

impl D3d11Fx<'_> {
    #[allow(clippy::too_many_arguments)]
    fn draw_fx(
        &mut self,
        cb_ring: &mut D3d11CbRing<ID3D11Buffer>,
        dst_rtv: &ID3D11RenderTargetView,
        [vw, vh]: [u32; 2],
        area: [u32; 4],
        pipe: &D3d11Pipe<ID3D11DeviceContext>,
        src_srv: &ID3D11ShaderResourceView,
        aux_srv: &ID3D11ShaderResourceView,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let vp = [D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: vw as f32,
            Height: vh as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }];
        let sc = [RECT {
            left: area[0] as i32,
            top: area[1] as i32,
            right: (area[0] + area[2]) as i32,
            bottom: (area[1] + area[3]) as i32,
        }];
        let rtvs = [Some(dst_rtv.clone())];
        let samps = [Some(self.sampler.clone())];
        let srvs = [
            Some(src_srv.clone()),
            Some(aux_srv.clone()),
            Some(self.styles_srv.clone()),
            Some(self.ramp_srv.clone()),
        ];
        // SAFETY: unbind SRVs -> bind RTV -> upload CB -> bind SRVs -> draw -> unbind SRVs & RTV.
        unsafe {
            self.dc.PSSetShaderResources(0, Some(&NONE_SRVS_4));
            self.dc.OMSetRenderTargets(Some(&rtvs), None);
            self.dc.RSSetState(self.rasterizer);
            self.dc.RSSetViewports(Some(&vp));
            self.dc.RSSetScissorRects(Some(&sc));
        }
        cb_ring.upload_and_bind(self.dc, push.map(f32::to_bits))?;
        // SAFETY: all COM handles are live; unbinds SRVs and RTV hazard-free after draw.
        unsafe {
            self.dc.PSSetSamplers(0, Some(&samps));
            self.dc.PSSetShaderResources(0, Some(&srvs));
            self.dc.VSSetShader(&pipe.vs, None);
            self.dc.PSSetShader(&pipe.ps, None);
            self.dc
                .OMSetBlendState(&pipe.blend, Some(&[0.0; 4]), u32::MAX);
            self.dc
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.dc.DrawInstanced(3, 1, 0, 0);
            self.dc.PSSetShaderResources(0, Some(&NONE_SRVS_4));
            self.dc.OMSetRenderTargets(Some(&NONE_RTV_1), None);
        }
        Ok(())
    }
}

impl D3d11FxHooks<ID3D11DeviceContext> for D3d11Fx<'_> {
    fn push_layer(&mut self, layer_id: u32) -> Result<PushedLayer<ID3D11DeviceContext>, FfiError> {
        let layer = *self
            .fx
            .layers
            .get(layer_id as usize)
            .ok_or(FfiError::Backend("layer index out of range"))?;
        let (rw, rh) = (layer.rect[2].max(1), layer.rect[3].max(1));
        let idx = self.pool.acquire(self.device, rw, rh)?;
        let t = &self.pool.targets.targets[idx].item;
        Ok(PushedLayer {
            pool_idx: idx,
            layer,
            tex: t.tex.clone(),
            rtv: t.rtv.clone(),
            srv: t.srv.clone(),
            extent: [rw, rh],
        })
    }

    fn pop_layer(
        &mut self,
        layer_idx: usize,
        layer: GpuLayer,
        parent: &D3d11SavedTarget<ID3D11DeviceContext>,
        cb_ring: &mut D3d11CbRing<ID3D11Buffer>,
    ) -> Result<(), FfiError> {
        // SAFETY: unbind layer RTV so subsequent effect passes can sample its SRV hazard-free.
        unsafe { self.dc.OMSetRenderTargets(Some(&NONE_RTV_1), None) };
        let ops = self.fx.effect_ops;
        morf_hal_core::effects::pop_layer(
            &mut D3d11Ops {
                fx: self,
                parent,
                cb_ring,
            },
            layer_idx,
            layer,
            saved_as_parent_pass(parent),
            ops,
        )
    }

    fn backdrop_effect(
        &mut self,
        prim: u32,
        parent: &D3d11SavedTarget<ID3D11DeviceContext>,
        cb_ring: &mut D3d11CbRing<ID3D11Buffer>,
    ) -> Result<(), FfiError> {
        let bd = *self
            .fx
            .backdrops
            .iter()
            .find(|b| b.prim == prim)
            .ok_or(FfiError::Backend("missing GpuBackdrop for barrier"))?;
        // SAFETY: unbind parent RTV before sampling parent SRV into backdrop scratch target.
        unsafe { self.dc.OMSetRenderTargets(Some(&NONE_RTV_1), None) };
        let ops = self.fx.effect_ops;
        morf_hal_core::effects::backdrop_effect(
            &mut D3d11Ops {
                fx: self,
                parent,
                cb_ring,
            },
            bd,
            saved_as_parent_pass(parent),
            ops,
        )
    }
}

struct D3d11Ops<'a, 'b, 'c> {
    fx: &'a mut D3d11Fx<'b>,
    parent: &'a D3d11SavedTarget<ID3D11DeviceContext>,
    cb_ring: &'c mut D3d11CbRing<ID3D11Buffer>,
}

impl EffectOps for D3d11Ops<'_, '_, '_> {
    fn acquire(&mut self, w: u32, h: u32) -> Result<usize, FfiError> {
        self.fx.pool.acquire(self.fx.device, w, h)
    }

    fn release(&mut self, idx: usize) {
        self.fx.pool.targets.release_with(idx, drop);
    }

    fn pass_into(
        &mut self,
        dst: usize,
        w: u32,
        h: u32,
        src: usize,
        aux: Option<usize>,
        custom: Option<u32>,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let pipe = match custom {
            Some(s) => self
                .fx
                .effect_pipes
                .get(s as usize)
                .ok_or(FfiError::Backend("effect shader slot out of range"))?
                .clone(),
            None => self.fx.post_pipes[0].clone(),
        };
        let dst_rtv = self.fx.pool.targets.targets[dst].item.rtv.clone();
        let src_srv = self.fx.pool.targets.targets[src].item.srv.clone();
        let aux_srv = aux.map_or_else(
            || self.fx.dummy_srv.clone(),
            |i| self.fx.pool.targets.targets[i].item.srv.clone(),
        );
        self.fx.draw_fx(
            self.cb_ring,
            &dst_rtv,
            [w, h],
            [0, 0, w, h],
            &pipe,
            &src_srv,
            &aux_srv,
            push,
        )
    }

    fn copy_parent(&mut self, dst: usize, w: u32, h: u32, push: [f32; 8]) -> Result<(), FfiError> {
        let dst_rtv = self.fx.pool.targets.targets[dst].item.rtv.clone();
        let pipe = self.fx.post_pipes[0].clone();
        let dummy = self.fx.dummy_srv.clone();
        self.fx.draw_fx(
            self.cb_ring,
            &dst_rtv,
            [w, h],
            [0, 0, w, h],
            &pipe,
            &self.parent.srv,
            &dummy,
            push,
        )
    }

    fn draw_parent(
        &mut self,
        area: [u32; 4],
        src: usize,
        aux: Option<usize>,
        src_over: bool,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let pipe = if src_over {
            self.fx.post_pipes[2].clone()
        } else {
            self.fx.post_pipes[0].clone()
        };
        let src_srv = self.fx.pool.targets.targets[src].item.srv.clone();
        let aux_srv = aux.map_or_else(
            || self.fx.dummy_srv.clone(),
            |i| self.fx.pool.targets.targets[i].item.srv.clone(),
        );
        self.fx.draw_fx(
            self.cb_ring,
            &self.parent.rtv,
            self.parent.pass_extent,
            area,
            &pipe,
            &src_srv,
            &aux_srv,
            push,
        )
    }
}
