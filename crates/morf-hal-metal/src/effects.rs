//! Metal pooled RGBA16F layers, Gaussian mirror backdrop, and built-in/custom effect chains.
//!
//! Used by `MetalDevice` / `MetalFfiExecutor` inside `backend.rs`.

#![cfg(all(target_os = "macos", feature = "metal-ffi"))]

use core::ffi::c_void;
use morf_hal_core::effects::{EffectOps, GpuBackdrop, GpuFrameEffects, GpuLayer, ParentPass, TargetPool};
use morf_hal_core::ffi::FfiError;

use crate::{Id, MTLScissorRect, MTLViewport, MTL_PRIMITIVE_TYPE_TRIANGLE, Sel, objc_getClass, sel_register};
use crate::device::{FMT_RGBA16F, make_tex, release};

macro_rules! objc_send {
    ($obj:expr, $sel:expr, $ty:ty $(, $arg:expr)*) => {{
        if ($obj).is_null() { Err(FfiError::Backend("null Metal object")) } else {
            // SAFETY: `$ty` matches the Objective-C selector `$sel`; `$obj` is non-null.
            let f: $ty = unsafe { core::mem::transmute(crate::objc_msgSend as *const c_void) };
            // SAFETY: receiver and arguments match `$ty` by construction.
            unsafe { f($obj, $sel $(, $arg)*) };
            Ok::<(), FfiError>(())
        }
    }};
}
macro_rules! objc_ret {
    ($obj:expr, $sel:expr, $ty:ty $(, $arg:expr)*) => {{
        let obj = $obj;
        let sel = $sel;
        // SAFETY: `$ty` matches the Objective-C selector `$sel`.
        let f: $ty = unsafe { core::mem::transmute(crate::objc_msgSend as *const c_void) };
        // SAFETY: receiver and arguments match `$ty` by construction.
        unsafe { f(obj, sel $(, $arg)*) }
    }};
}

/// Persistent pool of RGBA16F render targets owned by `MetalDevice`.
#[derive(Debug, Default)]
pub(crate) struct MetalFxPool {
    pub targets: TargetPool<Id>,
}

impl MetalFxPool {
    pub(crate) fn reset_frame(&mut self) { self.targets.reset_frame(); }

    pub(crate) fn acquire(&mut self, device: Id, w: u32, h: u32) -> Result<usize, FfiError> {
        self.targets.acquire(w, h, None, "", |bw, bh, _| make_tex(device, bw, bh, FMT_RGBA16F, true))
    }

    pub(crate) fn destroy(&mut self) { self.targets.drain_with(release); }
}

/// Saved parent target state while drawing inside a nested layer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MetalSavedTarget {
    pub tex: Id,
    pub pass_extent: [u32; 2],
    pub origin: [u32; 2],
    pub scissor: MTLScissorRect,
}

impl MetalSavedTarget {
    fn as_parent_pass(self) -> ParentPass {
        ParentPass {
            pass_extent: self.pass_extent,
            origin: self.origin,
            scissor: [self.scissor.x as u32, self.scissor.y as u32, self.scissor.width as u32, self.scissor.height as u32],
        }
    }
}

/// Borrowed per-frame Metal resources needed to execute `PushLayer`, `PopLayer`, and `BackdropBlur`.
#[derive(Debug)]
pub(crate) struct MetalFx<'a> {
    pub device: Id,
    pub cb: Id,
    pub pool: &'a mut MetalFxPool,
    /// `[opaque, additive, src_over]` post pipelines (`post_vs` + `post_fs`).
    pub post_pipes: [Id; 3],
    pub effect_pipes: &'a [Id],
    pub staging_buf: Id,
    pub styles_off: usize,
    pub sampler: Id,
    pub ramp_tex: Id,
    pub dummy_tex: Id,
    pub fx: GpuFrameEffects<'a>,
}

impl MetalFx<'_> {
    #[allow(clippy::too_many_arguments)]
    fn draw_fx(&self, dst_tex: Id, [vw, vh]: [u32; 2], area: [u32; 4], load: bool, pipe: Id, src_tex: Id, aux_tex: Id, push: [f32; 8]) -> Result<(), FfiError> {
        // SAFETY: `MTLRenderPassDescriptor` is a standard Metal class.
        let rpd = objc_ret!(unsafe { objc_getClass(c"MTLRenderPassDescriptor".as_ptr()) }, sel_register(c"renderPassDescriptor"), unsafe extern "C" fn(Id, Sel) -> Id);
        let atts = objc_ret!(rpd, sel_register(c"colorAttachments"), unsafe extern "C" fn(Id, Sel) -> Id);
        let att0 = objc_ret!(atts, sel_register(c"objectAtIndexedSubscript:"), unsafe extern "C" fn(Id, Sel, usize) -> Id, 0usize);
        objc_send!(att0, sel_register(c"setTexture:"), unsafe extern "C" fn(Id, Sel, Id), dst_tex)?;
        objc_send!(att0, sel_register(c"setLoadAction:"), unsafe extern "C" fn(Id, Sel, usize), if load { 1usize } else { 0usize })?;
        objc_send!(att0, sel_register(c"setStoreAction:"), unsafe extern "C" fn(Id, Sel, usize), 1usize)?;
        let enc = objc_ret!(self.cb, sel_register(c"renderCommandEncoderWithDescriptor:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, rpd);
        if enc.is_null() { return Err(FfiError::Backend("Metal fx render encoder failed")); }
        let vp = MTLViewport { origin_x: 0.0, origin_y: 0.0, width: f64::from(vw), height: f64::from(vh), znear: 0.0, zfar: 1.0 };
        let sc = MTLScissorRect { x: area[0] as usize, y: area[1] as usize, width: area[2] as usize, height: area[3] as usize };
        objc_send!(enc, sel_register(c"setViewport:"), unsafe extern "C" fn(Id, Sel, MTLViewport), vp)?;
        objc_send!(enc, sel_register(c"setScissorRect:"), unsafe extern "C" fn(Id, Sel, MTLScissorRect), sc)?;
        objc_send!(enc, sel_register(c"setRenderPipelineState:"), unsafe extern "C" fn(Id, Sel, Id), pipe)?;
        objc_send!(enc, sel_register(c"setFragmentBytes:length:atIndex:"), unsafe extern "C" fn(Id, Sel, *const c_void, usize, usize), push.as_ptr().cast(), 32usize, 0usize)?;
        if !self.staging_buf.is_null() {
            objc_send!(enc, sel_register(c"setFragmentBuffer:offset:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize, usize), self.staging_buf, self.styles_off, 1usize)?;
        }
        objc_send!(enc, sel_register(c"setFragmentTexture:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), src_tex, 0usize)?;
        objc_send!(enc, sel_register(c"setFragmentTexture:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), aux_tex, 1usize)?;
        objc_send!(enc, sel_register(c"setFragmentTexture:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), self.ramp_tex, 2usize)?;
        objc_send!(enc, sel_register(c"setFragmentSamplerState:atIndex:"), unsafe extern "C" fn(Id, Sel, Id, usize), self.sampler, 0usize)?;
        objc_send!(enc, sel_register(c"drawPrimitives:vertexStart:vertexCount:"), unsafe extern "C" fn(Id, Sel, usize, usize, usize), MTL_PRIMITIVE_TYPE_TRIANGLE, 0usize, 3usize)?;
        objc_send!(enc, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))
    }

    pub(crate) fn push_layer(&mut self, layer: GpuLayer) -> Result<(usize, Id, [u32; 2]), FfiError> {
        let (rw, rh) = (layer.rect[2].max(1), layer.rect[3].max(1));
        let idx = self.pool.acquire(self.device, rw, rh)?;
        Ok((idx, self.pool.targets.targets[idx].item, [rw, rh]))
    }

    pub(crate) fn pop_layer(&mut self, layer_idx: usize, layer: GpuLayer, parent: MetalSavedTarget) -> Result<(), FfiError> {
        let effect_ops = self.fx.effect_ops;
        morf_hal_core::effects::pop_layer(&mut MetalOps { fx: self, parent }, layer_idx, layer, parent.as_parent_pass(), effect_ops)
    }

    pub(crate) fn backdrop_effect(&mut self, bd: GpuBackdrop, parent: MetalSavedTarget) -> Result<(), FfiError> {
        let effect_ops = self.fx.effect_ops;
        morf_hal_core::effects::backdrop_effect(&mut MetalOps { fx: self, parent }, bd, parent.as_parent_pass(), effect_ops)
    }
}

struct MetalOps<'a, 'b> { fx: &'a mut MetalFx<'b>, parent: MetalSavedTarget }

impl EffectOps for MetalOps<'_, '_> {
    fn acquire(&mut self, w: u32, h: u32) -> Result<usize, FfiError> { self.fx.pool.acquire(self.fx.device, w, h) }
    fn release(&mut self, idx: usize) { self.fx.pool.targets.release(idx); }
    fn pass_into(&mut self, dst: usize, w: u32, h: u32, src: usize, aux: Option<usize>, custom_slot: Option<u32>, push: [f32; 8]) -> Result<(), FfiError> {
        let pipe = match custom_slot {
            Some(slot) => *self.fx.effect_pipes.get(slot as usize).ok_or(FfiError::Backend("effect shader slot out of range"))?,
            None => self.fx.post_pipes[0],
        };
        let dt = self.fx.pool.targets.targets[dst].item;
        let st = self.fx.pool.targets.targets[src].item;
        let at = aux.map_or(self.fx.dummy_tex, |i| self.fx.pool.targets.targets[i].item);
        self.fx.draw_fx(dt, [w, h], [0, 0, w, h], false, pipe, st, at, push)
    }
    fn copy_parent(&mut self, dst: usize, w: u32, h: u32, push: [f32; 8]) -> Result<(), FfiError> {
        let dt = self.fx.pool.targets.targets[dst].item;
        self.fx.draw_fx(dt, [w, h], [0, 0, w, h], false, self.fx.post_pipes[0], self.parent.tex, self.fx.dummy_tex, push)
    }
    fn draw_parent(&mut self, area: [u32; 4], src: usize, aux: Option<usize>, src_over: bool, push: [f32; 8]) -> Result<(), FfiError> {
        let pipe = if src_over { self.fx.post_pipes[2] } else { self.fx.post_pipes[0] };
        let st = self.fx.pool.targets.targets[src].item;
        let at = aux.map_or(self.fx.dummy_tex, |i| self.fx.pool.targets.targets[i].item);
        self.fx.draw_fx(self.parent.tex, self.parent.pass_extent, area, true, pipe, st, at, push)
    }
}
