//! Metal (`MTLComputeCommandEncoder`) generic zero-readback GPU compute executor.
//!
//! Binds application-supplied MSL compute kernels (`MTLComputePipelineState`), persistent
//! `MTLStorageModePrivate` storage buffers (`[[buffer(0..15)]]`), storage-capable `Rgba8Unorm`
//! atlas textures (`[[texture(0..15)]]`), and opaque push constants (`[[buffer(30)]]` via
//! `setBytes:length:atIndex:`). Queued operations execute inline on the next graphics
//! `MTLCommandBuffer` with zero extra submits or fence stalls.

#![cfg(all(target_os = "macos", feature = "metal-ffi"))]

use core::ffi::c_void;
use core::ptr::null_mut;
use std::collections::BTreeMap;

use morf_hal_core::atlas::AtlasTextureDesc;
use morf_hal_core::compute::{
    ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc, ComputeBufferId,
    ComputeCapability, ComputeDispatch, ComputeOp, ComputePipelineDesc, ComputePipelineId,
    MAX_COMPUTE_BINDINGS, MAX_COMPUTE_PUSH_BYTES,
};
use morf_hal_core::ffi::FfiError;

use crate::device::{
    CB_STATUS_ERROR, FMT_RGBA8, RES_PRIVATE, RES_SHARED, compile_lib, log_ns_error,
    make_tex_with_usage, ns_string, release, responds_to,
};
use crate::{FRAMES_IN_FLIGHT, Id, MTLSize, Sel, sel_register};

const SSBO_OFFSET_ALIGN: u64 = 256;
const MAX_SLOT_DISPATCHES: usize = 128;
const DEFAULT_STAGING_SLOT_BYTES: usize = 4 * 1024 * 1024;
const DUMMY_BUF_BYTES: usize = 16;
/// Metal buffer index reserved for compute push constants (`setBytes:length:atIndex:`).
const METAL_PUSH_BUFFER_INDEX: usize = 30;
const TEX_USAGE_READ_WRITE: usize = 1 | 2;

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

/// Queries Metal compute capability using scalar-return selectors only (x86_64/aarch64 ABI safe).
pub(crate) fn query_compute_capability(device: Id) -> ComputeCapability {
    let max_tg_mem_sel = sel_register(c"maxThreadgroupMemoryLength");
    let max_tg_mem = if responds_to(device, max_tg_mem_sel) {
        objc_ret!(device, max_tg_mem_sel, unsafe extern "C" fn(Id, Sel) -> usize)
    } else {
        32_768
    };
    let max_buf_sel = sel_register(c"maxBufferLength");
    let max_buf = if responds_to(device, max_buf_sel) {
        objc_ret!(device, max_buf_sel, unsafe extern "C" fn(Id, Sel) -> usize)
    } else {
        256 << 20
    };
    let max_shared = u32::try_from(max_tg_mem).unwrap_or(u32::MAX);
    let max_storage = u32::try_from(max_buf).unwrap_or(u32::MAX);
    ComputeCapability {
        supported: max_shared >= 16_384,
        max_shared_memory_bytes: max_shared,
        max_workgroup_invocations: 1024,
        max_workgroup_size: [1024, 1024, 1024],
        max_workgroup_count: [65_535, 65_535, 65_535],
        max_storage_buffer_range: max_storage,
    }
}

#[derive(Debug)]
struct MetalComputePipeline {
    pso: Id,
    workgroup_size: [u32; 3],
    push_constant_size: u32,
    bindings: Vec<ComputeBindingDesc>,
}

impl MetalComputePipeline {
    fn release(&mut self) {
        release(self.pso);
        self.pso = null_mut();
    }
}

#[derive(Debug)]
struct MetalComputeBuffer {
    buf: Id,
    capacity: usize,
}

impl MetalComputeBuffer {
    fn release(&mut self) {
        release(self.buf);
        self.buf = null_mut();
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct MetalComputeStagingSlot {
    buf: Id,
    ptr: *mut u8,
    capacity: usize,
}

impl MetalComputeStagingSlot {
    fn ensure(&mut self, device: Id, needed: usize) -> Result<(), FfiError> {
        let target = needed.max(DEFAULT_STAGING_SLOT_BYTES);
        if self.capacity >= target && !self.buf.is_null() {
            return Ok(());
        }
        let cap = target.next_power_of_two().max(DEFAULT_STAGING_SLOT_BYTES);
        let buf = objc_ret!(
            device,
            sel_register(c"newBufferWithLength:options:"),
            unsafe extern "C" fn(Id, Sel, usize, usize) -> Id,
            cap,
            RES_SHARED
        );
        if buf.is_null() {
            return Err(FfiError::Backend("Metal compute staging allocation failed"));
        }
        let ptr = objc_ret!(buf, sel_register(c"contents"), unsafe extern "C" fn(Id, Sel) -> *mut u8);
        if ptr.is_null() {
            release(buf);
            return Err(FfiError::Backend("Metal compute staging contents null"));
        }
        release(self.buf);
        (self.buf, self.ptr, self.capacity) = (buf, ptr, cap);
        Ok(())
    }

    fn release(&mut self) {
        release(self.buf);
        *self = Self::default();
    }
}

#[inline]
fn align_up(v: usize, align: usize) -> Option<usize> {
    let rem = v % align;
    if rem == 0 { Some(v) } else { v.checked_add(align - rem) }
}

#[derive(Debug)]
pub(crate) struct MetalComputeState {
    cap: ComputeCapability,
    pipelines: BTreeMap<ComputePipelineId, MetalComputePipeline>,
    buffers: BTreeMap<ComputeBufferId, MetalComputeBuffer>,
    slots: [MetalComputeStagingSlot; FRAMES_IN_FLIGHT],
    dummy_buf: Id,
    dummy_tex: Id,
    pending: Vec<ComputeOp>,
}

impl MetalComputeState {
    pub(crate) fn new(device: Id) -> Self {
        Self {
            cap: query_compute_capability(device),
            pipelines: BTreeMap::new(),
            buffers: BTreeMap::new(),
            slots: [MetalComputeStagingSlot::default(); FRAMES_IN_FLIGHT],
            dummy_buf: null_mut(),
            dummy_tex: null_mut(),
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

    fn ensure_dummies(&mut self, device: Id) -> Result<(), FfiError> {
        if self.dummy_buf.is_null() {
            let buf = objc_ret!(
                device,
                sel_register(c"newBufferWithLength:options:"),
                unsafe extern "C" fn(Id, Sel, usize, usize) -> Id,
                DUMMY_BUF_BYTES,
                RES_PRIVATE
            );
            if buf.is_null() {
                return Err(FfiError::Backend("Metal compute dummy buffer allocation failed"));
            }
            self.dummy_buf = buf;
        }
        if self.dummy_tex.is_null() {
            self.dummy_tex = make_tex_with_usage(device, 1, 1, FMT_RGBA8, TEX_USAGE_READ_WRITE)?;
        }
        Ok(())
    }

    pub(crate) fn register_pipeline(&mut self, device: Id, desc: ComputePipelineDesc) -> Result<(), FfiError> {
        desc.validate()?;
        let msl = desc
            .msl
            .as_deref()
            .ok_or(FfiError::Backend("compute pipeline missing Metal MSL source"))?;
        if desc.workgroup_size.contains(&0) {
            return Err(FfiError::Backend("Metal compute pipeline requires non-zero workgroup_size"));
        }
        let wg_inv = u64::from(desc.workgroup_size[0])
            .saturating_mul(u64::from(desc.workgroup_size[1]))
            .saturating_mul(u64::from(desc.workgroup_size[2]));
        if wg_inv > u64::from(self.cap.max_workgroup_invocations)
            || desc.workgroup_size[0] > self.cap.max_workgroup_size[0]
            || desc.workgroup_size[1] > self.cap.max_workgroup_size[1]
            || desc.workgroup_size[2] > self.cap.max_workgroup_size[2]
        {
            return Err(FfiError::Backend("Metal compute workgroup_size exceeds device limit"));
        }
        for b in &desc.bindings {
            if (b.binding as usize) >= MAX_COMPUTE_BINDINGS {
                return Err(FfiError::Backend("compute binding index exceeds MAX_COMPUTE_BINDINGS"));
            }
        }
        let lib = compile_lib(device, msl)?;
        let entry = ns_string(desc.resolved_msl_entry_point());
        if entry.is_null() {
            release(lib);
            return Err(FfiError::Backend("Metal compute entry point NSString failed"));
        }
        let func = objc_ret!(lib, sel_register(c"newFunctionWithName:"), unsafe extern "C" fn(Id, Sel, Id) -> Id, entry);
        release(lib);
        if func.is_null() {
            return Err(FfiError::Backend("Metal compute entry point missing in MSL library"));
        }
        let mut err: Id = null_mut();
        let pso = objc_ret!(
            device,
            sel_register(c"newComputePipelineStateWithFunction:error:"),
            unsafe extern "C" fn(Id, Sel, Id, *mut Id) -> Id,
            func,
            &mut err
        );
        release(func);
        if pso.is_null() {
            log_ns_error("newComputePipelineStateWithFunction:error: failed", err);
            return Err(FfiError::Backend("Metal compute pipeline state creation failed"));
        }
        let max_threads = objc_ret!(
            pso,
            sel_register(c"maxTotalThreadsPerThreadgroup"),
            unsafe extern "C" fn(Id, Sel) -> usize
        );
        if max_threads > 0 && wg_inv > max_threads as u64 {
            release(pso);
            return Err(FfiError::Backend("Metal compute workgroup exceeds pipeline maxTotalThreadsPerThreadgroup"));
        }
        let pipe = MetalComputePipeline {
            pso,
            workgroup_size: desc.workgroup_size,
            push_constant_size: desc.push_constant_size,
            bindings: desc.bindings,
        };
        if let Some(mut old) = self.pipelines.insert(desc.id, pipe) {
            old.release();
        }
        Ok(())
    }

    pub(crate) fn destroy_pipeline(&mut self, id: ComputePipelineId) {
        if let Some(mut old) = self.pipelines.remove(&id) {
            old.release();
        }
    }

    pub(crate) fn create_buffer(&mut self, device: Id, desc: ComputeBufferDesc) -> Result<(), FfiError> {
        desc.validate(self.cap.max_storage_buffer_range)?;
        let cap = usize::try_from(desc.size).map_err(|_| FfiError::Backend("compute buffer size overflow"))?;
        let buf = objc_ret!(
            device,
            sel_register(c"newBufferWithLength:options:"),
            unsafe extern "C" fn(Id, Sel, usize, usize) -> Id,
            cap,
            RES_PRIVATE
        );
        if buf.is_null() {
            return Err(FfiError::Backend("Metal compute buffer allocation failed"));
        }
        let cb = MetalComputeBuffer { buf, capacity: cap };
        if let Some(mut old) = self.buffers.insert(desc.id, cb) {
            old.release();
        }
        Ok(())
    }

    pub(crate) fn destroy_buffer(&mut self, id: ComputeBufferId) {
        if let Some(mut old) = self.buffers.remove(&id) {
            old.release();
        }
    }

    pub(crate) fn push_pending(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        if matches!(op, ComputeOp::Dispatch(_)) {
            let count = self.pending.iter().filter(|p| matches!(p, ComputeOp::Dispatch(_))).count();
            if count >= MAX_SLOT_DISPATCHES {
                return Err(FfiError::Backend("exceeded maximum compute dispatches per frame slot"));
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
        device: Id,
        cb: Id,
        slot_k: usize,
        atlases: &[(Id, AtlasTextureDesc)],
        ops: &[ComputeOp],
    ) -> Result<(), FfiError> {
        if ops.is_empty() {
            return Ok(());
        }
        let max_wg = self.cap.max_workgroup_count;
        let mut total_staging_bytes = 0usize;
        let mut dispatch_count = 0usize;

        for op in ops {
            match op {
                ComputeOp::UploadBuffer(up) => {
                    let buf = self.buffers.get(&up.buffer).ok_or(FfiError::Backend("unknown compute buffer"))?;
                    if !up.dst_offset.is_multiple_of(4) {
                        return Err(FfiError::Backend("compute buffer upload offset must be 4-byte aligned"));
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
                _ => return Err(FfiError::Backend("unexpected management op inside compute batch")),
            }
        }
        if dispatch_count > MAX_SLOT_DISPATCHES {
            return Err(FfiError::Backend("exceeded maximum compute dispatches per frame slot"));
        }

        self.ensure_dummies(device)?;
        if total_staging_bytes > 0 {
            self.slots[slot_k].ensure(device, total_staging_bytes)?;
        }

        let staging_buf = self.slots[slot_k].buf;
        let staging_ptr = self.slots[slot_k].ptr;
        let mut staging_used = 0usize;

        // Coalesce consecutive UploadBuffers into one blit encoder and consecutive Dispatches
        // into one serial compute encoder (zero redundant encoder transitions).
        let mut idx = 0usize;
        while idx < ops.len() {
            if matches!(ops[idx], ComputeOp::UploadBuffer(_)) {
                let mut blit: Id = null_mut();
                while idx < ops.len() {
                    let ComputeOp::UploadBuffer(up) = &ops[idx] else { break };
                    idx += 1;
                    if up.data.is_empty() {
                        continue;
                    }
                    if blit.is_null() {
                        blit = objc_ret!(cb, sel_register(c"blitCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
                        if blit.is_null() {
                            return Err(FfiError::Backend("Metal compute blitCommandEncoder failed"));
                        }
                    }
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
                    let dst_buf = self.buffers[&up.buffer].buf;
                    objc_send!(
                        blit,
                        sel_register(c"copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:"),
                        unsafe extern "C" fn(Id, Sel, Id, usize, Id, usize, usize),
                        staging_buf,
                        src_off,
                        dst_buf,
                        up.dst_offset as usize,
                        up.data.len()
                    )?;
                }
                if !blit.is_null() {
                    objc_send!(blit, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))?;
                }
            } else {
                let enc = objc_ret!(cb, sel_register(c"computeCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
                if enc.is_null() {
                    return Err(FfiError::Backend("Metal computeCommandEncoder failed"));
                }
                while idx < ops.len() {
                    let ComputeOp::Dispatch(d) = &ops[idx] else { break };
                    idx += 1;
                    if let Err(e) = self.encode_dispatch(enc, atlases, d) {
                        let _ = objc_send!(enc, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel));
                        return Err(e);
                    }
                }
                objc_send!(enc, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel))?;
            }
        }
        Ok(())
    }

    fn validate_dispatch(
        &self,
        atlases: &[(Id, AtlasTextureDesc)],
        d: &ComputeDispatch,
        max_wg: [u32; 3],
    ) -> Result<(), FfiError> {
        let rp = self.pipelines.get(&d.pipeline).ok_or(FfiError::Backend("unknown compute pipeline"))?;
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
                ComputeBinding::StorageBuffer { binding, buffer, offset, size, .. } => {
                    if !rp.bindings.iter().any(|rb| rb.binding == binding && rb.kind == ComputeBindingKind::StorageBuffer) {
                        return Err(FfiError::Backend("storage buffer binding not declared in pipeline"));
                    }
                    let mb = self.buffers.get(&buffer).ok_or(FfiError::Backend("unknown compute buffer"))?;
                    if !offset.is_multiple_of(SSBO_OFFSET_ALIGN) {
                        return Err(FfiError::Backend("storage buffer binding offset must be 256-byte aligned"));
                    }
                    let off_u = usize::try_from(offset).map_err(|_| FfiError::Backend("buffer offset overflow"))?;
                    let eff_sz = if size == 0 {
                        mb.capacity.checked_sub(off_u).ok_or(FfiError::UploadOutOfBounds {
                            offset: off_u,
                            len: 0,
                            capacity: mb.capacity,
                        })?
                    } else {
                        usize::try_from(size).map_err(|_| FfiError::Backend("buffer size overflow"))?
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
                    if !rp.bindings.iter().any(|rb| rb.binding == binding && rb.kind == ComputeBindingKind::StorageImage) {
                        return Err(FfiError::Backend("storage image binding not declared in pipeline"));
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
        enc: Id,
        atlases: &[(Id, AtlasTextureDesc)],
        d: &ComputeDispatch,
    ) -> Result<(), FfiError> {
        let rp = &self.pipelines[&d.pipeline];
        objc_send!(
            enc,
            sel_register(c"setComputePipelineState:"),
            unsafe extern "C" fn(Id, Sel, Id),
            rp.pso
        )?;
        if rp.push_constant_size > 0 {
            let mut pad = [0u8; MAX_COMPUTE_PUSH_BYTES];
            pad[..d.push_constants.len()].copy_from_slice(&d.push_constants);
            objc_send!(
                enc,
                sel_register(c"setBytes:length:atIndex:"),
                unsafe extern "C" fn(Id, Sel, *const c_void, usize, usize),
                pad.as_ptr().cast(),
                rp.push_constant_size as usize,
                METAL_PUSH_BUFFER_INDEX
            )?;
        }
        for decl in &rp.bindings {
            match decl.kind {
                ComputeBindingKind::StorageBuffer => {
                    let found = d.bindings.iter().find_map(|b| match *b {
                        ComputeBinding::StorageBuffer { binding, buffer, offset, .. }
                            if binding == decl.binding =>
                        {
                            Some((self.buffers[&buffer].buf, offset as usize))
                        }
                        _ => None,
                    });
                    let (buf, off) = found.unwrap_or((self.dummy_buf, 0));
                    objc_send!(
                        enc,
                        sel_register(c"setBuffer:offset:atIndex:"),
                        unsafe extern "C" fn(Id, Sel, Id, usize, usize),
                        buf,
                        off,
                        decl.binding as usize
                    )?;
                }
                ComputeBindingKind::StorageImage => {
                    let found = d.bindings.iter().find_map(|b| match *b {
                        ComputeBinding::StorageImage { binding, atlas } if binding == decl.binding => {
                            atlases.iter().find(|(_, ad)| ad.id == atlas).map(|&(t, _)| t)
                        }
                        _ => None,
                    });
                    let tex = found.unwrap_or(self.dummy_tex);
                    objc_send!(
                        enc,
                        sel_register(c"setTexture:atIndex:"),
                        unsafe extern "C" fn(Id, Sel, Id, usize),
                        tex,
                        decl.binding as usize
                    )?;
                }
            }
        }
        let grid = MTLSize {
            width: d.workgroups[0] as usize,
            height: d.workgroups[1] as usize,
            depth: d.workgroups[2] as usize,
        };
        let tpg = MTLSize {
            width: rp.workgroup_size[0] as usize,
            height: rp.workgroup_size[1] as usize,
            depth: rp.workgroup_size[2] as usize,
        };
        objc_send!(
            enc,
            sel_register(c"dispatchThreadgroups:threadsPerThreadgroup:"),
            unsafe extern "C" fn(Id, Sel, MTLSize, MTLSize),
            grid,
            tpg
        )
    }

    pub(crate) fn read_buffer(
        &self,
        device: Id,
        queue: Id,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
        device_lost: &mut bool,
    ) -> Result<Vec<u8>, FfiError> {
        if size == 0 {
            return Ok(Vec::new());
        }
        if !offset.is_multiple_of(4) {
            return Err(FfiError::Backend("compute buffer read offset must be 4-byte aligned"));
        }
        let src = self.buffers.get(&id).ok_or(FfiError::Backend("unknown compute buffer"))?;
        let off_u = usize::try_from(offset).map_err(|_| FfiError::Backend("read offset overflow"))?;
        if off_u.checked_add(size).is_none_or(|e| e > src.capacity) {
            return Err(FfiError::UploadOutOfBounds {
                offset: off_u,
                len: size,
                capacity: src.capacity,
            });
        }
        let dst = objc_ret!(
            device,
            sel_register(c"newBufferWithLength:options:"),
            unsafe extern "C" fn(Id, Sel, usize, usize) -> Id,
            size,
            RES_SHARED
        );
        if dst.is_null() {
            return Err(FfiError::Backend("Metal compute readback buffer allocation failed"));
        }
        let cb = objc_ret!(queue, sel_register(c"commandBuffer"), unsafe extern "C" fn(Id, Sel) -> Id);
        if cb.is_null() {
            release(dst);
            *device_lost = true;
            return Err(FfiError::Backend("Metal commandBuffer failed"));
        }
        let blit = objc_ret!(cb, sel_register(c"blitCommandEncoder"), unsafe extern "C" fn(Id, Sel) -> Id);
        if blit.is_null() {
            release(dst);
            return Err(FfiError::Backend("Metal blitCommandEncoder failed"));
        }
        let r = objc_send!(
            blit,
            sel_register(c"copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:"),
            unsafe extern "C" fn(Id, Sel, Id, usize, Id, usize, usize),
            src.buf,
            off_u,
            dst,
            0usize,
            size
        )
        .and_then(|()| objc_send!(blit, sel_register(c"endEncoding"), unsafe extern "C" fn(Id, Sel)))
        .and_then(|()| objc_send!(cb, sel_register(c"commit"), unsafe extern "C" fn(Id, Sel)))
        .and_then(|()| objc_send!(cb, sel_register(c"waitUntilCompleted"), unsafe extern "C" fn(Id, Sel)));
        let status = objc_ret!(cb, sel_register(c"status"), unsafe extern "C" fn(Id, Sel) -> usize);
        if r.is_err() || status == CB_STATUS_ERROR {
            release(dst);
            if status == CB_STATUS_ERROR {
                *device_lost = true;
            }
            return Err(FfiError::Backend("Metal compute buffer readback blit failed"));
        }
        let ptr = objc_ret!(dst, sel_register(c"contents"), unsafe extern "C" fn(Id, Sel) -> *const u8);
        if ptr.is_null() {
            release(dst);
            return Err(FfiError::Backend("Metal compute readback contents null"));
        }
        // SAFETY: GPU completed the blit above; `ptr` holds `size` readable bytes.
        let out = unsafe { core::slice::from_raw_parts(ptr, size) }.to_vec();
        release(dst);
        Ok(out)
    }

    pub(crate) fn destroy(&mut self) {
        self.pending.clear();
        for mut p in core::mem::take(&mut self.pipelines).into_values() {
            p.release();
        }
        for mut b in core::mem::take(&mut self.buffers).into_values() {
            b.release();
        }
        for s in &mut self.slots {
            s.release();
        }
        release(self.dummy_buf);
        release(self.dummy_tex);
        self.dummy_buf = null_mut();
        self.dummy_tex = null_mut();
    }
}
