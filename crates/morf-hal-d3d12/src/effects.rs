//! Direct3D 12 pooled RGBA16F layers, Gaussian mirror backdrop, and built-in/custom effect chains.
//!
//! Used by `D3d12Device` / `D3d12FfiExecutor` inside `backend.rs`.

#![cfg(all(target_os = "windows", feature = "d3d12-ffi"))]

use core::ffi::c_void;
use core::ptr::null;
use morf_hal_core::effects::{EffectOps, GpuBackdrop, GpuFrameEffects, GpuLayer, ParentPass, TargetPool};
use morf_hal_core::ffi::FfiError;

use crate::device::{
    DXGI_FORMAT_R16G16B16A16_FLOAT, com_release, create_tex2d, write_buf_srv_raw, write_rtv_raw,
    write_tex_srv_raw,
};
use crate::{
    Cl, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_RECT, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_VIEWPORT, FRAMES_IN_FLIGHT,
    STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET,
};

pub(crate) const RTV_FX_BASE: u32 = 32;
pub(crate) const MAX_FX_TARGETS_PER_SLOT: usize = 48;
pub(crate) const RTV_HEAP_SIZE: u32 = RTV_FX_BASE + (FRAMES_IN_FLIGHT * MAX_FX_TARGETS_PER_SLOT) as u32;
pub(crate) const SRV_PER_SLOT: u32 = 1536;
pub(crate) const SRV_FX_OFFSET: u32 = 56;
pub(crate) const SRV_HEAP_SIZE: u32 = (FRAMES_IN_FLIGHT as u32) * SRV_PER_SLOT;

/// Persistent pool of RGBA16F render targets owned per in-flight slot by `D3d12Device`.
#[derive(Debug, Default)]
pub(crate) struct D3d12FxPool {
    pub targets: TargetPool<(*mut c_void, u32)>,
}

impl D3d12FxPool {
    pub(crate) fn reset_frame(&mut self) { self.targets.reset_frame(); }

    pub(crate) fn acquire(
        &mut self, device: *mut c_void, rtv_cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE, rtv_inc: u32, rtv_base: u32, w: u32, h: u32,
    ) -> Result<usize, FfiError> {
        self.targets.acquire(w, h, Some(MAX_FX_TARGETS_PER_SLOT), "D3D12 fx render target pool exhausted", |bw, bh, idx| {
            let rtv_slot = rtv_base + idx as u32;
            let res = create_tex2d(device, bw, bh, DXGI_FORMAT_R16G16B16A16_FLOAT, 1, STATE_PIXEL_SHADER_RESOURCE)?;
            let rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_cpu_start.ptr + (rtv_slot * rtv_inc) as usize };
            write_rtv_raw(device, rtv, res, DXGI_FORMAT_R16G16B16A16_FLOAT);
            Ok((res, rtv_slot))
        })
    }

    pub(crate) fn destroy(&mut self) { self.targets.drain_with(|(res, _)| com_release(res)); }
}

/// Saved parent target state while drawing inside a nested layer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct D3d12SavedTarget {
    pub res: *mut c_void,
    pub rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub format: u32,
    pub pass_extent: [u32; 2],
    pub origin: [u32; 2],
    pub scissor: D3D12_RECT,
}

impl D3d12SavedTarget {
    fn as_parent_pass(self) -> ParentPass {
        ParentPass {
            pass_extent: self.pass_extent,
            origin: self.origin,
            scissor: [
                self.scissor.left.max(0) as u32,
                self.scissor.top.max(0) as u32,
                self.scissor.right.saturating_sub(self.scissor.left).max(0) as u32,
                self.scissor.bottom.saturating_sub(self.scissor.top).max(0) as u32,
            ],
        }
    }
}

/// Borrowed per-frame D3D12 resources needed to execute `PushLayer`, `PopLayer`, and `BackdropBlur`.
#[derive(Debug)]
pub(crate) struct D3d12Fx<'a> {
    pub device: *mut c_void,
    pub cmd_list: Cl,
    pub pool: &'a mut D3d12FxPool,
    pub post_rs: *mut c_void,
    /// `[opaque, additive, src_over]` post PSOs (`post_vs` + `post_ps`).
    pub post_pipes: [*mut c_void; 3],
    pub effect_pipes: &'a [*mut c_void],
    pub rtv_cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub rtv_inc: u32,
    pub rtv_base: u32,
    pub srv_heap: *mut c_void,
    pub srv_cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub srv_gpu_start: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub srv_inc: u32,
    pub srv_cursor: u32,
    pub srv_limit: u32,
    pub styles_res: *mut c_void,
    pub styles_first: u64,
    pub styles_elems: u32,
    pub ramp_res: *mut c_void,
    pub ramp_fmt: u32,
    pub dummy_tex: *mut c_void,
    pub fx: GpuFrameEffects<'a>,
}

impl D3d12Fx<'_> {
    #[inline] fn rtv_at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE { D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.rtv_cpu_start.ptr + (slot * self.rtv_inc) as usize } }
    #[inline] fn srv_cpu_at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE { D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.srv_cpu_start.ptr + (slot * self.srv_inc) as usize } }
    #[inline] fn srv_gpu_at(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE { D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.srv_gpu_start.ptr + u64::from(slot * self.srv_inc) } }

    fn barrier(&self, res: *mut c_void, before: u32, after: u32) {
        let b = D3D12_RESOURCE_BARRIER {
            Type: 0, Flags: 0,
            Transition: D3D12_RESOURCE_TRANSITION_BARRIER { pResource: res, Subresource: u32::MAX, StateBefore: before, StateAfter: after },
        };
        // SAFETY: recording command list; resource is live.
        unsafe { ((*(*self.cmd_list).lp_vtbl).ResourceBarrier)(self.cmd_list, 1, &b) };
    }

    fn alloc_srv_table(&mut self, src_res: *mut c_void, src_fmt: u32, aux_res: *mut c_void, aux_fmt: u32) -> Result<D3D12_GPU_DESCRIPTOR_HANDLE, FfiError> {
        if self.srv_cursor + 4 > self.srv_limit { return Err(FfiError::Backend("D3D12 fx SRV descriptor heap exhausted")); }
        let base = self.srv_cursor;
        self.srv_cursor += 4;
        write_tex_srv_raw(self.device, self.srv_cpu_at(base), src_res, src_fmt);
        write_tex_srv_raw(self.device, self.srv_cpu_at(base + 1), aux_res, aux_fmt);
        write_buf_srv_raw(self.device, self.srv_cpu_at(base + 2), self.styles_res, self.styles_first, self.styles_elems, 16);
        write_tex_srv_raw(self.device, self.srv_cpu_at(base + 3), self.ramp_res, self.ramp_fmt);
        Ok(self.srv_gpu_at(base))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_fx(
        &mut self, dst_rtv: D3D12_CPU_DESCRIPTOR_HANDLE, [vw, vh]: [u32; 2], area: [u32; 4],
        pipe: *mut c_void, src_res: *mut c_void, src_fmt: u32, aux_res: *mut c_void, aux_fmt: u32, push: [f32; 8],
    ) -> Result<(), FfiError> {
        let srv = self.alloc_srv_table(src_res, src_fmt, aux_res, aux_fmt)?;
        let vp = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: vw as f32, Height: vh as f32, MinDepth: 0.0, MaxDepth: 1.0 };
        let sc = D3D12_RECT { left: area[0] as i32, top: area[1] as i32, right: (area[0] + area[2]) as i32, bottom: (area[1] + area[3]) as i32 };
        // SAFETY: command list is recording; `dst_rtv` is in RENDER_TARGET state and `src_res`/`aux_res` in PIXEL_SHADER_RESOURCE.
        unsafe {
            let v = &*(*self.cmd_list).lp_vtbl;
            (v.OMSetRenderTargets)(self.cmd_list, 1, &dst_rtv, 0, null());
            (v.RSSetViewports)(self.cmd_list, 1, &vp);
            (v.RSSetScissorRects)(self.cmd_list, 1, &sc);
            (v.SetDescriptorHeaps)(self.cmd_list, 1, &self.srv_heap);
            (v.SetGraphicsRootSignature)(self.cmd_list, self.post_rs);
            (v.SetGraphicsRoot32BitConstants)(self.cmd_list, 0, 8, push.as_ptr().cast(), 0);
            (v.SetGraphicsRootDescriptorTable)(self.cmd_list, 1, srv);
            (v.SetPipelineState)(self.cmd_list, pipe);
            (v.IASetPrimitiveTopology)(self.cmd_list, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            (v.DrawInstanced)(self.cmd_list, 3, 1, 0, 0);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn pass_into_res(
        &mut self, dst_idx: usize, w: u32, h: u32, pipe: *mut c_void,
        src_res: *mut c_void, src_fmt: u32, aux_res: *mut c_void, aux_fmt: u32, push: [f32; 8],
    ) -> Result<(), FfiError> {
        let (dst_res, rtv_slot) = self.pool.targets.targets[dst_idx].item;
        let dst_rtv = self.rtv_at(rtv_slot);
        self.barrier(dst_res, STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET);
        let res = self.draw_fx(dst_rtv, [w, h], [0, 0, w, h], pipe, src_res, src_fmt, aux_res, aux_fmt, push);
        self.barrier(dst_res, STATE_RENDER_TARGET, STATE_PIXEL_SHADER_RESOURCE);
        res
    }

    fn acquire(&mut self, w: u32, h: u32) -> Result<usize, FfiError> {
        self.pool.acquire(self.device, self.rtv_cpu_start, self.rtv_inc, self.rtv_base, w, h)
    }

    pub(crate) fn push_layer(&mut self, layer: GpuLayer) -> Result<(usize, *mut c_void, D3D12_CPU_DESCRIPTOR_HANDLE, [u32; 2]), FfiError> {
        let (rw, rh) = (layer.rect[2].max(1), layer.rect[3].max(1));
        let idx = self.acquire(rw, rh)?;
        let (res, rtv_slot) = self.pool.targets.targets[idx].item;
        let rtv = self.rtv_at(rtv_slot);
        self.barrier(res, STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET);
        Ok((idx, res, rtv, [rw, rh]))
    }

    pub(crate) fn pop_layer(&mut self, layer_idx: usize, layer: GpuLayer, parent: D3d12SavedTarget) -> Result<(), FfiError> {
        let (layer_res, _) = self.pool.targets.targets[layer_idx].item;
        self.barrier(layer_res, STATE_RENDER_TARGET, STATE_PIXEL_SHADER_RESOURCE);
        let effect_ops = self.fx.effect_ops;
        morf_hal_core::effects::pop_layer(&mut D3d12Ops { fx: self, parent }, layer_idx, layer, parent.as_parent_pass(), effect_ops)
    }

    pub(crate) fn backdrop_effect(&mut self, bd: GpuBackdrop, parent: D3d12SavedTarget) -> Result<(), FfiError> {
        let effect_ops = self.fx.effect_ops;
        morf_hal_core::effects::backdrop_effect(&mut D3d12Ops { fx: self, parent }, bd, parent.as_parent_pass(), effect_ops)
    }
}

struct D3d12Ops<'a, 'b> { fx: &'a mut D3d12Fx<'b>, parent: D3d12SavedTarget }

impl EffectOps for D3d12Ops<'_, '_> {
    fn acquire(&mut self, w: u32, h: u32) -> Result<usize, FfiError> { self.fx.acquire(w, h) }
    fn release(&mut self, idx: usize) { self.fx.pool.targets.release(idx); }
    fn pass_into(&mut self, dst: usize, w: u32, h: u32, src: usize, aux: Option<usize>, custom_slot: Option<u32>, push: [f32; 8]) -> Result<(), FfiError> {
        let fmt = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let pipe = match custom_slot {
            Some(slot) => *self.fx.effect_pipes.get(slot as usize).ok_or(FfiError::Backend("effect shader slot out of range"))?,
            None => self.fx.post_pipes[0],
        };
        let sr = self.fx.pool.targets.targets[src].item.0;
        let ar = aux.map_or(self.fx.dummy_tex, |i| self.fx.pool.targets.targets[i].item.0);
        self.fx.pass_into_res(dst, w, h, pipe, sr, fmt, ar, fmt, push)
    }
    fn copy_parent(&mut self, dst: usize, w: u32, h: u32, push: [f32; 8]) -> Result<(), FfiError> {
        let fmt = DXGI_FORMAT_R16G16B16A16_FLOAT;
        self.fx.barrier(self.parent.res, STATE_RENDER_TARGET, STATE_PIXEL_SHADER_RESOURCE);
        let res = self.fx.pass_into_res(dst, w, h, self.fx.post_pipes[0], self.parent.res, self.parent.format, self.fx.dummy_tex, fmt, push);
        self.fx.barrier(self.parent.res, STATE_PIXEL_SHADER_RESOURCE, STATE_RENDER_TARGET);
        res
    }
    fn draw_parent(&mut self, area: [u32; 4], src: usize, aux: Option<usize>, src_over: bool, push: [f32; 8]) -> Result<(), FfiError> {
        let fmt = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let pipe = if src_over { self.fx.post_pipes[2] } else { self.fx.post_pipes[0] };
        let sr = self.fx.pool.targets.targets[src].item.0;
        let ar = aux.map_or(self.fx.dummy_tex, |i| self.fx.pool.targets.targets[i].item.0);
        self.fx.draw_fx(self.parent.rtv, self.parent.pass_extent, area, pipe, sr, fmt, ar, fmt, push)
    }
}
