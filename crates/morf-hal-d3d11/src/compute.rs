//! Direct3D 11 (`cs_5_0`) generic zero-readback GPU compute executor.
//!
//! Binds application-supplied `cs_5_0` DXBC or HLSL compute shaders, persistent `D3D11_USAGE_DEFAULT`
//! raw storage buffers (`ByteAddressBuffer` SRVs at `register(tN)` for `ComputeAccess::Read` and
//! `RWByteAddressBuffer` UAVs at `register(uN)` for `Write`/`ReadWrite`), `RWTexture2D` storage
//! atlas UAVs at `register(uN)`, and a 128-byte dynamic push-constant buffer at `register(b0)`.

#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::collections::BTreeMap;

use morf_hal_core::atlas::{AtlasTextureDesc, AtlasTextureId};
use morf_hal_core::compute::{
    ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc, ComputeBufferId,
    ComputeCapability, ComputeDispatch, ComputeOp, ComputePipelineDesc, ComputePipelineId,
    MAX_COMPUTE_BINDINGS, MAX_COMPUTE_PUSH_BYTES,
};
use morf_hal_core::ffi::FfiError;

use crate::abi::*;
use crate::shared::{
    SharedState, com_fn, com_release, create_dynamic_cb_sized, create_raw_buf, create_raw_buf_srv,
    create_raw_buf_uav, create_tex_uav, create_tex2d, hr,
};

const SSBO_OFFSET_ALIGN: u64 = 256;
const MAX_D3D11_UAV_SLOTS: usize = 8;
const MAX_SLOT_DISPATCHES: usize = 128;
const DUMMY_BUF_BYTES: u32 = 16;

/// Direct3D 11 Feature Level `11_0` guaranteed compute capability (`cs_5_0`).
pub(crate) const D3D11_COMPUTE_CAPABILITY: ComputeCapability = ComputeCapability {
    supported: true,
    max_shared_memory_bytes: 32_768,
    max_workgroup_invocations: 1024,
    max_workgroup_size: [1024, 1024, 64],
    max_workgroup_count: [65_535, 65_535, 65_535],
    max_storage_buffer_range: 128 * 1024 * 1024,
};

#[derive(Debug)]
struct D3d11ComputePipeline {
    cs: *mut c_void,
    push_constant_size: u32,
    bindings: Vec<ComputeBindingDesc>,
}

impl D3d11ComputePipeline {
    fn release(&mut self) {
        com_release(self.cs);
        self.cs = null_mut();
    }
}

#[derive(Debug)]
struct D3d11ComputeBuffer {
    buf: *mut c_void,
    capacity: usize,
    /// Cached `(first_word, num_words, is_uav) -> SRV/UAV` handles to support sub-range bindings
    /// (such as double-buffered tile maps) without per-dispatch view allocation.
    views: Vec<(u32, u32, bool, *mut c_void)>,
}

impl D3d11ComputeBuffer {
    fn view(&mut self, device: *mut c_void, offset: u64, size: u64, is_uav: bool) -> Result<*mut c_void, FfiError> {
        let first_word = u32::try_from(offset / 4).map_err(|_| FfiError::Backend("D3D11 buffer offset overflow"))?;
        let num_words = u32::try_from(size / 4).map_err(|_| FfiError::Backend("D3D11 buffer size overflow"))?;
        if let Some(&(_, _, _, v)) = self.views.iter().find(|&&(fw, nw, u, _)| fw == first_word && nw == num_words && u == is_uav) {
            return Ok(v);
        }
        let v = if is_uav {
            create_raw_buf_uav(device, self.buf, first_word, num_words)?
        } else {
            create_raw_buf_srv(device, self.buf, first_word, num_words)?
        };
        self.views.push((first_word, num_words, is_uav, v));
        Ok(v)
    }

    fn release(&mut self) {
        for (_, _, _, v) in self.views.drain(..) {
            com_release(v);
        }
        com_release(self.buf);
        self.buf = null_mut();
    }
}

#[derive(Debug)]
pub(crate) struct D3d11ComputeState {
    pipelines: BTreeMap<ComputePipelineId, D3d11ComputePipeline>,
    buffers: BTreeMap<ComputeBufferId, D3d11ComputeBuffer>,
    push_cb: *mut c_void,
    dummy_srv_buf: *mut c_void,
    dummy_srv: *mut c_void,
    dummy_uav_bufs: [*mut c_void; MAX_D3D11_UAV_SLOTS],
    dummy_uavs: [*mut c_void; MAX_D3D11_UAV_SLOTS],
    dummy_texs: [*mut c_void; MAX_D3D11_UAV_SLOTS],
    dummy_tex_uavs: [*mut c_void; MAX_D3D11_UAV_SLOTS],
    pending: Vec<ComputeOp>,
}

impl Default for D3d11ComputeState {
    fn default() -> Self {
        Self {
            pipelines: BTreeMap::new(),
            buffers: BTreeMap::new(),
            push_cb: null_mut(),
            dummy_srv_buf: null_mut(),
            dummy_srv: null_mut(),
            dummy_uav_bufs: [null_mut(); MAX_D3D11_UAV_SLOTS],
            dummy_uavs: [null_mut(); MAX_D3D11_UAV_SLOTS],
            dummy_texs: [null_mut(); MAX_D3D11_UAV_SLOTS],
            dummy_tex_uavs: [null_mut(); MAX_D3D11_UAV_SLOTS],
            pending: Vec::new(),
        }
    }
}

impl D3d11ComputeState {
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
        (dev, 0)
    }

    fn ensure_push_cb(&mut self, device: *mut c_void) -> Result<*mut c_void, FfiError> {
        if self.push_cb.is_null() {
            self.push_cb = create_dynamic_cb_sized(device, COMPUTE_PUSH_CB_BYTES)?;
        }
        Ok(self.push_cb)
    }

    fn ensure_dummy_srv(&mut self, device: *mut c_void) -> Result<*mut c_void, FfiError> {
        if self.dummy_srv.is_null() {
            let buf = create_raw_buf(device, DUMMY_BUF_BYTES, D3D11_BIND_SHADER_RESOURCE)?;
            let srv = match create_raw_buf_srv(device, buf, 0, DUMMY_BUF_BYTES / 4) {
                Ok(s) => s,
                Err(e) => {
                    com_release(buf);
                    return Err(e);
                }
            };
            self.dummy_srv_buf = buf;
            self.dummy_srv = srv;
        }
        Ok(self.dummy_srv)
    }

    fn ensure_dummy_uav(&mut self, device: *mut c_void, slot: usize) -> Result<*mut c_void, FfiError> {
        if self.dummy_uavs[slot].is_null() {
            let buf = create_raw_buf(device, DUMMY_BUF_BYTES, D3D11_BIND_UNORDERED_ACCESS)?;
            let uav = match create_raw_buf_uav(device, buf, 0, DUMMY_BUF_BYTES / 4) {
                Ok(u) => u,
                Err(e) => {
                    com_release(buf);
                    return Err(e);
                }
            };
            self.dummy_uav_bufs[slot] = buf;
            self.dummy_uavs[slot] = uav;
        }
        Ok(self.dummy_uavs[slot])
    }

    fn ensure_dummy_tex_uav(&mut self, device: *mut c_void, slot: usize) -> Result<*mut c_void, FfiError> {
        if self.dummy_tex_uavs[slot].is_null() {
            let tex = create_tex2d(
                device,
                1,
                1,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_UNORDERED_ACCESS,
                0,
            )?;
            let uav = match create_tex_uav(device, tex, DXGI_FORMAT_R8G8B8A8_UNORM) {
                Ok(u) => u,
                Err(e) => {
                    com_release(tex);
                    return Err(e);
                }
            };
            self.dummy_texs[slot] = tex;
            self.dummy_tex_uavs[slot] = uav;
        }
        Ok(self.dummy_tex_uavs[slot])
    }

    pub(crate) fn register_pipeline(
        &mut self,
        st: &mut SharedState,
        device: *mut c_void,
        desc: ComputePipelineDesc,
    ) -> Result<(), FfiError> {
        desc.validate()?;
        for b in &desc.bindings {
            if (b.binding as usize) >= MAX_COMPUTE_BINDINGS {
                return Err(FfiError::Backend("compute binding index exceeds MAX_COMPUTE_BINDINGS"));
            }
            if b.kind == ComputeBindingKind::StorageImage && (b.binding as usize) >= MAX_D3D11_UAV_SLOTS {
                return Err(FfiError::Backend("D3D11 FL 11_0 storage image binding must be < 8"));
            }
        }
        let cs = st.create_compute_shader(device, &desc)?;
        st.save_cache();
        let pipe = D3d11ComputePipeline {
            cs,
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

    pub(crate) fn create_buffer(&mut self, device: *mut c_void, desc: ComputeBufferDesc) -> Result<(), FfiError> {
        desc.validate(D3D11_COMPUTE_CAPABILITY.max_storage_buffer_range)?;
        let cap = usize::try_from(desc.size).map_err(|_| FfiError::Backend("compute buffer size overflow"))?;
        let bw = u32::try_from(desc.size).map_err(|_| FfiError::Backend("D3D11 compute buffer exceeds 4 GiB"))?;
        let buf = create_raw_buf(
            device,
            bw,
            D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_UNORDERED_ACCESS,
        )?;
        let cb = D3d11ComputeBuffer { buf, capacity: cap, views: Vec::new() };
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

    pub(crate) fn queue_op(
        &mut self,
        st: &mut SharedState,
        device: *mut c_void,
        op: ComputeOp,
    ) -> Result<(), FfiError> {
        match op {
            ComputeOp::RegisterPipeline(desc) => self.register_pipeline(st, device, desc),
            ComputeOp::DestroyPipeline(id) => {
                self.destroy_pipeline(id);
                Ok(())
            }
            ComputeOp::CreateBuffer(desc) => self.create_buffer(device, desc),
            ComputeOp::DestroyBuffer(id) => {
                self.destroy_buffer(id);
                Ok(())
            }
            ComputeOp::UploadBuffer(_) | ComputeOp::Dispatch(_) => {
                if matches!(op, ComputeOp::Dispatch(_)) {
                    let count = self.pending.iter().filter(|p| matches!(p, ComputeOp::Dispatch(_))).count();
                    if count >= MAX_SLOT_DISPATCHES {
                        return Err(FfiError::Backend("exceeded maximum compute dispatches per frame slot"));
                    }
                }
                self.pending.push(op);
                Ok(())
            }
        }
    }

    pub(crate) fn flush_pending(
        &mut self,
        st: &mut SharedState,
        device: *mut c_void,
        atlases: &[(*mut c_void, *mut c_void, AtlasTextureDesc)],
        atlas_uavs: &[(AtlasTextureId, *mut c_void)],
    ) -> Result<(), FfiError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let ops = core::mem::take(&mut self.pending);
        self.execute_ops(st, device, atlases, atlas_uavs, ops)
    }

    pub(crate) fn execute_ops(
        &mut self,
        st: &mut SharedState,
        device: *mut c_void,
        atlases: &[(*mut c_void, *mut c_void, AtlasTextureDesc)],
        atlas_uavs: &[(AtlasTextureId, *mut c_void)],
        ops: Vec<ComputeOp>,
    ) -> Result<(), FfiError> {
        if ops.is_empty() {
            return Ok(());
        }
        let dc = st.dc;
        // Unbind graphics SRVs/RTVs before compute so storage atlases can bind cleanly as CS UAVs.
        // SAFETY: `dc` is live under `SharedState` lock.
        unsafe {
            let v = &*(*dc).lp_vtbl;
            (v.PSSetShaderResources)(dc, 0, 9, NULL_SRVS_9.as_ptr());
            (v.OMSetRenderTargets)(dc, 1, NULL_RTVS_1.as_ptr(), null_mut());
        }
        for op in ops {
            match op {
                ComputeOp::RegisterPipeline(desc) => self.register_pipeline(st, device, desc)?,
                ComputeOp::DestroyPipeline(id) => self.destroy_pipeline(id),
                ComputeOp::CreateBuffer(desc) => self.create_buffer(device, desc)?,
                ComputeOp::DestroyBuffer(id) => self.destroy_buffer(id),
                ComputeOp::UploadBuffer(up) => {
                    let buf = self
                        .buffers
                        .get(&up.buffer)
                        .ok_or(FfiError::Backend("unknown compute buffer"))?;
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
                        let left = u32::try_from(up.dst_offset)
                            .map_err(|_| FfiError::Backend("D3D11 compute upload offset overflow"))?;
                        let right = u32::try_from(end)
                            .map_err(|_| FfiError::Backend("D3D11 compute upload end overflow"))?;
                        let bx = D3D11_BOX { left, top: 0, front: 0, right, bottom: 1, back: 1 };
                        // SAFETY: `buf.buf` is a live `D3D11_USAGE_DEFAULT` raw buffer sized `>= right`.
                        unsafe {
                            ((*(*dc).lp_vtbl).UpdateSubresource)(
                                dc,
                                buf.buf,
                                0,
                                &bx,
                                up.data.as_ptr().cast(),
                                up.data.len() as u32,
                                0,
                            );
                        }
                    }
                }
                ComputeOp::Dispatch(d) => {
                    self.dispatch_one(dc, device, atlases, atlas_uavs, &d)?;
                }
            }
        }
        Ok(())
    }

    fn dispatch_one(
        &mut self,
        dc: Dc,
        device: *mut c_void,
        atlases: &[(*mut c_void, *mut c_void, AtlasTextureDesc)],
        atlas_uavs: &[(AtlasTextureId, *mut c_void)],
        d: &ComputeDispatch,
    ) -> Result<(), FfiError> {
        let max_wg = D3D11_COMPUTE_CAPABILITY.max_workgroup_count;
        let (cs, push_cap, declared) = {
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
            (rp.cs, rp.push_constant_size, rp.bindings.clone())
        };

        // Validate every supplied dispatch binding against declared pipeline bindings.
        for b in &d.bindings {
            match *b {
                ComputeBinding::StorageBuffer { binding, buffer, offset, size, access } => {
                    if !declared.iter().any(|rb| rb.binding == binding && rb.kind == ComputeBindingKind::StorageBuffer) {
                        return Err(FfiError::Backend("storage buffer binding not declared in pipeline"));
                    }
                    if access.writes() && (binding as usize) >= MAX_D3D11_UAV_SLOTS {
                        return Err(FfiError::Backend("D3D11 FL 11_0 writable storage buffer binding must be < 8"));
                    }
                    let cb = self.buffers.get(&buffer).ok_or(FfiError::Backend("unknown compute buffer"))?;
                    if !offset.is_multiple_of(SSBO_OFFSET_ALIGN) {
                        return Err(FfiError::Backend("storage buffer binding offset must be 256-byte aligned"));
                    }
                    let off_u = usize::try_from(offset).map_err(|_| FfiError::Backend("buffer offset overflow"))?;
                    let eff_sz = if size == 0 {
                        cb.capacity.checked_sub(off_u).ok_or(FfiError::UploadOutOfBounds {
                            offset: off_u,
                            len: 0,
                            capacity: cb.capacity,
                        })?
                    } else {
                        usize::try_from(size).map_err(|_| FfiError::Backend("buffer size overflow"))?
                    };
                    if eff_sz == 0 || !eff_sz.is_multiple_of(4) || off_u.checked_add(eff_sz).is_none_or(|e| e > cb.capacity) {
                        return Err(FfiError::UploadOutOfBounds {
                            offset: off_u,
                            len: eff_sz,
                            capacity: cb.capacity,
                        });
                    }
                }
                ComputeBinding::StorageImage { binding, atlas } => {
                    if !declared.iter().any(|rb| rb.binding == binding && rb.kind == ComputeBindingKind::StorageImage) {
                        return Err(FfiError::Backend("storage image binding not declared in pipeline"));
                    }
                    let desc = atlases
                        .iter()
                        .find(|(_, _, desc)| desc.id == atlas)
                        .map(|(_, _, desc)| *desc)
                        .ok_or(FfiError::UnknownAtlas(atlas))?;
                    if !desc.storage || !desc.format.supports_storage_image() {
                        return Err(FfiError::AtlasFormatMismatch(atlas));
                    }
                }
            }
        }

        // Build CS SRV (`t0..t15`) and UAV (`u0..u7`) tables with zero aliasing hazards.
        let mut srvs = NULL_SRVS_16;
        let mut uavs = NULL_UAVS_8;
        for decl in &declared {
            let slot = decl.binding as usize;
            match decl.kind {
                ComputeBindingKind::StorageBuffer => {
                    let found = d.bindings.iter().find_map(|b| match *b {
                        ComputeBinding::StorageBuffer { binding, buffer, offset, size, access }
                            if binding == decl.binding =>
                        {
                            Some((buffer, offset, size, access))
                        }
                        _ => None,
                    });
                    if let Some((bid, offset, size, access)) = found {
                        let buf = self.buffers.get_mut(&bid).ok_or(FfiError::Backend("unknown compute buffer"))?;
                        let eff_size = if size == 0 { (buf.capacity as u64) - offset } else { size };
                        if access.writes() {
                            uavs[slot] = buf.view(device, offset, eff_size, true)?;
                            srvs[slot] = self.ensure_dummy_srv(device)?;
                        } else {
                            srvs[slot] = buf.view(device, offset, eff_size, false)?;
                            if slot < MAX_D3D11_UAV_SLOTS {
                                uavs[slot] = self.ensure_dummy_uav(device, slot)?;
                            }
                        }
                    } else {
                        srvs[slot] = self.ensure_dummy_srv(device)?;
                        if slot < MAX_D3D11_UAV_SLOTS {
                            uavs[slot] = self.ensure_dummy_uav(device, slot)?;
                        }
                    }
                }
                ComputeBindingKind::StorageImage => {
                    let found = d.bindings.iter().find_map(|b| match *b {
                        ComputeBinding::StorageImage { binding, atlas } if binding == decl.binding => Some(atlas),
                        _ => None,
                    });
                    if let Some(atlas) = found {
                        let uav = atlas_uavs
                            .iter()
                            .find(|&&(id, _)| id == atlas)
                            .map(|&(_, u)| u)
                            .ok_or(FfiError::AtlasFormatMismatch(atlas))?;
                        uavs[slot] = uav;
                    } else {
                        uavs[slot] = self.ensure_dummy_tex_uav(device, slot)?;
                    }
                }
            }
        }

        let push_cb = if push_cap > 0 {
            let cb = self.ensure_push_cb(device)?;
            let mut pad = [0u8; MAX_COMPUTE_PUSH_BYTES];
            pad[..d.push_constants.len()].copy_from_slice(&d.push_constants);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE { pData: null_mut(), RowPitch: 0, DepthPitch: 0 };
            // SAFETY: `cb` is a live 128-byte `D3D11_USAGE_DYNAMIC` constant buffer under `SharedState` lock.
            unsafe {
                let v = &*(*dc).lp_vtbl;
                let code = (v.Map)(dc, cb, 0, D3D11_MAP_WRITE_DISCARD, 0, &mut mapped);
                if code < 0 || mapped.pData.is_null() {
                    return hr("ID3D11DeviceContext::Map(compute_cb)", code);
                }
                core::ptr::copy_nonoverlapping(pad.as_ptr(), mapped.pData.cast::<u8>(), MAX_COMPUTE_PUSH_BYTES);
                (v.Unmap)(dc, cb, 0);
            }
            cb
        } else {
            null_mut()
        };

        // SAFETY: all CS views, shader, and optional CB are live and non-aliasing; clear bindings
        // immediately after `Dispatch` so subsequent compute/graphics stages see zero hazards.
        unsafe {
            let v = &*(*dc).lp_vtbl;
            (v.CSSetShader)(dc, cs, null(), 0);
            if !push_cb.is_null() {
                (v.CSSetConstantBuffers)(dc, 0, 1, &push_cb);
            }
            (v.CSSetShaderResources)(dc, 0, srvs.len() as u32, srvs.as_ptr());
            (v.CSSetUnorderedAccessViews)(dc, 0, uavs.len() as u32, uavs.as_ptr(), null());
            (v.Dispatch)(dc, d.workgroups[0], d.workgroups[1], d.workgroups[2]);
            (v.CSSetUnorderedAccessViews)(dc, 0, NULL_UAVS_8.len() as u32, NULL_UAVS_8.as_ptr(), null());
            (v.CSSetShaderResources)(dc, 0, NULL_SRVS_16.len() as u32, NULL_SRVS_16.as_ptr());
            if !push_cb.is_null() {
                (v.CSSetConstantBuffers)(dc, 0, 1, NULL_CBS_1.as_ptr());
            }
            (v.CSSetShader)(dc, null_mut(), null(), 0);
        }
        Ok(())
    }

    pub(crate) fn read_buffer(
        &self,
        dc: Dc,
        device: *mut c_void,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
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
        let bw = u32::try_from(size).map_err(|_| FfiError::Backend("D3D11 readback buffer too large"))?;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: bw,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut staging = null_mut();
        // SAFETY: `ID3D11Device::CreateBuffer` = slot 3 on live `device`.
        hr("ID3D11Device::CreateBuffer(compute_readback)", unsafe {
            com_fn::<unsafe extern "system" fn(*mut c_void, *const D3D11_BUFFER_DESC, *const D3D11_SUBRESOURCE_DATA, *mut *mut c_void) -> HRESULT>(device, SLOT_DEV_CREATE_BUFFER)(device, &desc, null(), &mut staging)
        })?;
        let left = u32::try_from(offset).map_err(|_| {
            com_release(staging);
            FfiError::Backend("D3D11 readback offset overflow")
        })?;
        let bx = D3D11_BOX { left, top: 0, front: 0, right: left + bw, bottom: 1, back: 1 };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE { pData: null_mut(), RowPitch: 0, DepthPitch: 0 };
        // SAFETY: `staging` is CPU-readable buffer sized `bw`; copies `[left..left + bw]` from `src.buf`.
        let code = unsafe {
            let v = &*(*dc).lp_vtbl;
            (v.CopySubresourceRegion)(dc, staging, 0, 0, 0, 0, src.buf, 0, &bx);
            (v.Map)(dc, staging, 0, D3D11_MAP_READ, 0, &mut mapped)
        };
        if code < 0 || mapped.pData.is_null() {
            com_release(staging);
            return hr("ID3D11DeviceContext::Map(compute_readback)", code).map(|()| Vec::new());
        }
        // SAFETY: `mapped.pData` maps at least `size` readable bytes.
        let out = unsafe { core::slice::from_raw_parts(mapped.pData.cast::<u8>(), size) }.to_vec();
        // SAFETY: unmap `staging` before releasing it.
        unsafe { ((*(*dc).lp_vtbl).Unmap)(dc, staging, 0); }
        com_release(staging);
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
        com_release(self.push_cb);
        self.push_cb = null_mut();
        com_release(self.dummy_srv);
        com_release(self.dummy_srv_buf);
        self.dummy_srv = null_mut();
        self.dummy_srv_buf = null_mut();
        for i in 0..MAX_D3D11_UAV_SLOTS {
            com_release(self.dummy_uavs[i]);
            com_release(self.dummy_uav_bufs[i]);
            com_release(self.dummy_tex_uavs[i]);
            com_release(self.dummy_texs[i]);
            self.dummy_uavs[i] = null_mut();
            self.dummy_uav_bufs[i] = null_mut();
            self.dummy_tex_uavs[i] = null_mut();
            self.dummy_texs[i] = null_mut();
        }
    }
}
