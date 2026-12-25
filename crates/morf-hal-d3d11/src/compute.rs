//! Direct3D 11 (`cs_5_0`) generic zero-readback GPU compute executor.
//!
//! Binds application-supplied `cs_5_0` DXBC or HLSL compute shaders, persistent `D3D11_USAGE_DEFAULT`
//! raw storage buffers (`ByteAddressBuffer` SRVs at `register(tN)` for `ComputeAccess::Read` and
//! `RWByteAddressBuffer` UAVs at `register(uN)` for `Write`/`ReadWrite`), `RWTexture2D` storage
//! atlas UAVs at `register(uN)`, and a 128-byte dynamic push-constant buffer at `register(b0)`.

#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]

use std::collections::BTreeMap;

use morf_hal_core::atlas::{AtlasTextureDesc, AtlasTextureId};
use morf_hal_core::compute::{
    ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc, ComputeBufferId,
    ComputeCapability, ComputeDispatch, ComputeOp, ComputePipelineDesc, ComputePipelineId,
    MAX_COMPUTE_BINDINGS, MAX_COMPUTE_PUSH_BYTES,
};
use morf_hal_core::ffi::FfiError;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Buffer, ID3D11ComputeShader, ID3D11Device,
    ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11UnorderedAccessView,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

use crate::abi::COMPUTE_PUSH_CB_BYTES;
use crate::shared::{
    CacheFlush, SharedD3d11, SharedState, bind_flags, create_dynamic_cb_sized, create_raw_buf,
    create_raw_buf_srv, create_raw_buf_uav, create_tex_uav, create_tex2d, hr_err,
};

const SSBO_OFFSET_ALIGN: u64 = 256;
const MAX_D3D11_UAV_SLOTS: usize = 8;
const MAX_SLOT_DISPATCHES: usize = 128;
const DUMMY_BUF_BYTES: u32 = 16;

const NONE_RTV_1: [Option<ID3D11RenderTargetView>; 1] = [None];
const NONE_CBS_1: [Option<ID3D11Buffer>; 1] = [None];
const NONE_SRVS_9: [Option<ID3D11ShaderResourceView>; 9] = [const { None }; 9];
const NONE_SRVS_16: [Option<ID3D11ShaderResourceView>; 16] = [const { None }; 16];
const NONE_UAVS_8: [Option<ID3D11UnorderedAccessView>; 8] = [const { None }; 8];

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
    cs: ID3D11ComputeShader,
    push_constant_size: u32,
    bindings: Vec<ComputeBindingDesc>,
}

#[derive(Debug)]
struct D3d11ComputeBuffer {
    /// Cached `(first_word, num_words) -> SRV/UAV` views (declared before `buf` so views drop first).
    srvs: Vec<(u32, u32, ID3D11ShaderResourceView)>,
    uavs: Vec<(u32, u32, ID3D11UnorderedAccessView)>,
    buf: ID3D11Buffer,
    capacity: usize,
}

impl D3d11ComputeBuffer {
    fn srv(
        &mut self,
        device: &ID3D11Device,
        offset: u64,
        size: u64,
    ) -> Result<ID3D11ShaderResourceView, FfiError> {
        let first_word = u32::try_from(offset / 4)
            .map_err(|_| FfiError::Backend("D3D11 buffer offset overflow"))?;
        let num_words =
            u32::try_from(size / 4).map_err(|_| FfiError::Backend("D3D11 buffer size overflow"))?;
        if let Some((_, _, v)) = self
            .srvs
            .iter()
            .find(|(fw, nw, _)| *fw == first_word && *nw == num_words)
        {
            return Ok(v.clone());
        }
        let v = create_raw_buf_srv(device, &self.buf, first_word, num_words)?;
        self.srvs.push((first_word, num_words, v.clone()));
        Ok(v)
    }

    fn uav(
        &mut self,
        device: &ID3D11Device,
        offset: u64,
        size: u64,
    ) -> Result<ID3D11UnorderedAccessView, FfiError> {
        let first_word = u32::try_from(offset / 4)
            .map_err(|_| FfiError::Backend("D3D11 buffer offset overflow"))?;
        let num_words =
            u32::try_from(size / 4).map_err(|_| FfiError::Backend("D3D11 buffer size overflow"))?;
        if let Some((_, _, v)) = self
            .uavs
            .iter()
            .find(|(fw, nw, _)| *fw == first_word && *nw == num_words)
        {
            return Ok(v.clone());
        }
        let v = create_raw_buf_uav(device, &self.buf, first_word, num_words)?;
        self.uavs.push((first_word, num_words, v.clone()));
        Ok(v)
    }
}

#[derive(Debug, Default)]
pub(crate) struct D3d11ComputeState {
    pipelines: BTreeMap<ComputePipelineId, D3d11ComputePipeline>,
    buffers: BTreeMap<ComputeBufferId, D3d11ComputeBuffer>,
    push_cb: Option<ID3D11Buffer>,
    dummy_srv: Option<ID3D11ShaderResourceView>,
    dummy_srv_buf: Option<ID3D11Buffer>,
    dummy_uavs: [Option<ID3D11UnorderedAccessView>; MAX_D3D11_UAV_SLOTS],
    dummy_uav_bufs: [Option<ID3D11Buffer>; MAX_D3D11_UAV_SLOTS],
    dummy_tex_uavs: [Option<ID3D11UnorderedAccessView>; MAX_D3D11_UAV_SLOTS],
    dummy_texs: [Option<ID3D11Texture2D>; MAX_D3D11_UAV_SLOTS],
    pending: Vec<ComputeOp>,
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

    fn ensure_push_cb(&mut self, device: &ID3D11Device) -> Result<ID3D11Buffer, FfiError> {
        if let Some(cb) = self.push_cb.as_ref() {
            return Ok(cb.clone());
        }
        let cb = create_dynamic_cb_sized(device, COMPUTE_PUSH_CB_BYTES)?;
        self.push_cb = Some(cb.clone());
        Ok(cb)
    }

    fn ensure_dummy_srv(
        &mut self,
        device: &ID3D11Device,
    ) -> Result<ID3D11ShaderResourceView, FfiError> {
        if let Some(srv) = self.dummy_srv.as_ref() {
            return Ok(srv.clone());
        }
        let buf = create_raw_buf(device, DUMMY_BUF_BYTES, D3D11_BIND_SHADER_RESOURCE.0 as u32)?;
        let srv = create_raw_buf_srv(device, &buf, 0, DUMMY_BUF_BYTES / 4)?;
        self.dummy_srv_buf = Some(buf);
        self.dummy_srv = Some(srv.clone());
        Ok(srv)
    }

    fn ensure_dummy_uav(
        &mut self,
        device: &ID3D11Device,
        slot: usize,
    ) -> Result<ID3D11UnorderedAccessView, FfiError> {
        if let Some(uav) = self.dummy_uavs[slot].as_ref() {
            return Ok(uav.clone());
        }
        let buf = create_raw_buf(
            device,
            DUMMY_BUF_BYTES,
            D3D11_BIND_UNORDERED_ACCESS.0 as u32,
        )?;
        let uav = create_raw_buf_uav(device, &buf, 0, DUMMY_BUF_BYTES / 4)?;
        self.dummy_uav_bufs[slot] = Some(buf);
        self.dummy_uavs[slot] = Some(uav.clone());
        Ok(uav)
    }

    fn ensure_dummy_tex_uav(
        &mut self,
        device: &ID3D11Device,
        slot: usize,
    ) -> Result<ID3D11UnorderedAccessView, FfiError> {
        if let Some(uav) = self.dummy_tex_uavs[slot].as_ref() {
            return Ok(uav.clone());
        }
        let tex = create_tex2d(
            device,
            1,
            1,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            0,
        )?;
        let uav = create_tex_uav(device, &tex, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        self.dummy_texs[slot] = Some(tex);
        self.dummy_tex_uavs[slot] = Some(uav.clone());
        Ok(uav)
    }

    fn validate_pipeline_desc(desc: &ComputePipelineDesc) -> Result<(), FfiError> {
        desc.validate()?;
        for b in &desc.bindings {
            if (b.binding as usize) >= MAX_COMPUTE_BINDINGS {
                return Err(FfiError::Backend(
                    "compute binding index exceeds MAX_COMPUTE_BINDINGS",
                ));
            }
            if b.kind == ComputeBindingKind::StorageImage
                && (b.binding as usize) >= MAX_D3D11_UAV_SLOTS
            {
                return Err(FfiError::Backend(
                    "D3D11 FL 11_0 storage image binding must be < 8",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn register_pipeline(
        &mut self,
        shared: &SharedD3d11,
        desc: ComputePipelineDesc,
        flush: CacheFlush,
    ) -> Result<(), FfiError> {
        Self::validate_pipeline_desc(&desc)?;
        let cs = shared.create_compute_shader(&desc, flush)?;
        let pipe = D3d11ComputePipeline {
            cs,
            push_constant_size: desc.push_constant_size,
            bindings: desc.bindings,
        };
        self.pipelines.insert(desc.id, pipe);
        Ok(())
    }

    pub(crate) fn destroy_pipeline(&mut self, id: ComputePipelineId) {
        self.pipelines.remove(&id);
    }

    pub(crate) fn create_buffer(
        &mut self,
        device: &ID3D11Device,
        desc: ComputeBufferDesc,
    ) -> Result<(), FfiError> {
        desc.validate(D3D11_COMPUTE_CAPABILITY.max_storage_buffer_range)?;
        let cap = usize::try_from(desc.size)
            .map_err(|_| FfiError::Backend("compute buffer size overflow"))?;
        let bw = u32::try_from(desc.size)
            .map_err(|_| FfiError::Backend("D3D11 compute buffer exceeds 4 GiB"))?;
        let buf = create_raw_buf(
            device,
            bw,
            bind_flags(D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS),
        )?;
        let cb = D3d11ComputeBuffer {
            srvs: Vec::new(),
            uavs: Vec::new(),
            buf,
            capacity: cap,
        };
        self.buffers.insert(desc.id, cb);
        Ok(())
    }

    pub(crate) fn destroy_buffer(&mut self, id: ComputeBufferId) {
        self.buffers.remove(&id);
    }

    pub(crate) fn queue_op(&mut self, shared: &SharedD3d11, op: ComputeOp) -> Result<(), FfiError> {
        match op {
            ComputeOp::RegisterPipeline(desc) => {
                self.register_pipeline(shared, desc, CacheFlush::Immediate)
            }
            ComputeOp::DestroyPipeline(id) => {
                self.destroy_pipeline(id);
                Ok(())
            }
            ComputeOp::CreateBuffer(desc) => self.create_buffer(shared.device(), desc),
            ComputeOp::DestroyBuffer(id) => {
                self.destroy_buffer(id);
                Ok(())
            }
            ComputeOp::UploadBuffer(_) | ComputeOp::Dispatch(_) => {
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
        }
    }

    pub(crate) fn flush_pending(
        &mut self,
        st: &mut SharedState,
        device: &ID3D11Device,
        atlases: &[(ID3D11Texture2D, ID3D11ShaderResourceView, AtlasTextureDesc)],
        atlas_uavs: &[(AtlasTextureId, ID3D11UnorderedAccessView)],
    ) -> Result<(), FfiError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let ops = core::mem::take(&mut self.pending);
        let mut no_shaders = std::collections::VecDeque::new();
        self.execute_ops_locked(st, device, atlases, atlas_uavs, ops, &mut no_shaders)
    }

    /// Pre-compiles any compute shaders in `ops` outside `SharedD3d11::state` and returns them in
    /// op order for [`Self::execute_ops_locked`].
    pub(crate) fn precompile_ops(
        shared: &SharedD3d11,
        ops: &[ComputeOp],
    ) -> Result<std::collections::VecDeque<ID3D11ComputeShader>, FfiError> {
        let _flush = shared.defer_cache_flush();
        let mut compiled = std::collections::VecDeque::new();
        for op in ops {
            if let ComputeOp::RegisterPipeline(desc) = op {
                Self::validate_pipeline_desc(desc)?;
                let cs = shared.create_compute_shader(desc, CacheFlush::Defer)?;
                compiled.push_back(cs);
            }
        }
        Ok(compiled)
    }

    pub(crate) fn execute_ops_locked(
        &mut self,
        st: &mut SharedState,
        device: &ID3D11Device,
        atlases: &[(ID3D11Texture2D, ID3D11ShaderResourceView, AtlasTextureDesc)],
        atlas_uavs: &[(AtlasTextureId, ID3D11UnorderedAccessView)],
        ops: Vec<ComputeOp>,
        precompiled: &mut std::collections::VecDeque<ID3D11ComputeShader>,
    ) -> Result<(), FfiError> {
        if ops.is_empty() {
            return Ok(());
        }
        let dc = st.dc()?.clone();
        // Unbind graphics SRVs/RTVs before compute so storage atlases can bind cleanly as CS UAVs.
        // SAFETY: `dc` is live under `SharedState` lock.
        unsafe {
            dc.PSSetShaderResources(0, Some(&NONE_SRVS_9));
            dc.OMSetRenderTargets(Some(&NONE_RTV_1), None);
        }
        for op in ops {
            match op {
                ComputeOp::RegisterPipeline(desc) => {
                    let cs = precompiled.pop_front().ok_or(FfiError::Backend(
                        "missing precompiled D3D11 compute shader",
                    ))?;
                    self.pipelines.insert(
                        desc.id,
                        D3d11ComputePipeline {
                            cs,
                            push_constant_size: desc.push_constant_size,
                            bindings: desc.bindings,
                        },
                    );
                }
                ComputeOp::DestroyPipeline(id) => self.destroy_pipeline(id),
                ComputeOp::CreateBuffer(desc) => self.create_buffer(device, desc)?,
                ComputeOp::DestroyBuffer(id) => self.destroy_buffer(id),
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
                        let left = u32::try_from(up.dst_offset).map_err(|_| {
                            FfiError::Backend("D3D11 compute upload offset overflow")
                        })?;
                        let right = u32::try_from(end)
                            .map_err(|_| FfiError::Backend("D3D11 compute upload end overflow"))?;
                        let bx = D3D11_BOX {
                            left,
                            top: 0,
                            front: 0,
                            right,
                            bottom: 1,
                            back: 1,
                        };
                        // SAFETY: `buf.buf` is a live `D3D11_USAGE_DEFAULT` raw buffer sized `>= right`.
                        unsafe {
                            dc.UpdateSubresource(
                                &buf.buf,
                                0,
                                Some(&bx),
                                up.data.as_ptr().cast(),
                                up.data.len() as u32,
                                0,
                            );
                        }
                    }
                }
                ComputeOp::Dispatch(d) => {
                    self.dispatch_one(&dc, device, atlases, atlas_uavs, &d)?;
                }
            }
        }
        Ok(())
    }

    fn dispatch_one(
        &mut self,
        dc: &ID3D11DeviceContext,
        device: &ID3D11Device,
        atlases: &[(ID3D11Texture2D, ID3D11ShaderResourceView, AtlasTextureDesc)],
        atlas_uavs: &[(AtlasTextureId, ID3D11UnorderedAccessView)],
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
            (rp.cs.clone(), rp.push_constant_size, rp.bindings.clone())
        };

        // Validate every supplied dispatch binding against declared pipeline bindings.
        for b in &d.bindings {
            match *b {
                ComputeBinding::StorageBuffer {
                    binding,
                    buffer,
                    offset,
                    size,
                    access,
                } => {
                    if !declared.iter().any(|rb| {
                        rb.binding == binding && rb.kind == ComputeBindingKind::StorageBuffer
                    }) {
                        return Err(FfiError::Backend(
                            "storage buffer binding not declared in pipeline",
                        ));
                    }
                    if access.writes() && (binding as usize) >= MAX_D3D11_UAV_SLOTS {
                        return Err(FfiError::Backend(
                            "D3D11 FL 11_0 writable storage buffer binding must be < 8",
                        ));
                    }
                    let cb = self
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
                        cb.capacity
                            .checked_sub(off_u)
                            .ok_or(FfiError::UploadOutOfBounds {
                                offset: off_u,
                                len: 0,
                                capacity: cb.capacity,
                            })?
                    } else {
                        usize::try_from(size)
                            .map_err(|_| FfiError::Backend("buffer size overflow"))?
                    };
                    if eff_sz == 0
                        || !eff_sz.is_multiple_of(4)
                        || off_u.checked_add(eff_sz).is_none_or(|e| e > cb.capacity)
                    {
                        return Err(FfiError::UploadOutOfBounds {
                            offset: off_u,
                            len: eff_sz,
                            capacity: cb.capacity,
                        });
                    }
                }
                ComputeBinding::StorageImage { binding, atlas } => {
                    if !declared.iter().any(|rb| {
                        rb.binding == binding && rb.kind == ComputeBindingKind::StorageImage
                    }) {
                        return Err(FfiError::Backend(
                            "storage image binding not declared in pipeline",
                        ));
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
        let mut srvs: [Option<ID3D11ShaderResourceView>; 16] = [const { None }; 16];
        let mut uavs: [Option<ID3D11UnorderedAccessView>; 8] = [const { None }; 8];
        for decl in &declared {
            let slot = decl.binding as usize;
            match decl.kind {
                ComputeBindingKind::StorageBuffer => {
                    let found = d.bindings.iter().find_map(|b| match *b {
                        ComputeBinding::StorageBuffer {
                            binding,
                            buffer,
                            offset,
                            size,
                            access,
                        } if binding == decl.binding => Some((buffer, offset, size, access)),
                        _ => None,
                    });
                    if let Some((bid, offset, size, access)) = found {
                        let buf = self
                            .buffers
                            .get_mut(&bid)
                            .ok_or(FfiError::Backend("unknown compute buffer"))?;
                        let eff_size = if size == 0 {
                            (buf.capacity as u64) - offset
                        } else {
                            size
                        };
                        if access.writes() {
                            uavs[slot] = Some(buf.uav(device, offset, eff_size)?);
                            srvs[slot] = Some(self.ensure_dummy_srv(device)?);
                        } else {
                            srvs[slot] = Some(buf.srv(device, offset, eff_size)?);
                            if slot < MAX_D3D11_UAV_SLOTS {
                                uavs[slot] = Some(self.ensure_dummy_uav(device, slot)?);
                            }
                        }
                    } else {
                        srvs[slot] = Some(self.ensure_dummy_srv(device)?);
                        if slot < MAX_D3D11_UAV_SLOTS {
                            uavs[slot] = Some(self.ensure_dummy_uav(device, slot)?);
                        }
                    }
                }
                ComputeBindingKind::StorageImage => {
                    let found = d.bindings.iter().find_map(|b| match *b {
                        ComputeBinding::StorageImage { binding, atlas }
                            if binding == decl.binding =>
                        {
                            Some(atlas)
                        }
                        _ => None,
                    });
                    if let Some(atlas) = found {
                        let uav = atlas_uavs
                            .iter()
                            .find(|(id, _)| *id == atlas)
                            .map(|(_, u)| u.clone())
                            .ok_or(FfiError::AtlasFormatMismatch(atlas))?;
                        uavs[slot] = Some(uav);
                    } else {
                        uavs[slot] = Some(self.ensure_dummy_tex_uav(device, slot)?);
                    }
                }
            }
        }

        let push_cb = if push_cap > 0 {
            let cb = self.ensure_push_cb(device)?;
            let mut pad = [0u8; MAX_COMPUTE_PUSH_BYTES];
            pad[..d.push_constants.len()].copy_from_slice(&d.push_constants);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: `cb` is a live 128-byte `D3D11_USAGE_DYNAMIC` constant buffer under `SharedState` lock.
            unsafe {
                dc.Map(&cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                    .map_err(|e| hr_err("ID3D11DeviceContext::Map(compute_cb)", e))?;
                if mapped.pData.is_null() {
                    dc.Unmap(&cb, 0);
                    return Err(FfiError::Backend(
                        "ID3D11DeviceContext::Map(compute_cb) returned null",
                    ));
                }
                core::ptr::copy_nonoverlapping(
                    pad.as_ptr(),
                    mapped.pData.cast::<u8>(),
                    MAX_COMPUTE_PUSH_BYTES,
                );
                dc.Unmap(&cb, 0);
            }
            Some(cb)
        } else {
            None
        };

        // SAFETY: all CS views, shader, and optional CB are live and non-aliasing; clear bindings
        // immediately after `Dispatch` so subsequent compute/graphics stages see zero hazards.
        unsafe {
            dc.CSSetShader(&cs, None);
            if let Some(cb) = push_cb.as_ref() {
                let cbs = [Some(cb.clone())];
                dc.CSSetConstantBuffers(0, Some(&cbs));
            }
            dc.CSSetShaderResources(0, Some(&srvs));
            dc.CSSetUnorderedAccessViews(0, uavs.len() as u32, Some(uavs.as_ptr()), None);
            dc.Dispatch(d.workgroups[0], d.workgroups[1], d.workgroups[2]);
            dc.CSSetUnorderedAccessViews(
                0,
                NONE_UAVS_8.len() as u32,
                Some(NONE_UAVS_8.as_ptr()),
                None,
            );
            dc.CSSetShaderResources(0, Some(&NONE_SRVS_16));
            if push_cb.is_some() {
                dc.CSSetConstantBuffers(0, Some(&NONE_CBS_1));
            }
            dc.CSSetShader(None, None);
        }
        Ok(())
    }

    pub(crate) fn read_buffer(
        &self,
        dc: &ID3D11DeviceContext,
        device: &ID3D11Device,
        id: ComputeBufferId,
        offset: u64,
        size: usize,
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
        let bw = u32::try_from(size)
            .map_err(|_| FfiError::Backend("D3D11 readback buffer too large"))?;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: bw,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut staging = None;
        // SAFETY: `device` is a live `ID3D11Device` and `desc` is a valid staging buffer desc.
        unsafe { device.CreateBuffer(&desc, None, Some(&mut staging)) }
            .map_err(|e| hr_err("ID3D11Device::CreateBuffer(compute_readback)", e))?;
        let staging = staging.ok_or(FfiError::Backend(
            "ID3D11Device::CreateBuffer(compute_readback) returned null",
        ))?;
        let left = u32::try_from(offset)
            .map_err(|_| FfiError::Backend("D3D11 readback offset overflow"))?;
        let bx = D3D11_BOX {
            left,
            top: 0,
            front: 0,
            right: left + bw,
            bottom: 1,
            back: 1,
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` is CPU-readable buffer sized `bw`; copies `[left..left + bw]` from `src.buf`.
        unsafe {
            dc.CopySubresourceRegion(&staging, 0, 0, 0, 0, &src.buf, 0, Some(&bx));
            dc.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| hr_err("ID3D11DeviceContext::Map(compute_readback)", e))?;
        }
        if mapped.pData.is_null() {
            // SAFETY: `Map` succeeded; unmap before returning error.
            unsafe { dc.Unmap(&staging, 0) };
            return Err(FfiError::Backend(
                "ID3D11DeviceContext::Map(compute_readback) returned null",
            ));
        }
        // SAFETY: `mapped.pData` maps at least `size` readable bytes.
        let out = unsafe { core::slice::from_raw_parts(mapped.pData.cast::<u8>(), size) }.to_vec();
        // SAFETY: unmap `staging` before RAII drops it.
        unsafe { dc.Unmap(&staging, 0) };
        Ok(out)
    }

    pub(crate) fn destroy(&mut self) {
        *self = Self::default();
    }
}
