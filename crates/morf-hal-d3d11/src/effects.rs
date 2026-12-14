//! Direct3D 11 pooled RGBA16F layers, Gaussian mirror backdrop, and built-in/custom effect chains.

#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]

use core::ffi::c_void;
use core::ptr::{null, null_mut};

use morf_hal_core::effects::{EffectOps, GpuBackdrop, GpuFrameEffects, GpuLayer, ParentPass, TargetPool};
use morf_hal_core::ffi::FfiError;

use crate::abi::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D11_RECT, D3D11_VIEWPORT, DXGI_FORMAT_R16G16B16A16_FLOAT, Dc, NULL_RTVS_1, NULL_SRVS_4};
use crate::executor::{D3d11CbRing, D3d11Pipe};
use crate::shared::{TexRtvSrv, com_release, create_tex_rtv_srv};

const MAX_FX_TARGETS: usize = 48;

#[derive(Debug, Default)]
pub(crate) struct D3d11FxPool { pub targets: TargetPool<TexRtvSrv> }

impl D3d11FxPool {
    pub(crate) fn reset_frame(&mut self) { self.targets.reset_frame(); }
    pub(crate) fn acquire(&mut self, device: *mut c_void, w: u32, h: u32) -> Result<usize, FfiError> {
        self.targets.acquire(w, h, Some(MAX_FX_TARGETS), "D3D11 fx render target pool exhausted", |bw, bh, _| {
            create_tex_rtv_srv(device, bw, bh, DXGI_FORMAT_R16G16B16A16_FLOAT)
        })
    }
    pub(crate) fn destroy(&mut self) {
        self.targets.drain_with(|t| { com_release(t.srv); com_release(t.rtv); com_release(t.tex); });
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct D3d11SavedTarget {
    pub tex: *mut c_void, pub rtv: *mut c_void, pub srv: *mut c_void,
    pub pass_extent: [u32; 2], pub origin: [u32; 2], pub scissor: D3D11_RECT,
}

impl D3d11SavedTarget {
    fn as_parent_pass(self) -> ParentPass {
        ParentPass {
            pass_extent: self.pass_extent, origin: self.origin,
            scissor: [self.scissor.left.max(0) as u32, self.scissor.top.max(0) as u32, self.scissor.right.saturating_sub(self.scissor.left).max(0) as u32, self.scissor.bottom.saturating_sub(self.scissor.top).max(0) as u32],
        }
    }
}

#[derive(Debug)]
pub(crate) struct D3d11Fx<'a> {
    pub device: *mut c_void, pub dc: Dc, pub pool: &'a mut D3d11FxPool,
    pub rasterizer: *mut c_void, pub sampler: *mut c_void,
    pub post_pipes: [D3d11Pipe; 3], pub effect_pipes: &'a [D3d11Pipe],
    pub styles_srv: *mut c_void, pub ramp_srv: *mut c_void, pub dummy_srv: *mut c_void,
    pub fx: GpuFrameEffects<'a>,
}

impl D3d11Fx<'_> {
    #[allow(clippy::too_many_arguments)]
    fn draw_fx(&mut self, cb_ring: &mut D3d11CbRing, dst_rtv: *mut c_void, [vw, vh]: [u32; 2], area: [u32; 4], pipe: D3d11Pipe, src_srv: *mut c_void, aux_srv: *mut c_void, push: [f32; 8]) -> Result<(), FfiError> {
        let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: vw as f32, Height: vh as f32, MinDepth: 0.0, MaxDepth: 1.0 };
        let sc = D3D11_RECT { left: area[0] as i32, top: area[1] as i32, right: (area[0] + area[2]) as i32, bottom: (area[1] + area[3]) as i32 };
        let srvs = [src_srv, aux_srv, self.styles_srv, self.ramp_srv];
        // SAFETY: unbind SRVs and RTVs in hazard-free order; all COM handles are live.
        unsafe {
            let v = &*(*self.dc).lp_vtbl;
            (v.PSSetShaderResources)(self.dc, 0, 4, NULL_SRVS_4.as_ptr());
            (v.OMSetRenderTargets)(self.dc, 1, &dst_rtv, null_mut());
            (v.RSSetState)(self.dc, self.rasterizer);
            (v.RSSetViewports)(self.dc, 1, &vp);
            (v.RSSetScissorRects)(self.dc, 1, &sc);
            cb_ring.upload_and_bind(self.dc, v, push.map(f32::to_bits))?;
            (v.PSSetSamplers)(self.dc, 0, 1, &self.sampler);
            (v.PSSetShaderResources)(self.dc, 0, 4, srvs.as_ptr());
            (v.VSSetShader)(self.dc, pipe.vs, null(), 0);
            (v.PSSetShader)(self.dc, pipe.ps, null(), 0);
            (v.OMSetBlendState)(self.dc, pipe.blend, &[0.0; 4], u32::MAX);
            (v.IASetPrimitiveTopology)(self.dc, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            (v.DrawInstanced)(self.dc, 3, 1, 0, 0);
            (v.PSSetShaderResources)(self.dc, 0, 4, NULL_SRVS_4.as_ptr());
            (v.OMSetRenderTargets)(self.dc, 1, NULL_RTVS_1.as_ptr(), null_mut());
        }
        Ok(())
    }

    pub(crate) fn push_layer(&mut self, layer: GpuLayer) -> Result<(usize, *mut c_void, *mut c_void, *mut c_void, [u32; 2]), FfiError> {
        let (rw, rh) = (layer.rect[2].max(1), layer.rect[3].max(1));
        let idx = self.pool.acquire(self.device, rw, rh)?;
        let t = self.pool.targets.targets[idx].item;
        Ok((idx, t.tex, t.rtv, t.srv, [rw, rh]))
    }

    pub(crate) fn pop_layer(&mut self, layer_idx: usize, layer: GpuLayer, parent: D3d11SavedTarget, cb_ring: &mut D3d11CbRing) -> Result<(), FfiError> {
        // SAFETY: unbind layer RTV so subsequent effect passes can sample its SRV hazard-free.
        unsafe { ((*(*self.dc).lp_vtbl).OMSetRenderTargets)(self.dc, 1, NULL_RTVS_1.as_ptr(), null_mut()) };
        let ops = self.fx.effect_ops;
        morf_hal_core::effects::pop_layer(&mut D3d11Ops { fx: self, parent, cb_ring }, layer_idx, layer, parent.as_parent_pass(), ops)
    }

    pub(crate) fn backdrop_effect(&mut self, bd: GpuBackdrop, parent: D3d11SavedTarget, cb_ring: &mut D3d11CbRing) -> Result<(), FfiError> {
        // SAFETY: unbind parent RTV before sampling parent SRV into backdrop scratch target.
        unsafe { ((*(*self.dc).lp_vtbl).OMSetRenderTargets)(self.dc, 1, NULL_RTVS_1.as_ptr(), null_mut()) };
        let ops = self.fx.effect_ops;
        morf_hal_core::effects::backdrop_effect(&mut D3d11Ops { fx: self, parent, cb_ring }, bd, parent.as_parent_pass(), ops)
    }
}

struct D3d11Ops<'a, 'b, 'c> { fx: &'a mut D3d11Fx<'b>, parent: D3d11SavedTarget, cb_ring: &'c mut D3d11CbRing }

impl EffectOps for D3d11Ops<'_, '_, '_> {
    fn acquire(&mut self, w: u32, h: u32) -> Result<usize, FfiError> { self.fx.pool.acquire(self.fx.device, w, h) }
    fn release(&mut self, idx: usize) { self.fx.pool.targets.release(idx); }
    fn pass_into(&mut self, dst: usize, w: u32, h: u32, src: usize, aux: Option<usize>, custom: Option<u32>, push: [f32; 8]) -> Result<(), FfiError> {
        let pipe = match custom { Some(s) => *self.fx.effect_pipes.get(s as usize).ok_or(FfiError::Backend("effect shader slot out of range"))?, None => self.fx.post_pipes[0] };
        let (dst_rtv, src_srv) = (self.fx.pool.targets.targets[dst].item.rtv, self.fx.pool.targets.targets[src].item.srv);
        let aux_srv = aux.map_or(self.fx.dummy_srv, |i| self.fx.pool.targets.targets[i].item.srv);
        self.fx.draw_fx(self.cb_ring, dst_rtv, [w, h], [0, 0, w, h], pipe, src_srv, aux_srv, push)
    }
    fn copy_parent(&mut self, dst: usize, w: u32, h: u32, push: [f32; 8]) -> Result<(), FfiError> {
        let (dst_rtv, pipe, dummy) = (self.fx.pool.targets.targets[dst].item.rtv, self.fx.post_pipes[0], self.fx.dummy_srv);
        self.fx.draw_fx(self.cb_ring, dst_rtv, [w, h], [0, 0, w, h], pipe, self.parent.srv, dummy, push)
    }
    fn draw_parent(&mut self, area: [u32; 4], src: usize, aux: Option<usize>, src_over: bool, push: [f32; 8]) -> Result<(), FfiError> {
        let pipe = if src_over { self.fx.post_pipes[2] } else { self.fx.post_pipes[0] };
        let (src_srv, aux_srv) = (self.fx.pool.targets.targets[src].item.srv, aux.map_or(self.fx.dummy_srv, |i| self.fx.pool.targets.targets[i].item.srv));
        self.fx.draw_fx(self.cb_ring, self.parent.rtv, self.parent.pass_extent, area, pipe, src_srv, aux_srv, push)
    }
}
