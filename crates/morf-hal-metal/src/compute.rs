//! Metal (`MTLComputeCommandEncoder`) generic zero-readback GPU compute executor.
//!
//! Binds application-supplied MSL compute kernels (`MTLComputePipelineState`), persistent
//! `MTLStorageModePrivate` storage buffers (`[[buffer(0..15)]]`), storage-capable `Rgba8Unorm`
//! atlas textures (`[[texture(0..15)]]`), and opaque push constants (`[[buffer(30)]]` via
//! `setBytes:length:atIndex:`). Queued operations execute inline on the next graphics
//! `MTLCommandBuffer` with zero extra submits or fence stalls.

#![cfg(all(target_os = "macos", feature = "metal-ffi"))]

use core::ptr::{NonNull, null_mut};
use std::collections::BTreeMap;

use morf_hal_core::atlas::AtlasTextureDesc;
use morf_hal_core::compute::{
    ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc, ComputeBufferId,
    ComputeCapability, ComputeDispatch, ComputeOp, ComputePipelineDesc, ComputePipelineId,
    MAX_COMPUTE_BINDINGS, MAX_COMPUTE_PUSH_BYTES,
};
use morf_hal_core::ffi::FfiError;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::sel;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandQueue,
    MTLComputeCommandEncoder, MTLComputePipelineState, MTLDevice, MTLLibrary, MTLPixelFormat,
    MTLResourceOptions, MTLSize as MetalSize, MTLTexture, MTLTextureUsage,
};

use crate::device::{
    ActiveBlitEnc, ActiveComputeEnc, compile_lib, handle_cb_error, log_ns_error,
    make_tex_with_usage,
};
use crate::{FRAMES_IN_FLIGHT, compute_workgroup_limits};
use morf_hal_core::resilience::GpuErrorClass;

const SSBO_OFFSET_ALIGN: u64 = 256;
const MAX_SLOT_DISPATCHES: usize = 128;
const DEFAULT_STAGING_SLOT_BYTES: usize = 4 * 1024 * 1024;
const DUMMY_BUF_BYTES: usize = 16;
/// Metal buffer index reserved for compute push constants (`setBytes:length:atIndex:`).
const METAL_PUSH_BUFFER_INDEX: usize = 30;

/// Queries Metal compute capability including real `maxThreadsPerThreadgroup`.
pub(crate) fn query_compute_capability(
    device: &ProtocolObject<dyn MTLDevice>,
) -> ComputeCapability {
    let max_tg_mem = if device.respondsToSelector(sel!(maxThreadgroupMemoryLength)) {
        device.maxThreadgroupMemoryLength()
    } else {
        32_768
    };
    let max_buf = if device.respondsToSelector(sel!(maxBufferLength)) {
        device.maxBufferLength()
    } else {
        256 << 20
    };
    let (max_workgroup_size, max_workgroup_invocations) =
        if device.respondsToSelector(sel!(maxThreadsPerThreadgroup)) {
            let sz = device.maxThreadsPerThreadgroup();
            compute_workgroup_limits(sz.width, sz.height, sz.depth)
        } else {
            ([512, 512, 512], 512)
        };
    let max_shared = u32::try_from(max_tg_mem).unwrap_or(u32::MAX);
    let max_storage = u32::try_from(max_buf).unwrap_or(u32::MAX);
    ComputeCapability {
        supported: max_shared >= 16_384,
        max_shared_memory_bytes: max_shared,
        max_workgroup_invocations,
        max_workgroup_size,
        max_workgroup_count: [65_535, 65_535, 65_535],
        max_storage_buffer_range: max_storage,
    }
}

#[derive(Debug)]
struct MetalComputePipeline {
    pso: Retained<ProtocolObject<dyn MTLComputePipelineState>>,
    workgroup_size: [u32; 3],
    push_constant_size: u32,
    bindings: Vec<ComputeBindingDesc>,
}

#[derive(Debug)]
struct MetalComputeBuffer {
    buf: Retained<ProtocolObject<dyn MTLBuffer>>,
    capacity: usize,
}

#[derive(Debug)]
struct MetalComputeStagingSlot {
    buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
    ptr: *mut u8,
    capacity: usize,
}

impl Default for MetalComputeStagingSlot {
    fn default() -> Self {
        Self {
            buf: None,
            ptr: null_mut(),
            capacity: 0,
        }
    }
}

impl MetalComputeStagingSlot {
    fn ensure(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        needed: usize,
    ) -> Result<(), FfiError> {
        let target = needed.max(DEFAULT_STAGING_SLOT_BYTES);
        if self.capacity >= target && self.buf.is_some() {
            return Ok(());
        }
        let cap = target.next_power_of_two().max(DEFAULT_STAGING_SLOT_BYTES);
        let buf = device
            .newBufferWithLength_options(cap, MTLResourceOptions::StorageModeShared)
            .ok_or(FfiError::Backend(
                "Metal compute staging allocation failed (out of memory)",
            ))?;
        let ptr = buf.contents().as_ptr().cast::<u8>();
        self.buf = Some(buf);
        self.ptr = ptr;
        self.capacity = cap;
        Ok(())
    }

    fn release(&mut self) {
        *self = Self::default();
    }
}

#[inline]
fn align_up(v: usize, align: usize) -> Option<usize> {
    let rem = v % align;
    if rem == 0 {
        Some(v)
    } else {
        v.checked_add(align - rem)
    }
}

#[derive(Debug)]
pub(crate) struct MetalComputeState {
    cap: ComputeCapability,
    pipelines: BTreeMap<ComputePipelineId, MetalComputePipeline>,
    buffers: BTreeMap<ComputeBufferId, MetalComputeBuffer>,
    slots: [MetalComputeStagingSlot; FRAMES_IN_FLIGHT],
    dummy_buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
    dummy_tex: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
    pending: Vec<ComputeOp>,
}

impl MetalComputeState {
    pub(crate) fn new(device: &ProtocolObject<dyn MTLDevice>) -> Self {
        Self {
            cap: query_compute_capability(device),
            pipelines: BTreeMap::new(),
            buffers: BTreeMap::new(),
            slots: core::array::from_fn(|_| MetalComputeStagingSlot::default()),
            dummy_buf: None,
            dummy_tex: None,
            pending: Vec::new(),
        }
    }

    #[must_use]
    pub(crate) const fn capability(&self) -> ComputeCapability {
        self.cap
    }

    #[must_use]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pending.clear();
    }

    #[must_use]
    pub(crate) fn buffer_bytes(&self) -> (usize, usize) {
        let dev: usize = self.buffers.values().map(|b| b.capacity).sum();
        let stg: usize = self.slots.iter().map(|s| s.capacity).sum();
        (dev, stg)
    }

    #[must_use]
    pub(crate) fn has_pipeline(&self, id: ComputePipelineId) -> bool {
        self.pipelines.contains_key(&id)
    }

    #[must_use]
    pub(crate) fn has_buffer(&self, id: ComputeBufferId) -> bool {
        self.buffers.contains_key(&id)
    }

    fn ensure_dummies(&mut self, device: &ProtocolObject<dyn MTLDevice>) -> Result<(), FfiError> {
        if self.dummy_buf.is_none() {
            let buf = device
                .newBufferWithLength_options(
                    DUMMY_BUF_BYTES,
                    MTLResourceOptions::StorageModePrivate,
                )
                .ok_or(FfiError::Backend(
                    "Metal compute dummy buffer allocation failed (out of memory)",
                ))?;
            self.dummy_buf = Some(buf);
        }
        if self.dummy_tex.is_none() {
            let usage = MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite;
            self.dummy_tex = Some(make_tex_with_usage(
                device,
                1,
                1,
                MTLPixelFormat::RGBA8Unorm,
                usage,
            )?);
        }
        Ok(())
    }

    pub(crate) fn register_pipeline(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        desc: ComputePipelineDesc,
    ) -> Result<(), FfiError> {
        autoreleasepool(|_| {
            desc.validate()?;
            let msl = desc.msl.as_deref().ok_or(FfiError::Backend(
                "compute pipeline missing Metal MSL source",
            ))?;
            if desc.workgroup_size.contains(&0) {
                return Err(FfiError::Backend(
                    "Metal compute pipeline requires non-zero workgroup_size",
                ));
            }
            let wg_inv = u64::from(desc.workgroup_size[0])
                .saturating_mul(u64::from(desc.workgroup_size[1]))
                .saturating_mul(u64::from(desc.workgroup_size[2]));
            if wg_inv > u64::from(self.cap.max_workgroup_invocations)
                || desc.workgroup_size[0] > self.cap.max_workgroup_size[0]
                || desc.workgroup_size[1] > self.cap.max_workgroup_size[1]
                || desc.workgroup_size[2] > self.cap.max_workgroup_size[2]
            {
                return Err(FfiError::Backend(
                    "Metal compute workgroup_size exceeds device limit",
                ));
            }
            for b in &desc.bindings {
                if (b.binding as usize) >= MAX_COMPUTE_BINDINGS {
                    return Err(FfiError::Backend(
                        "compute binding index exceeds MAX_COMPUTE_BINDINGS",
                    ));
                }
            }
            let lib = compile_lib(device, msl)?;
            let entry = NSString::from_str(desc.resolved_msl_entry_point());
            let func = lib.newFunctionWithName(&entry).ok_or(FfiError::Backend(
                "Metal compute entry point missing in MSL library",
            ))?;
            let pso = device
                .newComputePipelineStateWithFunction_error(&func)
                .map_err(|err| {
                    log_ns_error("newComputePipelineStateWithFunction:error: failed", &err);
                    FfiError::Backend("Metal compute pipeline state creation failed")
                })?;
            let max_threads = pso.maxTotalThreadsPerThreadgroup();
            if max_threads > 0 && wg_inv > max_threads as u64 {
                return Err(FfiError::Backend(
                    "Metal compute workgroup exceeds pipeline maxTotalThreadsPerThreadgroup",
                ));
            }
            let pipe = MetalComputePipeline {
                pso,
                workgroup_size: desc.workgroup_size,
                push_constant_size: desc.push_constant_size,
                bindings: desc.bindings,
            };
            self.pipelines.insert(desc.id, pipe);
            Ok(())
        })
    }

    pub(crate) fn destroy_pipeline(&mut self, id: ComputePipelineId) {
        self.pipelines.remove(&id);
    }

    pub(crate) fn create_buffer(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        desc: ComputeBufferDesc,
    ) -> Result<(), FfiError> {
        autoreleasepool(|_| {
            desc.validate(self.cap.max_storage_buffer_range)?;
            let cap = usize::try_from(desc.size)
                .map_err(|_| FfiError::Backend("compute buffer size overflow"))?;
            let buf = device
                .newBufferWithLength_options(cap, MTLResourceOptions::StorageModePrivate)
                .ok_or(FfiError::Backend(
                    "Metal compute buffer allocation failed (out of memory)",
                ))?;
            self.buffers
                .insert(desc.id, MetalComputeBuffer { buf, capacity: cap });
            Ok(())
        })
    }

    pub(crate) fn destroy_buffer(&mut self, id: ComputeBufferId) {
        self.buffers.remove(&id);
    }

    pub(crate) fn push_pending(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        if matches!(op, ComputeOp::Dispatch(_)) {
            let count = self
                .pending
                .iter()
                .filter(|p| matches!(p, ComputeOp::Dispatch(_)))
                .count();
            if count >= MAX_SLOT_DISPATCHES {
                return Err(FfiError::Backend(
                    "exceeded maximum compute dispatches per frame slot",
                ));
            }
        }
        self.pending.push(op);
        Ok(())
    }

    pub(crate) fn take_pending(&mut self) -> Vec<ComputeOp> {
        core::mem::take(&mut self.pending)
    }

    /// Validates, stages uploads into slot `k`, and encodes all non-management compute ops onto `cb`.
    pub(crate) fn encode_batch(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        slot_k: usize,
        atlases: &[(Retained<ProtocolObject<dyn MTLTexture>>, AtlasTextureDesc)],
        ops: &[ComputeOp],
    ) -> Result<(), FfiError> {
        if ops.is_empty() {
            return Ok(());
        }
        autoreleasepool(|_| {
            let max_wg = self.cap.max_workgroup_count;
            let mut total_staging_bytes = 0usize;
            let mut dispatch_count = 0usize;

            for op in ops {
                match op {
                    ComputeOp::UploadBuffer(up) => {
                        let buf = self
                            .buffers
                            .get(&up.buffer)
                            .ok_or(FfiError::Backend("unknown compute buffer"))?;
                        if !up.dst_offset.is_multiple_of(4) {
                            return Err(FfiError::Backend(
                                "compute buffer upload offset must be 4-byte aligned",
                            ));
                        }
                        let end = usize::try_from(up.dst_offset)
                            .ok()
                            .and_then(|o| o.checked_add(up.data.len()))
                            .ok_or(FfiError::UploadOutOfBounds {
                                offset: up.dst_offset as usize,
                                len: up.data.len(),
                                capacity: buf.capacity,
                            })?;
                        if end > buf.capacity {
                            return Err(FfiError::UploadOutOfBounds {
                                offset: up.dst_offset as usize,
                                len: up.data.len(),
                                capacity: buf.capacity,
                            });
                        }
                        if !up.data.is_empty() {
                            let aligned = align_up(total_staging_bytes, 8)
                                .ok_or(FfiError::Backend("compute staging offset overflow"))?;
                            total_staging_bytes = aligned
                                .checked_add(up.data.len())
                                .ok_or(FfiError::Backend("compute staging size overflow"))?;
                        }
                    }
                    ComputeOp::Dispatch(d) => {
                        dispatch_count += 1;
                        self.validate_dispatch(atlases, d, max_wg)?;
                    }
                    _ => {
                        return Err(FfiError::Backend(
                            "unexpected management op inside compute batch",
                        ));
                    }
                }
            }
            if dispatch_count > MAX_SLOT_DISPATCHES {
                return Err(FfiError::Backend(
                    "exceeded maximum compute dispatches per frame slot",
                ));
            }

            self.ensure_dummies(device)?;
            if total_staging_bytes > 0 {
                self.slots[slot_k].ensure(device, total_staging_bytes)?;
            }

            let mut staging_used = 0usize;

            // Coalesce consecutive UploadBuffers into one blit encoder and consecutive Dispatches
            // into one serial compute encoder (zero redundant encoder transitions).
            let mut idx = 0usize;
            while idx < ops.len() {
                if matches!(ops[idx], ComputeOp::UploadBuffer(_)) {
                    let mut blit: Option<ActiveBlitEnc> = None;
                    while idx < ops.len() {
                        let ComputeOp::UploadBuffer(up) = &ops[idx] else {
                            break;
                        };
                        idx += 1;
                        if up.data.is_empty() {
                            continue;
                        }
                        let blit_enc = match blit.as_deref() {
                            Some(enc) => enc,
                            None => {
                                let created = ActiveBlitEnc::new(cb.blitCommandEncoder().ok_or(
                                    FfiError::Backend("Metal compute blitCommandEncoder failed"),
                                )?);
                                blit = Some(created);
                                blit.as_deref().ok_or(FfiError::Backend(
                                    "Metal compute blitCommandEncoder failed",
                                ))?
                            }
                        };
                        let staging_buf = self.slots[slot_k]
                            .buf
                            .as_deref()
                            .ok_or(FfiError::Backend("Metal compute staging buffer missing"))?;
                        let staging_ptr = self.slots[slot_k].ptr;
                        let src_off = align_up(staging_used, 8)
                            .ok_or(FfiError::Backend("compute staging offset overflow"))?;
                        // SAFETY: `src_off + up.data.len() <= total_staging_bytes <= slot.capacity`.
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                up.data.as_ptr(),
                                staging_ptr.add(src_off),
                                up.data.len(),
                            );
                        }
                        staging_used = src_off + up.data.len();
                        let dst_buf = &*self.buffers[&up.buffer].buf;
                        // SAFETY: source and destination ranges were validated above and both buffers outlive `cb`.
                        unsafe {
                            blit_enc.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                                staging_buf,
                                src_off,
                                dst_buf,
                                up.dst_offset as usize,
                                up.data.len(),
                            );
                        }
                    }
                    if let Some(blit_enc) = blit {
                        blit_enc.end();
                    }
                } else {
                    let enc = ActiveComputeEnc::new(
                        cb.computeCommandEncoder()
                            .ok_or(FfiError::Backend("Metal computeCommandEncoder failed"))?,
                    );
                    while idx < ops.len() {
                        let ComputeOp::Dispatch(d) = &ops[idx] else {
                            break;
                        };
                        idx += 1;
                        self.encode_dispatch(&enc, atlases, d)?;
                    }
                    enc.end();
                }
            }
            Ok(())
        })
    }

    fn validate_dispatch(
        &self,
        atlases: &[(Retained<ProtocolObject<dyn MTLTexture>>, AtlasTextureDesc)],
        d: &ComputeDispatch,
        max_wg: [u32; 3],
    ) -> Result<(), FfiError> {
        let rp = self
            .pipelines
            .get(&d.pipeline)
            .ok_or(FfiError::Backend("unknown compute pipeline"))?;
        if d.workgroups.contains(&0)
            || d.workgroups[0] > max_wg[0]
            || d.workgroups[1] > max_wg[1]
            || d.workgroups[2] > max_wg[2]
        {
            return Err(FfiError::Backend("invalid compute workgroup count"));
        }
        if d.push_constants.len() > rp.push_constant_size as usize
            || !d.push_constants.len().is_multiple_of(4)
        {
            return Err(FfiError::Backend("invalid compute push-constant payload"));
        }
        for b in &d.bindings {
            match *b {
                ComputeBinding::StorageBuffer {
                    binding,
                    buffer,
                    offset,
                    size,
                    ..
                } => {
                    if !rp.bindings.iter().any(|rb| {
                        rb.binding == binding && rb.kind == ComputeBindingKind::StorageBuffer
                    }) {
                        return Err(FfiError::Backend(
                            "storage buffer binding not declared in pipeline",
                        ));
                    }
                    let mb = self
                        .buffers
                        .get(&buffer)
                        .ok_or(FfiError::Backend("unknown compute buffer"))?;
                    if !offset.is_multiple_of(SSBO_OFFSET_ALIGN) {
                        return Err(FfiError::Backend(
                            "storage buffer binding offset must be 256-byte aligned",
                        ));
                    }
                    let off_u = usize::try_from(offset)
                        .map_err(|_| FfiError::Backend("buffer offset overflow"))?;
                    let eff_sz = if size == 0 {
                        mb.capacity
                            .checked_sub(off_u)
                            .ok_or(FfiError::UploadOutOfBounds {
                                offset: off_u,
                                len: 0,
                                capacity: mb.capacity,
                            })?
                    } else {
                        usize::try_from(size)
                            .map_err(|_| FfiError::Backend("buffer size overflow"))?
                    };
                    if eff_sz == 0 || off_u.checked_add(eff_sz).is_none_or(|e| e > mb.capacity) {
                        return Err(FfiError::UploadOutOfBounds {
                            offset: off_u,
                            len: eff_sz,
                            capacity: mb.capacity,
                        });
                    }
                }
                ComputeBinding::StorageImage { binding, atlas } => {
                    if !rp.bindings.iter().any(|rb| {
                        rb.binding == binding && rb.kind == ComputeBindingKind::StorageImage
                    }) {
                        return Err(FfiError::Backend(
                            "storage image binding not declared in pipeline",
                        ));
                    }
                    let desc = atlases
                        .iter()
                        .find(|(_, d)| d.id == atlas)
                        .map(|(_, d)| *d)
                        .ok_or(FfiError::UnknownAtlas(atlas))?;
                    if !desc.storage || !desc.format.supports_storage_image() {
                        return Err(FfiError::AtlasFormatMismatch(atlas));
                    }
                }
            }
        }
        Ok(())
    }

    fn encode_dispatch(
        &self,
        enc: &ProtocolObject<dyn MTLComputeCommandEncoder>,
        atlases: &[(Retained<ProtocolObject<dyn MTLTexture>>, AtlasTextureDesc)],
        d: &ComputeDispatch,
    ) -> Result<(), FfiError> {
        let rp = &self.pipelines[&d.pipeline];
        let dummy_buf = self
            .dummy_buf
            .as_deref()
            .ok_or(FfiError::Backend("Metal compute dummy buffer missing"))?;
        let dummy_tex = self
            .dummy_tex
            .as_deref()
            .ok_or(FfiError::Backend("Metal compute dummy texture missing"))?;
        enc.setComputePipelineState(&rp.pso);
        if rp.push_constant_size > 0 {
            let mut pad = [0u8; MAX_COMPUTE_PUSH_BYTES];
            pad[..d.push_constants.len()].copy_from_slice(&d.push_constants);
            // SAFETY: `pad` is live for this call and `push_constant_size <= MAX_COMPUTE_PUSH_BYTES`.
            unsafe {
                enc.setBytes_length_atIndex(
                    NonNull::from(&pad).cast(),
                    rp.push_constant_size as usize,
                    METAL_PUSH_BUFFER_INDEX,
                );
            }
        }
        for decl in &rp.bindings {
            match decl.kind {
                ComputeBindingKind::StorageBuffer => {
                    let found = d.bindings.iter().find_map(|b| match *b {
                        ComputeBinding::StorageBuffer {
                            binding,
                            buffer,
                            offset,
                            ..
                        } if binding == decl.binding => {
                            Some((&*self.buffers[&buffer].buf, offset as usize))
                        }
                        _ => None,
                    });
                    let (buf, off) = found.unwrap_or((dummy_buf, 0));
                    // SAFETY: `buf` outlives the command buffer and `off` was validated 256-byte aligned.
                    unsafe {
                        enc.setBuffer_offset_atIndex(Some(buf), off, decl.binding as usize);
                    }
                }
                ComputeBindingKind::StorageImage => {
                    let found = d.bindings.iter().find_map(|b| match *b {
                        ComputeBinding::StorageImage { binding, atlas }
                            if binding == decl.binding =>
                        {
                            atlases
                                .iter()
                                .find(|(_, ad)| ad.id == atlas)
                                .map(|(t, _)| &**t)
                        }
                        _ => None,
                    });
                    let tex = found.unwrap_or(dummy_tex);
                    // SAFETY: `tex` outlives the command buffer and was validated storage-capable.
                    unsafe {
                        enc.setTexture_atIndex(Some(tex), decl.binding as usize);
                    }
                }
            }
        }
        let grid = MetalSize {
            width: d.workgroups[0] as usize,
            height: d.workgroups[1] as usize,
            depth: d.workgroups[2] as usize,
        };
        let tpg = MetalSize {
            width: rp.workgroup_size[0] as usize,
            height: rp.workgroup_size[1] as usize,
            depth: rp.workgroup_size[2] as usize,
        };
        enc.dispatchThreadgroups_threadsPerThreadgroup(grid, tpg);
        Ok(())
    }

    pub(crate) fn read_buffer(
        &self,
        device: &ProtocolObject<dyn MTLDevice>,
        queue: &ProtocolObject<dyn MTLCommandQueue>,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
        device_lost: &mut bool,
    ) -> Result<Vec<u8>, FfiError> {
        if size == 0 {
            return Ok(Vec::new());
        }
        if !offset.is_multiple_of(4) {
            return Err(FfiError::Backend(
                "compute buffer read offset must be 4-byte aligned",
            ));
        }
        let src = self
            .buffers
            .get(&id)
            .ok_or(FfiError::Backend("unknown compute buffer"))?;
        let off_u =
            usize::try_from(offset).map_err(|_| FfiError::Backend("read offset overflow"))?;
        if off_u.checked_add(size).is_none_or(|e| e > src.capacity) {
            return Err(FfiError::UploadOutOfBounds {
                offset: off_u,
                len: size,
                capacity: src.capacity,
            });
        }
        autoreleasepool(|_| {
            let dst = device
                .newBufferWithLength_options(size, MTLResourceOptions::StorageModeShared)
                .ok_or(FfiError::Backend(
                    "Metal compute readback buffer allocation failed (out of memory)",
                ))?;
            let Some(cb) = queue.commandBuffer() else {
                *device_lost = true;
                return Err(FfiError::Backend("Metal commandBuffer failed"));
            };
            let blit = ActiveBlitEnc::new(
                cb.blitCommandEncoder()
                    .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))?,
            );
            // SAFETY: `[off_u..off_u + size]` is within `src.capacity` and `dst` has length `size`.
            unsafe {
                blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                    &src.buf, off_u, &dst, 0, size,
                );
            }
            blit.end();
            cb.commit();
            cb.waitUntilCompleted();
            if cb.status() == MTLCommandBufferStatus::Error {
                let (class, err) = handle_cb_error("compute buffer readback blit failed", &cb);
                if class == GpuErrorClass::DeviceLost {
                    *device_lost = true;
                }
                return Err(err);
            }
            let ptr = dst.contents().as_ptr().cast::<u8>();
            // SAFETY: GPU completed the blit above; `ptr` holds `size` readable bytes.
            Ok(unsafe { core::slice::from_raw_parts(ptr, size) }.to_vec())
        })
    }

    pub(crate) fn destroy(&mut self) {
        self.pending.clear();
        self.pipelines.clear();
        self.buffers.clear();
        for s in &mut self.slots {
            s.release();
        }
        self.dummy_buf = None;
        self.dummy_tex = None;
    }
}
