//! Metal pooled RGBA16F layers, Gaussian mirror backdrop, and built-in/custom effect chains.
//!
//! Used by `MetalDevice` / `MetalTypedExecutor` inside `backend.rs`.

#![cfg(all(target_os = "macos", feature = "metal-ffi"))]

use core::ptr::NonNull;

use morf_hal_core::effects::{
    DEFAULT_FX_POOL_BUDGET_BYTES, EffectOps, GpuBackdrop, GpuFrameEffects, GpuLayer, ParentPass,
    TargetPool,
};
use morf_hal_core::ffi::FfiError;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBuffer, MTLCommandBuffer, MTLDevice, MTLLoadAction, MTLPixelFormat, MTLPrimitiveType,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineState, MTLSamplerState,
    MTLScissorRect as MetalScissorRect, MTLStoreAction, MTLTexture, MTLViewport as MetalViewport,
};

use crate::device::{ActiveRenderEnc, make_tex};

pub(crate) type MtlTex = Retained<ProtocolObject<dyn MTLTexture>>;

const PER_SLOT_FX_BUDGET_BYTES: u64 = DEFAULT_FX_POOL_BUDGET_BYTES / crate::FRAMES_IN_FLIGHT as u64;

/// Persistent pool of RGBA16F render targets owned by `MetalDevice`.
#[derive(Debug)]
pub(crate) struct MetalFxPool {
    pub targets: TargetPool<MtlTex>,
}

impl Default for MetalFxPool {
    fn default() -> Self {
        Self {
            targets: TargetPool::with_budget(PER_SLOT_FX_BUDGET_BYTES),
        }
    }
}

pub(crate) const FX_TARGET_IDLE_FRAMES: u64 = 120;

impl MetalFxPool {
    pub(crate) fn reset_frame(&mut self) {
        self.targets
            .reset_frame_and_evict(FX_TARGET_IDLE_FRAMES, drop);
    }

    pub(crate) fn trim_idle(&mut self) -> usize {
        self.targets.trim_idle(drop)
    }

    pub(crate) fn acquire(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        w: u32,
        h: u32,
    ) -> Result<usize, FfiError> {
        self.targets.acquire(
            w,
            h,
            None,
            "",
            |bw, bh, _| make_tex(device, bw, bh, MTLPixelFormat::RGBA16Float, true),
            drop,
        )
    }

    pub(crate) fn destroy(&mut self) {
        self.targets.drain_with(drop);
    }
}

/// Saved parent target state while drawing inside a nested layer.
#[derive(Debug, Clone)]
pub(crate) struct MetalSavedTarget {
    pub tex: Retained<ProtocolObject<dyn MTLTexture>>,
    pub pass_extent: [u32; 2],
    pub origin: [u32; 2],
    pub scissor: MetalScissorRect,
}

impl MetalSavedTarget {
    fn as_parent_pass(&self) -> ParentPass {
        ParentPass {
            pass_extent: self.pass_extent,
            origin: self.origin,
            scissor: [
                self.scissor.x as u32,
                self.scissor.y as u32,
                self.scissor.width as u32,
                self.scissor.height as u32,
            ],
        }
    }
}

/// Borrowed per-frame Metal resources needed to execute `PushLayer`, `PopLayer`, and `BackdropBlur`.
#[derive(Debug)]
pub(crate) struct MetalFx<'a> {
    pub device: &'a ProtocolObject<dyn MTLDevice>,
    pub cb: &'a ProtocolObject<dyn MTLCommandBuffer>,
    pub pool: &'a mut MetalFxPool,
    /// `[opaque, additive, src_over]` post pipelines (`post_vs` + `post_fs`).
    pub post_pipes: [Option<&'a ProtocolObject<dyn MTLRenderPipelineState>>; 3],
    pub effect_pipes: &'a [Retained<ProtocolObject<dyn MTLRenderPipelineState>>],
    pub staging_buf: Option<&'a ProtocolObject<dyn MTLBuffer>>,
    pub styles_off: usize,
    pub sampler: &'a ProtocolObject<dyn MTLSamplerState>,
    pub ramp_tex: &'a ProtocolObject<dyn MTLTexture>,
    pub dummy_tex: &'a ProtocolObject<dyn MTLTexture>,
    pub fx: GpuFrameEffects<'a>,
}

impl MetalFx<'_> {
    #[allow(clippy::too_many_arguments)]
    fn draw_fx(
        &self,
        dst_tex: &ProtocolObject<dyn MTLTexture>,
        [vw, vh]: [u32; 2],
        area: [u32; 4],
        load: bool,
        pipe: &ProtocolObject<dyn MTLRenderPipelineState>,
        src_tex: &ProtocolObject<dyn MTLTexture>,
        aux_tex: &ProtocolObject<dyn MTLTexture>,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        autoreleasepool(|_| {
            let rpd = MTLRenderPassDescriptor::renderPassDescriptor();
            // SAFETY: color attachment index 0 is always valid on `MTLRenderPassDescriptor`.
            let att0 = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
            att0.setTexture(Some(dst_tex));
            att0.setLoadAction(if load {
                MTLLoadAction::Load
            } else {
                MTLLoadAction::DontCare
            });
            att0.setStoreAction(MTLStoreAction::Store);
            let enc = ActiveRenderEnc::new(
                self.cb
                    .renderCommandEncoderWithDescriptor(&rpd)
                    .ok_or(FfiError::Backend("Metal fx render encoder failed"))?,
            );
            enc.setViewport(MetalViewport {
                originX: 0.0,
                originY: 0.0,
                width: f64::from(vw),
                height: f64::from(vh),
                znear: 0.0,
                zfar: 1.0,
            });
            enc.setScissorRect(MetalScissorRect {
                x: area[0] as usize,
                y: area[1] as usize,
                width: area[2] as usize,
                height: area[3] as usize,
            });
            enc.setRenderPipelineState(pipe);
            // SAFETY: `push` is a 32-byte `[f32; 8]` copied immediately by Metal into the command encoder.
            unsafe {
                enc.setFragmentBytes_length_atIndex(
                    NonNull::from(&push).cast(),
                    core::mem::size_of_val(&push),
                    0,
                );
            }
            if let Some(staging_buf) = self.staging_buf {
                // SAFETY: `staging_buf` outlives the command buffer and `styles_off` is within capacity.
                unsafe {
                    enc.setFragmentBuffer_offset_atIndex(Some(staging_buf), self.styles_off, 1);
                }
            }
            // SAFETY: all bound textures and sampler outlive the command buffer; triangle draw uses 3 vertices.
            unsafe {
                enc.setFragmentTexture_atIndex(Some(src_tex), 0);
                enc.setFragmentTexture_atIndex(Some(aux_tex), 1);
                enc.setFragmentTexture_atIndex(Some(self.ramp_tex), 2);
                enc.setFragmentSamplerState_atIndex(Some(self.sampler), 0);
                enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
            }
            enc.end();
            Ok(())
        })
    }

    pub(crate) fn push_layer(
        &mut self,
        layer: GpuLayer,
    ) -> Result<(usize, MtlTex, [u32; 2]), FfiError> {
        let (rw, rh) = (layer.rect[2].max(1), layer.rect[3].max(1));
        let idx = self.pool.acquire(self.device, rw, rh)?;
        Ok((idx, self.pool.targets.targets[idx].item.clone(), [rw, rh]))
    }

    pub(crate) fn pop_layer(
        &mut self,
        layer_idx: usize,
        layer: GpuLayer,
        parent: &MetalSavedTarget,
    ) -> Result<(), FfiError> {
        let effect_ops = self.fx.effect_ops;
        let parent_pass = parent.as_parent_pass();
        morf_hal_core::effects::pop_layer(
            &mut MetalOps { fx: self, parent },
            layer_idx,
            layer,
            parent_pass,
            effect_ops,
        )
    }

    pub(crate) fn backdrop_effect(
        &mut self,
        bd: GpuBackdrop,
        parent: &MetalSavedTarget,
    ) -> Result<(), FfiError> {
        let effect_ops = self.fx.effect_ops;
        let parent_pass = parent.as_parent_pass();
        morf_hal_core::effects::backdrop_effect(
            &mut MetalOps { fx: self, parent },
            bd,
            parent_pass,
            effect_ops,
        )
    }
}

struct MetalOps<'a, 'b> {
    fx: &'a mut MetalFx<'b>,
    parent: &'a MetalSavedTarget,
}

impl EffectOps for MetalOps<'_, '_> {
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
        custom_slot: Option<u32>,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let fx: &MetalFx<'_> = self.fx;
        let pipe: &ProtocolObject<dyn MTLRenderPipelineState> = match custom_slot {
            Some(slot) => fx
                .effect_pipes
                .get(slot as usize)
                .map(|p| &**p)
                .ok_or(FfiError::Backend("effect shader slot out of range"))?,
            None => fx.post_pipes[0].ok_or(FfiError::Backend("Metal post pipeline missing"))?,
        };
        let dt: &ProtocolObject<dyn MTLTexture> = &fx.pool.targets.targets[dst].item;
        let st: &ProtocolObject<dyn MTLTexture> = &fx.pool.targets.targets[src].item;
        let at: &ProtocolObject<dyn MTLTexture> =
            aux.map_or(fx.dummy_tex, |i| &*fx.pool.targets.targets[i].item);
        fx.draw_fx(dt, [w, h], [0, 0, w, h], false, pipe, st, at, push)
    }

    fn copy_parent(&mut self, dst: usize, w: u32, h: u32, push: [f32; 8]) -> Result<(), FfiError> {
        let fx: &MetalFx<'_> = self.fx;
        let pipe = fx.post_pipes[0].ok_or(FfiError::Backend("Metal post pipeline missing"))?;
        let dt: &ProtocolObject<dyn MTLTexture> = &fx.pool.targets.targets[dst].item;
        fx.draw_fx(
            dt,
            [w, h],
            [0, 0, w, h],
            false,
            pipe,
            &self.parent.tex,
            fx.dummy_tex,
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
        let fx: &MetalFx<'_> = self.fx;
        let pipe = if src_over {
            fx.post_pipes[2]
        } else {
            fx.post_pipes[0]
        }
        .ok_or(FfiError::Backend("Metal post pipeline missing"))?;
        let st: &ProtocolObject<dyn MTLTexture> = &fx.pool.targets.targets[src].item;
        let at: &ProtocolObject<dyn MTLTexture> =
            aux.map_or(fx.dummy_tex, |i| &*fx.pool.targets.targets[i].item);
        fx.draw_fx(
            &self.parent.tex,
            self.parent.pass_extent,
            area,
            true,
            pipe,
            st,
            at,
            push,
        )
    }
}
