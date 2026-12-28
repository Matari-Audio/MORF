#![forbid(unsafe_code)]
//! Cross-platform generic GPU compute hook for zero-readback VRAM compute passes.
//!
//! Applications register cross-OS compute pipelines (SPIR-V for Vulkan, SM 5.0 DXBC or HLSL
//! for Direct3D 11, and MSL for Metal) along with persistent `DEVICE_LOCAL` storage buffers,
//! upload opaque bytes into those buffers, and dispatch workgroups with opaque push-constant bytes
//! and optional storage-image atlas write targets. Backends emit the required `TRANSFER -> COMPUTE`,
//! `COMPUTE -> COMPUTE`, and `SHADER_WRITE -> SHADER_READ` (`COMPUTE -> FRAGMENT`) barriers so
//! subsequent graphics passes sample computed atlas pixels straight from VRAM with zero readback.

use core::ops::Range;
use std::borrow::Cow;

use crate::atlas::AtlasTextureId;
use crate::ffi::FfiError;

/// Maximum opaque push-constant payload supported by the generic compute hook (Vulkan 1.0 guaranteed minimum).
pub const MAX_COMPUTE_PUSH_BYTES: usize = 128;

/// Maximum descriptor bindings per compute pipeline in descriptor set 0.
pub const MAX_COMPUTE_BINDINGS: usize = 16;

/// Cross-API storage buffer binding offset alignment in bytes (Vulkan/Metal/D3D11 common guarantee).
pub const COMPUTE_SSBO_OFFSET_ALIGN: usize = 256;

/// Maximum compute dispatches accumulated into one synchronous or per-slot batch before flushing.
pub const MAX_COMPUTE_BATCH_DISPATCHES: usize = 128;

/// Hardware compute capability queried from the active native GPU backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ComputeCapability {
    /// True when the active backend supports compute pipelines + `Rgba8Unorm` storage images.
    pub supported: bool,
    /// `maxComputeSharedMemorySize` in bytes (minimum 16 KiB on Vulkan 1.0+).
    pub max_shared_memory_bytes: u32,
    /// `maxComputeWorkGroupInvocations` (minimum 128 on Vulkan 1.0+).
    pub max_workgroup_invocations: u32,
    /// `maxComputeWorkGroupSize[0..3]`.
    pub max_workgroup_size: [u32; 3],
    /// `maxComputeWorkGroupCount[0..3]`.
    pub max_workgroup_count: [u32; 3],
    /// `maxStorageBufferRange` in bytes.
    pub max_storage_buffer_range: u32,
}

impl ComputeCapability {
    /// Returns a capability descriptor reporting no hardware compute support.
    #[must_use]
    pub const fn unsupported() -> Self {
        Self {
            supported: false,
            max_shared_memory_bytes: 0,
            max_workgroup_invocations: 0,
            max_workgroup_size: [0; 3],
            max_workgroup_count: [0; 3],
            max_storage_buffer_range: 0,
        }
    }
}

/// Application-chosen handle for a registered GPU compute pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ComputePipelineId(pub u32);

/// Application-chosen handle for a persistent `DEVICE_LOCAL` compute storage buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ComputeBufferId(pub u32);

/// Descriptor binding kind in compute descriptor set 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComputeBindingKind {
    /// `STORAGE_BUFFER` (`std430` buffer).
    StorageBuffer,
    /// `STORAGE_IMAGE` (`image2D` storage atlas write target).
    StorageImage,
}

/// One set-0 descriptor binding declared in a [`ComputePipelineDesc`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComputeBindingDesc {
    /// Binding slot index inside descriptor set 0.
    pub binding: u32,
    /// Descriptor type expected by the compute shader at `binding`.
    pub kind: ComputeBindingKind,
}

/// Description of an application-supplied cross-OS compute pipeline.
///
/// At least one backend shader payload (`spirv`, `dxbc_cs50`, `hlsl_cs50`, or `msl`) must be
/// provided; each native backend selects its matching format during pipeline registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputePipelineDesc {
    /// Stable pipeline handle (re-registering an existing ID replaces the pipeline).
    pub id: ComputePipelineId,
    /// Little-endian SPIR-V binary bytes for Vulkan (when non-empty, must be a multiple of 4
    /// starting with `0x07230203`).
    pub spirv: Vec<u8>,
    /// Optional precompiled Direct3D 11 SM 5.0 (`cs_5_0`) DXBC bytecode (`"DXBC"` header).
    pub dxbc_cs50: Option<Cow<'static, [u8]>>,
    /// Optional Direct3D 11 SM 5.0 (`cs_5_0`) HLSL source compiled via `d3dcompiler_47.dll`
    /// when `dxbc_cs50` is `None`.
    pub hlsl_cs50: Option<Cow<'static, str>>,
    /// Optional Metal Shading Language compute kernel source (`kernel void ...`).
    pub msl: Option<Cow<'static, str>>,
    /// Optional Metal compute entry point name. When `None`, Metal resolves `"main"` to
    /// `"main0"` (since `main` is reserved in MSL) and uses `entry_point` verbatim otherwise.
    pub msl_entry_point: Option<Cow<'static, str>>,
    /// Compute workgroup/threadgroup dimensions `[x, y, z]` required by Metal's
    /// `dispatchThreadgroups:threadsPerThreadgroup:`. Automatically extracted from SPIR-V
    /// `OpExecutionMode LocalSize` by [`Self::from_spirv_words`] when present.
    pub workgroup_size: [u32; 3],
    /// Shader entry point name for SPIR-V and HLSL (typically `"main"`).
    pub entry_point: String,
    /// Push-constant block size in bytes (`0..=MAX_COMPUTE_PUSH_BYTES`, multiple of 4).
    pub push_constant_size: u32,
    /// Descriptor set 0 bindings declared by the shader (unique binding indices).
    pub bindings: Vec<ComputeBindingDesc>,
}

/// Minimum valid DXBC container header size in bytes (`"DXBC"` + 16-byte hash + version/size/chunks).
const MIN_DXBC_BYTES: usize = 32;

/// Extracts `[x, y, z]` from the first `OpExecutionMode ... LocalSize` instruction in `words`.
fn extract_spirv_local_size(words: &[u32]) -> [u32; 3] {
    if words.len() < 5 || words[0] != 0x0723_0203 {
        return [0, 0, 0];
    }
    let mut i = 5;
    while i < words.len() {
        let head = words[i];
        let count = (head >> 16) as usize;
        let opcode = head & 0xFFFF;
        if count == 0 || i + count > words.len() {
            break;
        }
        // OpExecutionMode (16), ExecutionMode::LocalSize (17): [head, entry_id, 17, x, y, z]
        if opcode == 16 && count >= 6 && words[i + 2] == 17 {
            return [words[i + 3], words[i + 4], words[i + 5]];
        }
        i += count;
    }
    [0, 0, 0]
}

impl ComputePipelineDesc {
    /// Creates an empty cross-OS [`ComputePipelineDesc`] to populate with backend shader builders.
    #[must_use]
    pub fn new(
        id: ComputePipelineId,
        entry_point: impl Into<String>,
        workgroup_size: [u32; 3],
        push_constant_size: u32,
        bindings: Vec<ComputeBindingDesc>,
    ) -> Self {
        Self {
            id,
            spirv: Vec::new(),
            dxbc_cs50: None,
            hlsl_cs50: None,
            msl: None,
            msl_entry_point: None,
            workgroup_size,
            entry_point: entry_point.into(),
            push_constant_size,
            bindings,
        }
    }

    /// Builds a [`ComputePipelineDesc`] from assembled SPIR-V 32-bit words.
    #[must_use]
    pub fn from_spirv_words(
        id: ComputePipelineId,
        words: &[u32],
        entry_point: impl Into<String>,
        push_constant_size: u32,
        bindings: Vec<ComputeBindingDesc>,
    ) -> Self {
        let mut spirv = Vec::with_capacity(words.len() * 4);
        for &w in words {
            spirv.extend_from_slice(&w.to_le_bytes());
        }
        let workgroup_size = extract_spirv_local_size(words);
        Self {
            id,
            spirv,
            dxbc_cs50: None,
            hlsl_cs50: None,
            msl: None,
            msl_entry_point: None,
            workgroup_size,
            entry_point: entry_point.into(),
            push_constant_size,
            bindings,
        }
    }

    /// Attaches offline-precompiled Direct3D 11 SM 5.0 (`cs_5_0`) DXBC bytecode.
    #[must_use]
    pub fn with_dxbc_cs50(mut self, dxbc: impl Into<Cow<'static, [u8]>>) -> Self {
        self.dxbc_cs50 = Some(dxbc.into());
        self
    }

    /// Attaches Direct3D 11 SM 5.0 (`cs_5_0`) HLSL source for runtime `d3dcompiler_47.dll` compilation.
    #[must_use]
    pub fn with_hlsl_cs50(mut self, hlsl: impl Into<Cow<'static, str>>) -> Self {
        self.hlsl_cs50 = Some(hlsl.into());
        self
    }

    /// Attaches Metal Shading Language compute kernel source and its entry point name.
    #[must_use]
    pub fn with_msl(
        mut self,
        msl: impl Into<Cow<'static, str>>,
        entry_point: impl Into<Cow<'static, str>>,
    ) -> Self {
        self.msl = Some(msl.into());
        self.msl_entry_point = Some(entry_point.into());
        self
    }

    /// Sets the explicit compute workgroup/threadgroup dimensions `[x, y, z]`.
    #[must_use]
    pub const fn with_workgroup_size(mut self, workgroup_size: [u32; 3]) -> Self {
        self.workgroup_size = workgroup_size;
        self
    }

    /// Resolves the Metal kernel entry point name (`"main"` maps to `"main0"` unless overridden).
    #[must_use]
    pub fn resolved_msl_entry_point(&self) -> &str {
        if let Some(ep) = self.msl_entry_point.as_deref() {
            ep
        } else if self.entry_point == "main" {
            "main0"
        } else {
            &self.entry_point
        }
    }

    /// Validates shader payloads, entry point, workgroup size, push-constant size, and unique bindings.
    pub fn validate(&self) -> Result<(), FfiError> {
        let has_any = !self.spirv.is_empty()
            || self.dxbc_cs50.is_some()
            || self.hlsl_cs50.is_some()
            || self.msl.is_some();
        if !has_any {
            return Err(FfiError::Backend("compute pipeline has no shader payload"));
        }
        if !self.spirv.is_empty()
            && (self.spirv.len() < 20
                || !self.spirv.len().is_multiple_of(4)
                || !self.spirv.starts_with(&[0x03, 0x02, 0x23, 0x07]))
        {
            return Err(FfiError::Backend("invalid compute SPIR-V binary"));
        }
        if let Some(dxbc) = self.dxbc_cs50.as_deref()
            && (dxbc.len() < MIN_DXBC_BYTES || !dxbc.starts_with(b"DXBC"))
        {
            return Err(FfiError::Backend("invalid compute DXBC binary"));
        }
        if let Some(hlsl) = self.hlsl_cs50.as_deref()
            && (hlsl.trim().is_empty() || hlsl.as_bytes().contains(&0))
        {
            return Err(FfiError::Backend("invalid compute HLSL source"));
        }
        if let Some(msl) = self.msl.as_deref()
            && (msl.trim().is_empty() || msl.as_bytes().contains(&0))
        {
            return Err(FfiError::Backend("invalid compute MSL source"));
        }
        if let Some(ep) = self.msl_entry_point.as_deref()
            && (ep.is_empty() || ep.as_bytes().contains(&0))
        {
            return Err(FfiError::Backend("invalid compute MSL entry point"));
        }
        if self.workgroup_size != [0, 0, 0] && self.workgroup_size.contains(&0) {
            return Err(FfiError::Backend("invalid compute workgroup size"));
        }
        if self.entry_point.is_empty() || self.entry_point.as_bytes().contains(&0) {
            return Err(FfiError::Backend("invalid compute shader entry point"));
        }
        if (self.push_constant_size as usize) > MAX_COMPUTE_PUSH_BYTES
            || !self.push_constant_size.is_multiple_of(4)
        {
            return Err(FfiError::Backend("invalid compute push-constant size"));
        }
        if self.bindings.len() > MAX_COMPUTE_BINDINGS {
            return Err(FfiError::Backend("too many compute descriptor bindings"));
        }
        for (i, a) in self.bindings.iter().enumerate() {
            if self.bindings[i + 1..]
                .iter()
                .any(|b| b.binding == a.binding)
            {
                return Err(FfiError::Backend("duplicate compute descriptor binding"));
            }
        }
        Ok(())
    }
}

/// Description of a persistent `DEVICE_LOCAL` compute storage buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeBufferDesc {
    /// Stable buffer handle (re-creating an existing ID replaces the buffer).
    pub id: ComputeBufferId,
    /// Size in bytes (`> 0`, 4-byte aligned, within `max_storage_buffer_range`).
    pub size: u64,
}

impl ComputeBufferDesc {
    /// Validates non-zero 4-byte-aligned buffer size against `max_storage_buffer_range`.
    pub fn validate(&self, max_storage_buffer_range: u32) -> Result<(), FfiError> {
        if self.size == 0 || !self.size.is_multiple_of(4) {
            return Err(FfiError::Backend(
                "compute buffer size must be non-zero and 4-byte aligned",
            ));
        }
        if max_storage_buffer_range > 0 && self.size > u64::from(max_storage_buffer_range) {
            return Err(FfiError::Backend(
                "compute buffer exceeds maxStorageBufferRange",
            ));
        }
        Ok(())
    }
}

/// Storage-buffer access declaration driving automatic compute-to-compute memory barriers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputeAccess {
    Read,
    Write,
    ReadWrite,
}

impl ComputeAccess {
    #[must_use]
    pub const fn reads(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite)
    }

    #[must_use]
    pub const fn writes(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }
}

/// One resource bound to a descriptor set 0 slot during a [`ComputeDispatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputeBinding {
    /// Binds `[offset .. offset + size]` (or `offset .. buffer.size` when `size == 0`) of a storage buffer.
    StorageBuffer {
        binding: u32,
        buffer: ComputeBufferId,
        offset: u64,
        size: u64,
        access: ComputeAccess,
    },
    /// Binds a registered storage-designated atlas texture as a `STORAGE_IMAGE` write target.
    /// The backend transitions it `SHADER_READ_ONLY_OPTIMAL -> GENERAL` before dispatch and
    /// `GENERAL -> SHADER_READ_ONLY_OPTIMAL` (`SHADER_WRITE -> SHADER_READ`) after the batch.
    StorageImage { binding: u32, atlas: AtlasTextureId },
}

/// One compute shader dispatch submitted through the generic compute hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeDispatch {
    /// Registered compute pipeline to bind.
    pub pipeline: ComputePipelineId,
    /// Workgroup counts `[x, y, z]` (each must be `>= 1`).
    pub workgroups: [u32; 3],
    /// Opaque push-constant bytes (length `<= pipeline.push_constant_size`, multiple of 4).
    pub push_constants: Vec<u8>,
    /// Resource bindings for descriptor set 0; any declared pipeline binding omitted here
    /// is automatically bound to an internal backend dummy buffer or 1×1 dummy storage image.
    pub bindings: Vec<ComputeBinding>,
}

/// Host-to-device copy into a registered [`ComputeBufferId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeBufferUpload {
    /// Destination storage buffer.
    pub buffer: ComputeBufferId,
    /// Destination byte offset inside `buffer` (4-byte aligned).
    pub dst_offset: u64,
    /// Raw bytes to copy (copied via per-slot host-visible staging memory).
    pub data: Vec<u8>,
}

/// Generic GPU compute operation queued for inline execution inside the next graphics command buffer
/// (zero extra submits or fences) or executed synchronously via `execute_compute_ops`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputeOp {
    /// Registers (or replaces) a compute pipeline by ID.
    RegisterPipeline(ComputePipelineDesc),
    /// Destroys a registered compute pipeline if present.
    DestroyPipeline(ComputePipelineId),
    /// Allocates (or replaces) a persistent `DEVICE_LOCAL` storage buffer by ID.
    CreateBuffer(ComputeBufferDesc),
    /// Destroys a registered compute buffer if present.
    DestroyBuffer(ComputeBufferId),
    /// Copies bytes into a registered storage buffer at `dst_offset`.
    UploadBuffer(ComputeBufferUpload),
    /// Dispatches a registered compute pipeline with opaque push constants and resource bindings.
    Dispatch(ComputeDispatch),
}

/// Telemetry returned by one GPU compute dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeReceipt {
    /// Pipeline that executed.
    pub pipeline: ComputePipelineId,
    /// Dispatched workgroup counts `[x, y, z]`.
    pub workgroups: [u32; 3],
    /// Hardware GPU timestamp duration in nanoseconds when measured synchronously.
    pub gpu_ns: Option<u64>,
}

/// Validates a host-to-compute-buffer upload range against `capacity` and 4-byte offset alignment.
pub fn checked_upload_range(
    up: &ComputeBufferUpload,
    capacity: usize,
) -> Result<Range<usize>, FfiError> {
    if !up.dst_offset.is_multiple_of(4) {
        return Err(FfiError::Backend(
            "compute buffer upload offset must be 4-byte aligned",
        ));
    }
    let start = usize::try_from(up.dst_offset).map_err(|_| FfiError::UploadOutOfBounds {
        offset: up.dst_offset as usize,
        len: up.data.len(),
        capacity,
    })?;
    let end = start
        .checked_add(up.data.len())
        .filter(|&e| e <= capacity)
        .ok_or(FfiError::UploadOutOfBounds {
            offset: start,
            len: up.data.len(),
            capacity,
        })?;
    Ok(start..end)
}

/// Validates a compute storage buffer binding range `[offset .. offset + size]` (or `offset .. capacity`
/// when `size == 0`) against `capacity` and [`COMPUTE_SSBO_OFFSET_ALIGN`].
pub fn checked_binding_range(
    offset: u64,
    size: u64,
    capacity: usize,
) -> Result<Range<usize>, FfiError> {
    if !offset.is_multiple_of(COMPUTE_SSBO_OFFSET_ALIGN as u64) {
        return Err(FfiError::Backend(
            "storage buffer binding offset must be 256-byte aligned",
        ));
    }
    let start = usize::try_from(offset).map_err(|_| FfiError::Backend("buffer offset overflow"))?;
    let eff_size = if size == 0 {
        capacity
            .checked_sub(start)
            .ok_or(FfiError::UploadOutOfBounds {
                offset: start,
                len: 0,
                capacity,
            })?
    } else {
        usize::try_from(size).map_err(|_| FfiError::Backend("buffer size overflow"))?
    };
    let end = start
        .checked_add(eff_size)
        .filter(|&e| eff_size > 0 && e <= capacity)
        .ok_or(FfiError::UploadOutOfBounds {
            offset: start,
            len: eff_size,
            capacity,
        })?;
    Ok(start..end)
}

/// Validates dispatch workgroup counts against hardware `limits` and push-constant size/alignment
/// against the pipeline's `push_capacity`.
pub fn validate_dispatch_shape(
    dispatch: &ComputeDispatch,
    limits: [u32; 3],
    push_capacity: usize,
) -> Result<(), FfiError> {
    if dispatch.workgroups.contains(&0)
        || dispatch.workgroups[0] > limits[0]
        || dispatch.workgroups[1] > limits[1]
        || dispatch.workgroups[2] > limits[2]
    {
        return Err(FfiError::Backend("invalid compute workgroup count"));
    }
    if dispatch.push_constants.len() > push_capacity
        || !dispatch.push_constants.len().is_multiple_of(4)
    {
        return Err(FfiError::Backend("invalid compute push-constant payload"));
    }
    Ok(())
}

/// Validates that `(binding, kind)` was declared in the pipeline's descriptor layout.
pub fn validate_declared_binding(
    declared: &[ComputeBindingDesc],
    binding: u32,
    kind: ComputeBindingKind,
) -> Result<(), FfiError> {
    if declared
        .iter()
        .any(|rb| rb.binding == binding && rb.kind == kind)
    {
        Ok(())
    } else {
        Err(FfiError::Backend(match kind {
            ComputeBindingKind::StorageBuffer => "storage buffer binding not declared in pipeline",
            ComputeBindingKind::StorageImage => "storage image binding not declared in pipeline",
        }))
    }
}

/// Returns whether `op` mutates pipeline/buffer registrations and therefore requires flushing
/// any prior queued uploads/dispatches before applying.
#[must_use]
pub const fn is_management_op(op: &ComputeOp) -> bool {
    matches!(
        op,
        ComputeOp::RegisterPipeline(_)
            | ComputeOp::DestroyPipeline(_)
            | ComputeOp::CreateBuffer(_)
            | ComputeOp::DestroyBuffer(_)
    )
}

/// Inline uploads and dispatches may wait for the next frame. A management operation
/// is an ordering barrier, so its synchronous batch must include the older inline work.
#[derive(Debug, Default)]
pub struct ComputeQueue {
    ops: Vec<ComputeOp>,
    dispatches: usize,
}
impl ComputeQueue {
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
    pub fn clear(&mut self) {
        self.ops.clear();
        self.dispatches = 0;
    }
    pub fn take(&mut self) -> Vec<ComputeOp> {
        self.dispatches = 0;
        core::mem::take(&mut self.ops)
    }
    pub fn enqueue(&mut self, op: ComputeOp) -> Result<Option<Vec<ComputeOp>>, FfiError> {
        if is_management_op(&op) {
            let mut ops = self.take();
            ops.push(op);
            return Ok(Some(ops));
        }
        if matches!(op, ComputeOp::Dispatch(_)) {
            if self.dispatches >= MAX_COMPUTE_BATCH_DISPATCHES {
                return Err(FfiError::Backend(
                    "exceeded maximum compute dispatches per frame slot",
                ));
            }
            self.dispatches += 1;
        }
        self.ops.push(op);
        Ok(None)
    }
    pub fn before_management(&mut self, ops: Vec<ComputeOp>) -> Vec<ComputeOp> {
        if self.is_empty() || !ops.iter().any(is_management_op) {
            return ops;
        }
        let mut queued = self.take();
        queued.extend(ops);
        queued
    }
}

/// Partitions a synchronous stream of [`ComputeOp`]s into management ops and bounded upload/dispatch
/// batches, flushing before each management op and before exceeding `max_dispatches_per_batch`.
///
/// GPU timestamps returned by `flush_batch` are accumulated with saturating addition.
pub fn run_compute_batches<C>(
    ctx: &mut C,
    ops: Vec<ComputeOp>,
    max_dispatches_per_batch: usize,
    mut apply_management: impl FnMut(&mut C, ComputeOp) -> Result<(), FfiError>,
    mut flush_batch: impl FnMut(&mut C, &[ComputeOp]) -> Result<Option<u64>, FfiError>,
) -> Result<Option<u64>, FfiError> {
    let mut total_gpu_ns: Option<u64> = None;
    let mut batch: Vec<ComputeOp> = Vec::new();
    let mut batch_dispatches = 0usize;

    let mut flush = |ctx: &mut C,
                     batch: &mut Vec<ComputeOp>,
                     batch_dispatches: &mut usize,
                     total: &mut Option<u64>|
     -> Result<(), FfiError> {
        if batch.is_empty() {
            return Ok(());
        }
        if let Some(ns) = flush_batch(ctx, batch)? {
            *total = Some(total.unwrap_or(0).saturating_add(ns));
        }
        batch.clear();
        *batch_dispatches = 0;
        Ok(())
    };

    for op in ops {
        if is_management_op(&op) {
            flush(ctx, &mut batch, &mut batch_dispatches, &mut total_gpu_ns)?;
            apply_management(ctx, op)?;
        } else {
            let is_disp = matches!(op, ComputeOp::Dispatch(_));
            if is_disp && batch_dispatches >= max_dispatches_per_batch {
                flush(ctx, &mut batch, &mut batch_dispatches, &mut total_gpu_ns)?;
            }
            if is_disp {
                batch_dispatches += 1;
            }
            batch.push(op);
        }
    }
    flush(ctx, &mut batch, &mut batch_dispatches, &mut total_gpu_ns)?;
    Ok(total_gpu_ns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_desc_validation_checks_magic_alignment_and_duplicates() {
        let valid_words = [0x0723_0203u32, 0x0001_0300, 0, 1, 0];
        let mut desc = ComputePipelineDesc::from_spirv_words(
            ComputePipelineId(1),
            &valid_words,
            "main",
            64,
            vec![
                ComputeBindingDesc {
                    binding: 0,
                    kind: ComputeBindingKind::StorageBuffer,
                },
                ComputeBindingDesc {
                    binding: 1,
                    kind: ComputeBindingKind::StorageImage,
                },
            ],
        );
        assert!(desc.validate().is_ok());

        // Duplicate binding rejected.
        desc.bindings.push(ComputeBindingDesc {
            binding: 1,
            kind: ComputeBindingKind::StorageBuffer,
        });
        assert!(desc.validate().is_err());
        desc.bindings.pop();

        // Oversized push constants rejected.
        desc.push_constant_size = (MAX_COMPUTE_PUSH_BYTES as u32) + 4;
        assert!(desc.validate().is_err());
        desc.push_constant_size = 64;

        // Bad SPIR-V magic rejected.
        desc.spirv[0] = 0xFF;
        assert!(desc.validate().is_err());
    }

    #[test]
    fn pipeline_desc_cross_os_payloads_and_local_size_extraction() {
        // Minimal SPIR-V header + OpExecutionMode %1 LocalSize 16 16 1.
        let words = [
            0x0723_0203u32,
            0x0001_0300,
            0,
            2,
            0,
            (6u32 << 16) | 16,
            1,
            17,
            16,
            16,
            1,
        ];
        let desc = ComputePipelineDesc::from_spirv_words(
            ComputePipelineId(2),
            &words,
            "main",
            32,
            Vec::new(),
        )
        .with_hlsl_cs50("[numthreads(16,16,1)] void main() {}")
        .with_msl("kernel void main0() {}", "main0");
        assert_eq!(desc.workgroup_size, [16, 16, 1]);
        assert_eq!(desc.resolved_msl_entry_point(), "main0");
        assert!(desc.validate().is_ok());

        // Empty payload rejected.
        let empty =
            ComputePipelineDesc::new(ComputePipelineId(3), "main", [256, 1, 1], 0, Vec::new());
        assert!(empty.validate().is_err());

        // HLSL-only pipeline with valid DXBC accepted; bad DXBC magic rejected.
        let mut dxbc = vec![0u8; 32];
        dxbc[..4].copy_from_slice(b"DXBC");
        let dxbc_ok = empty.clone().with_dxbc_cs50(dxbc);
        assert!(dxbc_ok.validate().is_ok());
        assert!(
            empty
                .clone()
                .with_dxbc_cs50(&b"NOPE"[..])
                .validate()
                .is_err()
        );

        // Partial zero workgroup_size rejected.
        let bad_wg = empty
            .with_msl("kernel void k() {}", "k")
            .with_workgroup_size([256, 0, 1]);
        assert!(bad_wg.validate().is_err());
    }

    #[test]
    fn buffer_desc_validation_enforces_alignment_and_range() {
        assert!(
            ComputeBufferDesc {
                id: ComputeBufferId(0),
                size: 0
            }
            .validate(1024)
            .is_err()
        );
        assert!(
            ComputeBufferDesc {
                id: ComputeBufferId(0),
                size: 6
            }
            .validate(1024)
            .is_err()
        );
        assert!(
            ComputeBufferDesc {
                id: ComputeBufferId(0),
                size: 2048
            }
            .validate(1024)
            .is_err()
        );
        assert!(
            ComputeBufferDesc {
                id: ComputeBufferId(0),
                size: 1024
            }
            .validate(1024)
            .is_ok()
        );
    }

    #[test]
    fn checked_upload_range_validates_alignment_bounds_and_overflow() {
        let up = |dst_offset: u64, len: usize| ComputeBufferUpload {
            buffer: ComputeBufferId(1),
            dst_offset,
            data: vec![0u8; len],
        };
        assert_eq!(checked_upload_range(&up(0, 0), 64), Ok(0..0));
        assert_eq!(checked_upload_range(&up(4, 60), 64), Ok(4..64));
        assert!(checked_upload_range(&up(2, 4), 64).is_err());
        assert!(matches!(
            checked_upload_range(&up(60, 8), 64),
            Err(FfiError::UploadOutOfBounds {
                offset: 60,
                len: 8,
                capacity: 64
            })
        ));
        assert!(matches!(
            checked_upload_range(&up(u64::MAX - 3, 8), 64),
            Err(FfiError::UploadOutOfBounds { .. })
        ));
    }

    #[test]
    fn checked_binding_range_validates_alignment_tail_zero_and_bounds() {
        assert_eq!(checked_binding_range(0, 0, 512), Ok(0..512));
        assert_eq!(checked_binding_range(256, 0, 512), Ok(256..512));
        assert_eq!(checked_binding_range(256, 128, 512), Ok(256..384));
        // Unaligned offset rejected.
        assert!(checked_binding_range(128, 64, 512).is_err());
        // Tail size == 0 at exact capacity produces empty effective range and is rejected.
        assert!(matches!(
            checked_binding_range(512, 0, 512),
            Err(FfiError::UploadOutOfBounds { .. })
        ));
        // Offset past capacity rejected.
        assert!(matches!(
            checked_binding_range(768, 0, 512),
            Err(FfiError::UploadOutOfBounds { .. })
        ));
        // Explicit range extending past capacity rejected.
        assert!(matches!(
            checked_binding_range(256, 300, 512),
            Err(FfiError::UploadOutOfBounds { .. })
        ));
        // Overflowing explicit size rejected.
        assert!(matches!(
            checked_binding_range(256, u64::MAX, 512),
            Err(FfiError::UploadOutOfBounds { .. })
        ));
    }

    #[test]
    fn validate_dispatch_shape_and_declared_binding_reject_invalid_inputs() {
        let mut d = ComputeDispatch {
            pipeline: ComputePipelineId(1),
            workgroups: [4, 2, 1],
            bindings: Vec::new(),
            push_constants: vec![0u8; 16],
        };
        let limits = [64, 32, 8];
        assert!(validate_dispatch_shape(&d, limits, 16).is_ok());

        d.workgroups = [0, 1, 1];
        assert!(validate_dispatch_shape(&d, limits, 16).is_err());
        d.workgroups = [65, 1, 1];
        assert!(validate_dispatch_shape(&d, limits, 16).is_err());
        d.workgroups = [1, 33, 1];
        assert!(validate_dispatch_shape(&d, limits, 16).is_err());
        d.workgroups = [1, 1, 9];
        assert!(validate_dispatch_shape(&d, limits, 16).is_err());
        d.workgroups = [1, 1, 1];

        d.push_constants = vec![0u8; 6]; // not 4-byte aligned
        assert!(validate_dispatch_shape(&d, limits, 16).is_err());
        d.push_constants = vec![0u8; 20]; // exceeds push capacity
        assert!(validate_dispatch_shape(&d, limits, 16).is_err());

        let declared = [ComputeBindingDesc {
            binding: 0,
            kind: ComputeBindingKind::StorageBuffer,
        }];
        assert!(validate_declared_binding(&declared, 0, ComputeBindingKind::StorageBuffer).is_ok());
        assert!(validate_declared_binding(&declared, 0, ComputeBindingKind::StorageImage).is_err());
        assert!(
            validate_declared_binding(&declared, 1, ComputeBindingKind::StorageBuffer).is_err()
        );
    }

    #[test]
    fn run_compute_batches_flushes_on_management_ops_and_dispatch_limit() {
        let mk_disp = |id: u32| {
            ComputeOp::Dispatch(ComputeDispatch {
                pipeline: ComputePipelineId(id),
                workgroups: [1, 1, 1],
                bindings: Vec::new(),
                push_constants: Vec::new(),
            })
        };
        let mk_up = |id: u32| {
            ComputeOp::UploadBuffer(ComputeBufferUpload {
                buffer: ComputeBufferId(id),
                dst_offset: 0,
                data: vec![1, 2, 3, 4],
            })
        };

        let mut pending = ComputeQueue::default();
        assert!(pending.enqueue(mk_disp(1)).unwrap().is_none());
        let queued = pending
            .enqueue(ComputeOp::DestroyPipeline(ComputePipelineId(1)))
            .unwrap()
            .unwrap();
        assert!(matches!(
            &queued[..],
            [ComputeOp::Dispatch(_), ComputeOp::DestroyPipeline(_)]
        ));
        assert!(pending.is_empty());
        let ops = vec![
            ComputeOp::CreateBuffer(ComputeBufferDesc {
                id: ComputeBufferId(1),
                size: 64,
            }),
            mk_up(1),
            mk_disp(1),
            mk_disp(2),
            // 3rd dispatch exceeds max_dispatches_per_batch=2 -> flushes [up1, disp1, disp2] first
            mk_disp(3),
            // Management op flushes [disp3] before destroying buffer
            ComputeOp::DestroyBuffer(ComputeBufferId(1)),
            mk_up(2),
        ];

        let mut events: Vec<String> = Vec::new();
        let total = run_compute_batches(
            &mut events,
            ops,
            2,
            |log, op| {
                log.push(format!("mgmt:{:?}", core::mem::discriminant(&op)));
                Ok(())
            },
            |log, batch| {
                log.push(format!("batch:{}", batch.len()));
                Ok(Some(100))
            },
        )
        .expect("run batches");

        assert_eq!(total, Some(300));
        assert_eq!(events.len(), 5);
        assert!(events[0].starts_with("mgmt:"));
        assert_eq!(events[1], "batch:3");
        assert_eq!(events[2], "batch:1");
        assert!(events[3].starts_with("mgmt:"));
        assert_eq!(events[4], "batch:1");
    }
}
