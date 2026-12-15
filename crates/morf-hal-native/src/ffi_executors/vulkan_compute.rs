//! Generic Vulkan 1.1+ zero-readback GPU compute hook.
//!
//! Used by [`VulkanDevice`] inside `vulkan.rs`: manages application-registered compute pipelines
//! (`ComputePipelineId`), persistent `DEVICE_LOCAL` storage buffers (`ComputeBufferId`), per-slot
//! host-visible staging memory + resettable descriptor pools, and records the full barrier chain
//! (`COMPUTE -> TRANSFER -> COMPUTE -> COMPUTE -> FRAGMENT`) inline inside the graphics command
//! buffer with zero extra `vkQueueSubmit` calls or fence stalls.

use super::*;
use morf_hal_core::compute::{
    ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc, ComputeBufferId,
    ComputeCapability, ComputeOp, ComputePipelineDesc, ComputePipelineId, MAX_COMPUTE_BINDINGS,
    MAX_COMPUTE_PUSH_BYTES,
};
use std::collections::BTreeMap;
use std::ffi::CString;

/// Minimum Vulkan 1.0 guaranteed compute shared memory and workgroup X limits.
const MIN_COMPUTE_SHARED_BYTES: u32 = 16_384;
const MIN_COMPUTE_WORKGROUP_X: u32 = 128;
/// Maximum compute dispatches batched into a single frame slot's resettable descriptor pool.
const MAX_SLOT_DISPATCHES: u32 = 128;
/// Default per-slot host-visible staging buffer size (`4 MiB`, `2 × 4 MiB = 8 MiB` across slots).
const DEFAULT_STAGING_SLOT_BYTES: usize = 4 * 1024 * 1024;
/// Size of the internal 16-byte dummy SSBO bound for omitted `StorageBuffer` descriptors.
const DUMMY_SSBO_BYTES: usize = 16;

/// Queries hardware compute capability from typed Vulkan physical-device limits and format features.
pub(super) fn query_compute_capability(
    limits: &vk::PhysicalDeviceLimits,
    queue_flags: vk::QueueFlags,
    rgba8_optimal_features: vk::FormatFeatureFlags,
) -> ComputeCapability {
    let has_compute_queue = queue_flags.contains(vk::QueueFlags::COMPUTE);
    let has_storage_rgba8 = rgba8_optimal_features.contains(vk::FormatFeatureFlags::STORAGE_IMAGE);
    let supported = has_compute_queue
        && has_storage_rgba8
        && limits.max_compute_shared_memory_size >= MIN_COMPUTE_SHARED_BYTES
        && limits.max_compute_work_group_invocations >= MIN_COMPUTE_WORKGROUP_X
        && limits.max_compute_work_group_size[0] >= MIN_COMPUTE_WORKGROUP_X;
    ComputeCapability {
        supported,
        max_shared_memory_bytes: limits.max_compute_shared_memory_size,
        max_workgroup_invocations: limits.max_compute_work_group_invocations,
        max_workgroup_size: limits.max_compute_work_group_size,
        max_workgroup_count: limits.max_compute_work_group_count,
        max_storage_buffer_range: limits.max_storage_buffer_range,
    }
}

/// RAII cleanup guard preventing Vulkan buffer/memory leaks on partial initialization failure.
struct ScopedVulkanBuffer<'a> {
    dev: &'a VulkanDevice,
    d: &'a ash::Device,
    buf: VulkanBuffer,
}

impl<'a> ScopedVulkanBuffer<'a> {
    fn new_mapped_staging(
        dev: &'a VulkanDevice,
        d: &'a ash::Device,
        cap: usize,
        usage: vk::BufferUsageFlags,
    ) -> Result<(VulkanBuffer, *mut u8), FfiError> {
        let sci = vk::BufferCreateInfo::default()
            .size(cap as u64)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: stack create-info on live device.
        let handle = vk_res("vkCreateBuffer(compute_staging)", unsafe {
            d.create_buffer(&sci, None)
        })?;
        let mut guard = Self {
            dev,
            d,
            buf: VulkanBuffer {
                buffer: handle,
                memory: vk::DeviceMemory::null(),
                capacity: cap,
            },
        };
        // SAFETY: live buffer handle on `d`.
        let req = unsafe { d.get_buffer_memory_requirements(handle) };
        guard.buf.memory = dev.allocate(
            d,
            req,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )?;
        // SAFETY: fresh buffer and host-visible coherent allocation sized to `req`.
        vk_res("vkBindBufferMemory(compute_staging)", unsafe {
            d.bind_buffer_memory(handle, guard.buf.memory, 0)
        })?;
        // SAFETY: host-visible allocation of `cap` bytes, mapped once for its lifetime.
        let mapped = vk_res("vkMapMemory(compute_staging)", unsafe {
            d.map_memory(guard.buf.memory, 0, cap as u64, vk::MemoryMapFlags::empty())
        })?;
        if mapped.is_null() {
            return Err(FfiError::Backend(
                "vkMapMemory(compute_staging) returned null",
            ));
        }
        let buf = core::mem::take(&mut guard.buf);
        Ok((buf, mapped.cast()))
    }
}

impl Drop for ScopedVulkanBuffer<'_> {
    fn drop(&mut self) {
        let buf = core::mem::take(&mut self.buf);
        self.dev.destroy_buffer(self.d, buf);
    }
}

/// One application-registered Vulkan compute pipeline and its descriptor/pipeline layouts.
#[derive(Debug)]
struct RegisteredPipeline {
    module: vk::ShaderModule,
    set_layout: vk::DescriptorSetLayout,
    pipe_layout: vk::PipelineLayout,
    pipe: vk::Pipeline,
    push_constant_size: u32,
    bindings: Vec<ComputeBindingDesc>,
}

impl RegisteredPipeline {
    fn create(
        dev: &VulkanDevice,
        d: &ash::Device,
        desc: &ComputePipelineDesc,
    ) -> Result<Self, FfiError> {
        desc.validate()?;
        let words: Vec<u32> = desc
            .spirv
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_le_bytes(c))
            .collect();
        let entry = CString::new(desc.entry_point.as_str())
            .map_err(|_| FfiError::Backend("invalid compute shader entry point"))?;

        let mut rp = Self {
            module: vk::ShaderModule::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            pipe_layout: vk::PipelineLayout::null(),
            pipe: vk::Pipeline::null(),
            push_constant_size: desc.push_constant_size,
            bindings: desc.bindings.clone(),
        };

        let init = (|| -> Result<(), FfiError> {
            let sm = vk::ShaderModuleCreateInfo::default().code(&words);
            // SAFETY: `words` is a 4-byte-aligned valid SPIR-V binary living through the call.
            rp.module = vk_res("vkCreateShaderModule(compute)", unsafe {
                d.create_shader_module(&sm, None)
            })?;

            let vk_bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = desc
                .bindings
                .iter()
                .map(|b| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(b.binding)
                        .descriptor_type(match b.kind {
                            ComputeBindingKind::StorageBuffer => vk::DescriptorType::STORAGE_BUFFER,
                            ComputeBindingKind::StorageImage => vk::DescriptorType::STORAGE_IMAGE,
                        })
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            let slci = vk::DescriptorSetLayoutCreateInfo::default().bindings(&vk_bindings);
            // SAFETY: stack create-info and `vk_bindings` live through the call.
            rp.set_layout = vk_res("vkCreateDescriptorSetLayout(compute)", unsafe {
                d.create_descriptor_set_layout(&slci, None)
            })?;

            let set_layouts = [rp.set_layout];
            let push_range = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .offset(0)
                .size(desc.push_constant_size)];
            let mut plci = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts);
            if desc.push_constant_size > 0 {
                plci = plci.push_constant_ranges(&push_range);
            }
            // SAFETY: stack create-info referencing live `set_layout` and optional `push_range`.
            rp.pipe_layout = vk_res("vkCreatePipelineLayout(compute)", unsafe {
                d.create_pipeline_layout(&plci, None)
            })?;

            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(rp.module)
                .name(&entry);
            let ci = vk::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(rp.pipe_layout);
            // SAFETY: create-info references live `module`, `entry`, and `pipe_layout`.
            let pipes = match unsafe { d.create_compute_pipelines(dev.pipeline_cache, &[ci], None) }
            {
                Ok(p) => p,
                Err((partial, res)) => {
                    for p in partial {
                        if !p.is_null() {
                            // SAFETY: partial pipeline created on `d`, never exposed.
                            unsafe { d.destroy_pipeline(p, None) };
                        }
                    }
                    return Err(vk_err("vkCreateComputePipelines", res));
                }
            };
            rp.pipe = pipes[0];
            dev.pipeline_cache_dirty.set(true);
            Ok(())
        })();

        match init {
            Ok(()) => Ok(rp),
            Err(e) => {
                rp.destroy(d);
                Err(e)
            }
        }
    }

    fn destroy(&mut self, d: &ash::Device) {
        // SAFETY: every handle belongs to `d`, device is idle (or init failed), and is freed once.
        unsafe {
            if !self.pipe.is_null() {
                d.destroy_pipeline(self.pipe, None);
                self.pipe = vk::Pipeline::null();
            }
            if !self.pipe_layout.is_null() {
                d.destroy_pipeline_layout(self.pipe_layout, None);
                self.pipe_layout = vk::PipelineLayout::null();
            }
            if !self.set_layout.is_null() {
                d.destroy_descriptor_set_layout(self.set_layout, None);
                self.set_layout = vk::DescriptorSetLayout::null();
            }
            if !self.module.is_null() {
                d.destroy_shader_module(self.module, None);
                self.module = vk::ShaderModule::null();
            }
        }
    }
}

/// Per-frame-slot resettable descriptor pool and lazy host-visible staging buffer.
#[derive(Debug)]
struct ComputeSlot {
    desc_pool: vk::DescriptorPool,
    staging: VulkanBuffer,
    staging_ptr: *mut u8,
}

impl Default for ComputeSlot {
    fn default() -> Self {
        Self {
            desc_pool: vk::DescriptorPool::null(),
            staging: VulkanBuffer::default(),
            staging_ptr: null_mut(),
        }
    }
}

impl ComputeSlot {
    fn ensure_staging(
        &mut self,
        dev: &VulkanDevice,
        d: &ash::Device,
        needed_bytes: usize,
    ) -> Result<(), FfiError> {
        let target = needed_bytes.max(DEFAULT_STAGING_SLOT_BYTES);
        if self.staging.capacity >= target {
            return Ok(());
        }
        let grow = target.next_power_of_two().max(DEFAULT_STAGING_SLOT_BYTES);
        let (buf, ptr) = ScopedVulkanBuffer::new_mapped_staging(
            dev,
            d,
            grow,
            vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST,
        )?;
        dev.destroy_buffer(d, core::mem::take(&mut self.staging));
        self.staging = buf;
        self.staging_ptr = ptr;
        Ok(())
    }

    fn destroy(&mut self, dev: &VulkanDevice, d: &ash::Device) {
        if !self.desc_pool.is_null() {
            // SAFETY: live descriptor pool on idle device, destroyed once.
            unsafe { d.destroy_descriptor_pool(self.desc_pool, None) };
            self.desc_pool = vk::DescriptorPool::null();
        }
        dev.destroy_buffer(d, core::mem::take(&mut self.staging));
        self.staging_ptr = null_mut();
    }
}

/// Queued compute operation awaiting the next graphics command buffer.
#[derive(Debug)]
pub(super) struct PendingCompute(ComputeOp);

struct PreparedDispatch {
    pipe: vk::Pipeline,
    pipe_layout: vk::PipelineLayout,
    desc_set: vk::DescriptorSet,
    push: [u8; MAX_COMPUTE_PUSH_BYTES],
    push_len: u32,
    workgroups: [u32; 3],
    target_images: Vec<vk::Image>,
    read_buffers: Vec<vk::Buffer>,
    write_buffers: Vec<vk::Buffer>,
}

enum PreparedStep {
    CopyBuffer {
        src_buf: vk::Buffer,
        dst_buf: vk::Buffer,
        region: vk::BufferCopy,
    },
    Dispatch(PreparedDispatch),
}

/// Prepared per-slot GPU compute batch ready to record into an active command buffer.
pub(super) struct PreparedComputeBatch {
    init_dummy_img: vk::Image,
    steps: Vec<PreparedStep>,
}

#[inline]
fn memory_barrier(
    d: &ash::Device,
    cmd: vk::CommandBuffer,
    src_stage: vk::PipelineStageFlags,
    dst_stage: vk::PipelineStageFlags,
    src_access: vk::AccessFlags,
    dst_access: vk::AccessFlags,
) {
    let barrier = vk::MemoryBarrier::default()
        .src_access_mask(src_access)
        .dst_access_mask(dst_access);
    // SAFETY: active recording command buffer and stack barrier struct valid for call duration.
    unsafe {
        d.cmd_pipeline_barrier(
            cmd,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[barrier],
            &[],
            &[],
        );
    }
}

impl PreparedComputeBatch {
    /// Records the barrier chain (`COMPUTE -> TRANSFER -> COMPUTE -> COMPUTE -> FRAGMENT`)
    /// directly before graphics draws with zero extra `vkQueueSubmit` calls or fence stalls.
    pub(super) fn record(&self, d: &ash::Device, cmd: vk::CommandBuffer) {
        if self.steps.is_empty() && self.init_dummy_img.is_null() {
            return;
        }
        if !self.init_dummy_img.is_null() {
            image_barrier(
                d,
                cmd,
                self.init_dummy_img,
                [vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL],
                [vk::AccessFlags::empty(), vk::AccessFlags::SHADER_WRITE],
                [
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                ],
            );
        }

        let mut transfer_dirty = false;
        // Cross-frame guard: prior in-flight compute frames may still be reading or writing
        // persistent buffers on the same queue before this batch overwrites them.
        let mut compute_since_transfer_guard = true;
        let mut cross_frame_write_guard_done = false;
        let mut dirty_written_buffers: Vec<vk::Buffer> = Vec::new();
        let mut transitioned_images: Vec<vk::Image> = Vec::new();

        for step in &self.steps {
            match step {
                PreparedStep::CopyBuffer {
                    src_buf,
                    dst_buf,
                    region,
                } => {
                    if compute_since_transfer_guard {
                        memory_barrier(
                            d,
                            cmd,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
                            vk::AccessFlags::TRANSFER_WRITE,
                        );
                        compute_since_transfer_guard = false;
                        dirty_written_buffers.clear();
                    }
                    // SAFETY: recording buffer; validated staging and destination byte bounds.
                    unsafe { d.cmd_copy_buffer(cmd, *src_buf, *dst_buf, &[*region]) };
                    transfer_dirty = true;
                }
                PreparedStep::Dispatch(disp) => {
                    if transfer_dirty {
                        memory_barrier(
                            d,
                            cmd,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::AccessFlags::TRANSFER_WRITE,
                            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
                        );
                        transfer_dirty = false;
                    }
                    let writes_any = !disp.write_buffers.is_empty();
                    let reads_dirty = disp
                        .read_buffers
                        .iter()
                        .any(|b| dirty_written_buffers.contains(b))
                        || disp
                            .write_buffers
                            .iter()
                            .any(|b| dirty_written_buffers.contains(b));

                    if writes_any && !cross_frame_write_guard_done {
                        memory_barrier(
                            d,
                            cmd,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
                            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
                        );
                        cross_frame_write_guard_done = true;
                        dirty_written_buffers.clear();
                    } else if reads_dirty {
                        memory_barrier(
                            d,
                            cmd,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::AccessFlags::SHADER_WRITE,
                            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
                        );
                        dirty_written_buffers.clear();
                    }

                    for &img in &disp.target_images {
                        if !transitioned_images.contains(&img) {
                            image_barrier(
                                d,
                                cmd,
                                img,
                                [
                                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                    vk::ImageLayout::GENERAL,
                                ],
                                [vk::AccessFlags::SHADER_READ, vk::AccessFlags::SHADER_WRITE],
                                [
                                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                                    vk::PipelineStageFlags::COMPUTE_SHADER,
                                ],
                            );
                            transitioned_images.push(img);
                        } else {
                            image_barrier(
                                d,
                                cmd,
                                img,
                                [vk::ImageLayout::GENERAL, vk::ImageLayout::GENERAL],
                                [vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_WRITE],
                                [
                                    vk::PipelineStageFlags::COMPUTE_SHADER,
                                    vk::PipelineStageFlags::COMPUTE_SHADER,
                                ],
                            );
                        }
                    }

                    // SAFETY: recording buffer; pipeline, layout, descriptor set, and push bytes are valid.
                    unsafe {
                        d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, disp.pipe);
                        d.cmd_bind_descriptor_sets(
                            cmd,
                            vk::PipelineBindPoint::COMPUTE,
                            disp.pipe_layout,
                            0,
                            &[disp.desc_set],
                            &[],
                        );
                        if disp.push_len > 0 {
                            d.cmd_push_constants(
                                cmd,
                                disp.pipe_layout,
                                vk::ShaderStageFlags::COMPUTE,
                                0,
                                &disp.push[..disp.push_len as usize],
                            );
                        }
                        d.cmd_dispatch(
                            cmd,
                            disp.workgroups[0],
                            disp.workgroups[1],
                            disp.workgroups[2],
                        );
                    }

                    for &b in &disp.write_buffers {
                        if !dirty_written_buffers.contains(&b) {
                            dirty_written_buffers.push(b);
                        }
                    }
                    compute_since_transfer_guard = true;
                }
            }
        }

        if transfer_dirty {
            memory_barrier(
                d,
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::SHADER_READ,
            );
        }
        for img in transitioned_images {
            image_barrier(
                d,
                cmd,
                img,
                [
                    vk::ImageLayout::GENERAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                ],
                [vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_READ],
                [
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                ],
            );
        }
    }
}

/// Owned Vulkan resources for the generic zero-readback compute hook.
#[derive(Debug)]
pub(super) struct VulkanCompute {
    pipelines: BTreeMap<ComputePipelineId, RegisteredPipeline>,
    buffers: BTreeMap<ComputeBufferId, VulkanBuffer>,
    slots: [ComputeSlot; FRAMES_IN_FLIGHT],
    dummy_ssbo: VulkanBuffer,
    dummy_storage_img: VulkanImage,
    dummy_img_ready: bool,
    timer_pool: vk::QueryPool,
}

impl VulkanCompute {
    pub(super) fn create(dev: &VulkanDevice, d: &ash::Device) -> Result<Self, FfiError> {
        let mut comp = Self {
            pipelines: BTreeMap::new(),
            buffers: BTreeMap::new(),
            slots: core::array::from_fn(|_| ComputeSlot::default()),
            dummy_ssbo: VulkanBuffer::default(),
            dummy_storage_img: VulkanImage::default(),
            dummy_img_ready: false,
            timer_pool: vk::QueryPool::null(),
        };

        let init = (|| -> Result<(), FfiError> {
            comp.dummy_ssbo = dev.create_device_buffer(
                d,
                DUMMY_SSBO_BYTES,
                vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            )?;
            comp.dummy_storage_img = dev.create_image_in(
                d,
                1,
                1,
                vk::Format::R8G8B8A8_UNORM,
                vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_DST,
                None,
            )?;

            let pool_sizes = [
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(MAX_SLOT_DISPATCHES * MAX_COMPUTE_BINDINGS as u32),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(MAX_SLOT_DISPATCHES * 4),
            ];
            let dpci = vk::DescriptorPoolCreateInfo::default()
                .max_sets(MAX_SLOT_DISPATCHES)
                .pool_sizes(&pool_sizes);
            for slot in &mut comp.slots {
                // SAFETY: stack create-info on live device.
                slot.desc_pool = vk_res("vkCreateDescriptorPool(compute)", unsafe {
                    d.create_descriptor_pool(&dpci, None)
                })?;
            }

            if dev.timer.1 > 0.0 {
                let qci = vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(2);
                // SAFETY: stack create-info on live device.
                comp.timer_pool = vk_res("vkCreateQueryPool(compute)", unsafe {
                    d.create_query_pool(&qci, None)
                })?;
            }
            Ok(())
        })();

        match init {
            Ok(()) => Ok(comp),
            Err(e) => {
                comp.destroy(dev, d);
                Err(e)
            }
        }
    }

    fn buffer_bytes(&self) -> (usize, usize) {
        let device_local: usize = self.buffers.values().map(|b| b.capacity).sum();
        let host_staging: usize = self.slots.iter().map(|s| s.staging.capacity).sum();
        (device_local, host_staging)
    }

    pub(super) fn destroy(&mut self, dev: &VulkanDevice, d: &ash::Device) {
        for mut rp in core::mem::take(&mut self.pipelines).into_values() {
            rp.destroy(d);
        }
        for buf in core::mem::take(&mut self.buffers).into_values() {
            dev.destroy_buffer(d, buf);
        }
        dev.destroy_buffer(d, core::mem::take(&mut self.dummy_ssbo));
        dev.destroy_image(d, core::mem::take(&mut self.dummy_storage_img));
        self.dummy_img_ready = false;
        if !self.timer_pool.is_null() {
            // SAFETY: live query pool on idle device, destroyed once.
            unsafe { d.destroy_query_pool(self.timer_pool, None) };
            self.timer_pool = vk::QueryPool::null();
        }
        for slot in &mut self.slots {
            slot.destroy(dev, d);
        }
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

fn is_management_op(op: &ComputeOp) -> bool {
    matches!(
        op,
        ComputeOp::RegisterPipeline(_)
            | ComputeOp::DestroyPipeline(_)
            | ComputeOp::CreateBuffer(_)
            | ComputeOp::DestroyBuffer(_)
    )
}

impl VulkanDevice {
    /// Hardware compute capability queried at device creation.
    #[must_use]
    pub const fn compute_capability(&self) -> ComputeCapability {
        self.compute_cap
    }

    /// Whether this Vulkan device supports generic zero-readback GPU compute pipelines.
    #[must_use]
    pub const fn supports_compute(&self) -> bool {
        self.compute_cap.supported
    }

    /// Returns `(device_local_bytes, host_staging_bytes)` currently allocated by compute buffers and staging.
    #[must_use]
    pub fn compute_buffer_bytes(&self) -> (usize, usize) {
        self.compute
            .as_ref()
            .map_or((0, 0), VulkanCompute::buffer_bytes)
    }

    fn ensure_compute(&mut self) -> Result<(), FfiError> {
        if !self.compute_cap.supported {
            return Err(FfiError::Backend(
                "Vulkan device lacks compute or storage-image support",
            ));
        }
        if self.compute.is_none() {
            let d = self.dev()?.clone();
            self.compute = Some(VulkanCompute::create(self, &d)?);
        }
        Ok(())
    }

    fn find_storage_atlas(
        &self,
        id: AtlasTextureId,
    ) -> Result<(AtlasTextureDesc, VulkanImage), FfiError> {
        self.atlases
            .iter()
            .find(|(d, _)| d.id == id)
            .copied()
            .ok_or(FfiError::UnknownAtlas(id))
    }

    /// Registers (or replaces) a compute pipeline on this Vulkan device.
    pub fn register_compute_pipeline(&mut self, desc: ComputePipelineDesc) -> Result<(), FfiError> {
        desc.validate()?;
        self.ensure_compute()?;
        let replacing = self
            .compute
            .as_ref()
            .is_some_and(|c| c.pipelines.contains_key(&desc.id));
        if replacing {
            self.finish()?;
        }
        let d = self.dev()?.clone();
        let rp = RegisteredPipeline::create(self, &d, &desc)?;
        let comp = self.compute.as_mut().expect("compute ensured");
        if let Some(mut old) = comp.pipelines.insert(desc.id, rp) {
            old.destroy(&d);
        }
        Ok(())
    }

    /// Destroys a registered compute pipeline if present.
    pub fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
        let has = self
            .compute
            .as_ref()
            .is_some_and(|c| c.pipelines.contains_key(&id));
        if !has {
            return Ok(());
        }
        self.finish()?;
        let d = self.dev()?.clone();
        if let Some(mut old) = self.compute.as_mut().and_then(|c| c.pipelines.remove(&id)) {
            old.destroy(&d);
        }
        Ok(())
    }

    /// Allocates (or replaces) a persistent `DEVICE_LOCAL` compute storage buffer.
    pub fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
        desc.validate(self.compute_cap.max_storage_buffer_range)?;
        self.ensure_compute()?;
        let replacing = self
            .compute
            .as_ref()
            .is_some_and(|c| c.buffers.contains_key(&desc.id));
        if replacing {
            self.finish()?;
        }
        let d = self.dev()?.clone();
        let size = usize::try_from(desc.size)
            .map_err(|_| FfiError::Backend("compute buffer size exceeds address space"))?;
        let buf = self.create_device_buffer(
            &d,
            size,
            vk::BufferUsageFlags::TRANSFER_SRC
                | vk::BufferUsageFlags::TRANSFER_DST
                | vk::BufferUsageFlags::STORAGE_BUFFER,
        )?;
        let comp = self.compute.as_mut().expect("compute ensured");
        if let Some(old) = comp.buffers.insert(desc.id, buf) {
            self.destroy_buffer(&d, old);
        }
        Ok(())
    }

    /// Destroys a registered compute storage buffer if present.
    pub fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
        let has = self
            .compute
            .as_ref()
            .is_some_and(|c| c.buffers.contains_key(&id));
        if !has {
            return Ok(());
        }
        self.finish()?;
        let d = self.dev()?.clone();
        if let Some(old) = self.compute.as_mut().and_then(|c| c.buffers.remove(&id)) {
            self.destroy_buffer(&d, old);
        }
        Ok(())
    }

    fn apply_management_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        match op {
            ComputeOp::RegisterPipeline(desc) => self.register_compute_pipeline(desc),
            ComputeOp::DestroyPipeline(id) => self.destroy_compute_pipeline(id),
            ComputeOp::CreateBuffer(desc) => self.create_compute_buffer(desc),
            ComputeOp::DestroyBuffer(id) => self.destroy_compute_buffer(id),
            ComputeOp::UploadBuffer(_) | ComputeOp::Dispatch(_) => Ok(()),
        }
    }

    /// Queues one generic [`ComputeOp`] to execute inline inside the next graphics command buffer.
    pub fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
        if !self.compute_cap.supported {
            return Err(FfiError::Backend(
                "Vulkan device lacks compute or storage-image support",
            ));
        }
        if is_management_op(&op) {
            return self.apply_management_op(op);
        }
        let dispatch_count = self
            .pending_compute
            .iter()
            .filter(|p| matches!(p.0, ComputeOp::Dispatch(_)))
            .count();
        if matches!(op, ComputeOp::Dispatch(_)) && dispatch_count >= MAX_SLOT_DISPATCHES as usize {
            return Err(FfiError::Backend(
                "exceeded maximum compute dispatches per frame slot",
            ));
        }
        self.pending_compute.push(PendingCompute(op));
        Ok(())
    }

    /// Discards any queued compute ops (called on editor compute error fallback).
    pub fn clear_queued_compute(&mut self) {
        self.pending_compute.clear();
    }

    /// Stages all queued compute ops into slot `k` (called after `wait_slot(k)` inside `submit_frame`).
    pub(super) fn prepare_slot_compute(
        &mut self,
        k: usize,
    ) -> Result<Option<PreparedComputeBatch>, FfiError> {
        if self.pending_compute.is_empty() {
            return Ok(None);
        }
        let pending = core::mem::take(&mut self.pending_compute);
        let ops: Vec<ComputeOp> = pending.into_iter().map(|p| p.0).collect();
        self.stage_compute_ops(k, &ops).map(Some)
    }

    fn stage_compute_ops(
        &mut self,
        k: usize,
        ops: &[ComputeOp],
    ) -> Result<PreparedComputeBatch, FfiError> {
        self.ensure_compute()?;
        let dev_ash = self.dev()?.clone();
        let max_wg = self.compute_cap.max_workgroup_count;

        // Pass 1: validate ops and compute total staging bytes required for this batch.
        let mut total_staging_bytes = 0usize;
        let mut dispatch_count = 0usize;
        {
            let comp = self.compute.as_ref().expect("compute ensured");
            for op in ops {
                match op {
                    ComputeOp::UploadBuffer(up) => {
                        let buf = comp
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
                    ComputeOp::Dispatch(disp) => {
                        dispatch_count += 1;
                        let rp = comp
                            .pipelines
                            .get(&disp.pipeline)
                            .ok_or(FfiError::Backend("unknown compute pipeline"))?;
                        if disp.workgroups.contains(&0)
                            || disp.workgroups[0] > max_wg[0]
                            || disp.workgroups[1] > max_wg[1]
                            || disp.workgroups[2] > max_wg[2]
                        {
                            return Err(FfiError::Backend("invalid compute workgroup count"));
                        }
                        if disp.push_constants.len() > rp.push_constant_size as usize
                            || !disp.push_constants.len().is_multiple_of(4)
                        {
                            return Err(FfiError::Backend("invalid compute push-constant payload"));
                        }
                        for b in &disp.bindings {
                            match *b {
                                ComputeBinding::StorageBuffer {
                                    binding,
                                    buffer,
                                    offset,
                                    size,
                                    ..
                                } => {
                                    if !rp.bindings.iter().any(|rb| {
                                        rb.binding == binding
                                            && rb.kind == ComputeBindingKind::StorageBuffer
                                    }) {
                                        return Err(FfiError::Backend(
                                            "storage buffer binding not declared in pipeline",
                                        ));
                                    }
                                    let vb = comp
                                        .buffers
                                        .get(&buffer)
                                        .ok_or(FfiError::Backend("unknown compute buffer"))?;
                                    if !offset.is_multiple_of(SSBO_OFFSET_ALIGN as u64) {
                                        return Err(FfiError::Backend(
                                            "storage buffer binding offset must be 256-byte aligned",
                                        ));
                                    }
                                    let off_usize = usize::try_from(offset)
                                        .map_err(|_| FfiError::Backend("buffer offset overflow"))?;
                                    let eff_size = if size == 0 {
                                        vb.capacity.checked_sub(off_usize).ok_or(
                                            FfiError::UploadOutOfBounds {
                                                offset: off_usize,
                                                len: 0,
                                                capacity: vb.capacity,
                                            },
                                        )?
                                    } else {
                                        usize::try_from(size).map_err(|_| {
                                            FfiError::Backend("buffer size overflow")
                                        })?
                                    };
                                    if eff_size == 0
                                        || off_usize
                                            .checked_add(eff_size)
                                            .is_none_or(|e| e > vb.capacity)
                                    {
                                        return Err(FfiError::UploadOutOfBounds {
                                            offset: off_usize,
                                            len: eff_size,
                                            capacity: vb.capacity,
                                        });
                                    }
                                }
                                ComputeBinding::StorageImage { binding, atlas } => {
                                    if !rp.bindings.iter().any(|rb| {
                                        rb.binding == binding
                                            && rb.kind == ComputeBindingKind::StorageImage
                                    }) {
                                        return Err(FfiError::Backend(
                                            "storage image binding not declared in pipeline",
                                        ));
                                    }
                                    let (desc, _) = self.find_storage_atlas(atlas)?;
                                    if !desc.storage || !desc.format.supports_storage_image() {
                                        return Err(FfiError::AtlasFormatMismatch(atlas));
                                    }
                                }
                            }
                        }
                    }
                    _ => {
                        return Err(FfiError::Backend(
                            "unexpected management op inside compute batch",
                        ));
                    }
                }
            }
        }
        if dispatch_count > MAX_SLOT_DISPATCHES as usize {
            return Err(FfiError::Backend(
                "exceeded maximum compute dispatches per frame slot",
            ));
        }

        let mut comp = self.compute.take().expect("compute ensured");
        let res = (|| -> Result<PreparedComputeBatch, FfiError> {
            if total_staging_bytes > 0 {
                for slot in &mut comp.slots {
                    slot.ensure_staging(self, &dev_ash, DEFAULT_STAGING_SLOT_BYTES)?;
                }
                comp.slots[k].ensure_staging(self, &dev_ash, total_staging_bytes)?;
            }
            if dispatch_count > 0 {
                // SAFETY: slot `k` is idle (its fence was waited on), so resetting its descriptor pool is valid.
                vk_res("vkResetDescriptorPool(compute)", unsafe {
                    dev_ash.reset_descriptor_pool(
                        comp.slots[k].desc_pool,
                        vk::DescriptorPoolResetFlags::empty(),
                    )
                })?;
            }

            let mut staging_used = 0usize;
            let mut steps = Vec::with_capacity(ops.len());
            let mut init_dummy_img = vk::Image::null();
            let desc_pool = comp.slots[k].desc_pool;
            let staging_buf = comp.slots[k].staging.buffer;
            let staging_ptr = comp.slots[k].staging_ptr;

            for op in ops {
                match op {
                    ComputeOp::UploadBuffer(up) => {
                        if up.data.is_empty() {
                            continue;
                        }
                        let dst_buf = comp.buffers[&up.buffer].buffer;
                        let src_off = align_up(staging_used, 8)
                            .ok_or(FfiError::Backend("compute staging offset overflow"))?;
                        // SAFETY: `src_off + up.data.len() <= total_staging_bytes <= slot.staging.capacity`.
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                up.data.as_ptr(),
                                staging_ptr.add(src_off),
                                up.data.len(),
                            );
                        }
                        staging_used = src_off + up.data.len();
                        steps.push(PreparedStep::CopyBuffer {
                            src_buf: staging_buf,
                            dst_buf,
                            region: vk::BufferCopy {
                                src_offset: src_off as u64,
                                dst_offset: up.dst_offset,
                                size: up.data.len() as u64,
                            },
                        });
                    }
                    ComputeOp::Dispatch(disp) => {
                        let rp = &comp.pipelines[&disp.pipeline];
                        let layouts = [rp.set_layout];
                        let ai = vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(desc_pool)
                            .set_layouts(&layouts);
                        // SAFETY: valid pool and layout on live device.
                        let desc_set = vk_res("vkAllocateDescriptorSets(compute)", unsafe {
                            dev_ash.allocate_descriptor_sets(&ai)
                        })?[0];

                        enum BoundDesc {
                            Buf(u32, vk::DescriptorBufferInfo),
                            Img(u32, vk::DescriptorImageInfo),
                        }
                        let mut bound: Vec<BoundDesc> = Vec::with_capacity(rp.bindings.len());
                        let mut target_images = Vec::new();
                        let mut read_buffers = Vec::new();
                        let mut write_buffers = Vec::new();

                        for decl in &rp.bindings {
                            match decl.kind {
                                ComputeBindingKind::StorageBuffer => {
                                    let found = disp.bindings.iter().find_map(|b| match *b {
                                        ComputeBinding::StorageBuffer {
                                            binding,
                                            buffer,
                                            offset,
                                            size,
                                            access,
                                        } if binding == decl.binding => {
                                            Some((buffer, offset, size, access))
                                        }
                                        _ => None,
                                    });
                                    let info = if let Some((bid, off, sz, access)) = found {
                                        let vb = &comp.buffers[&bid];
                                        let range = if sz == 0 {
                                            (vb.capacity as u64) - off
                                        } else {
                                            sz
                                        };
                                        if access.reads() && !read_buffers.contains(&vb.buffer) {
                                            read_buffers.push(vb.buffer);
                                        }
                                        if access.writes() && !write_buffers.contains(&vb.buffer) {
                                            write_buffers.push(vb.buffer);
                                        }
                                        vk::DescriptorBufferInfo::default()
                                            .buffer(vb.buffer)
                                            .offset(off)
                                            .range(range)
                                    } else {
                                        vk::DescriptorBufferInfo::default()
                                            .buffer(comp.dummy_ssbo.buffer)
                                            .offset(0)
                                            .range(DUMMY_SSBO_BYTES as u64)
                                    };
                                    bound.push(BoundDesc::Buf(decl.binding, info));
                                }
                                ComputeBindingKind::StorageImage => {
                                    let found = disp.bindings.iter().find_map(|b| match *b {
                                        ComputeBinding::StorageImage { binding, atlas }
                                            if binding == decl.binding =>
                                        {
                                            Some(atlas)
                                        }
                                        _ => None,
                                    });
                                    let view = if let Some(atlas) = found {
                                        let (_, img) = self.find_storage_atlas(atlas)?;
                                        if !target_images.contains(&img.image) {
                                            target_images.push(img.image);
                                        }
                                        img.view
                                    } else {
                                        if !comp.dummy_img_ready {
                                            init_dummy_img = comp.dummy_storage_img.image;
                                            comp.dummy_img_ready = true;
                                        }
                                        comp.dummy_storage_img.view
                                    };
                                    let info = vk::DescriptorImageInfo::default()
                                        .image_view(view)
                                        .image_layout(vk::ImageLayout::GENERAL);
                                    bound.push(BoundDesc::Img(decl.binding, info));
                                }
                            }
                        }

                        if !bound.is_empty() {
                            let writes: Vec<vk::WriteDescriptorSet<'_>> = bound
                                .iter()
                                .map(|b| match b {
                                    BoundDesc::Buf(binding, info) => {
                                        vk::WriteDescriptorSet::default()
                                            .dst_set(desc_set)
                                            .dst_binding(*binding)
                                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                                            .buffer_info(core::slice::from_ref(info))
                                    }
                                    BoundDesc::Img(binding, info) => {
                                        vk::WriteDescriptorSet::default()
                                            .dst_set(desc_set)
                                            .dst_binding(*binding)
                                            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                                            .image_info(core::slice::from_ref(info))
                                    }
                                })
                                .collect();
                            // SAFETY: freshly allocated descriptor set; `bound` and `writes` live for the call.
                            unsafe { dev_ash.update_descriptor_sets(&writes, &[]) };
                        }

                        let mut push = [0u8; MAX_COMPUTE_PUSH_BYTES];
                        push[..disp.push_constants.len()].copy_from_slice(&disp.push_constants);
                        steps.push(PreparedStep::Dispatch(PreparedDispatch {
                            pipe: rp.pipe,
                            pipe_layout: rp.pipe_layout,
                            desc_set,
                            push,
                            push_len: disp.push_constants.len() as u32,
                            workgroups: disp.workgroups,
                            target_images,
                            read_buffers,
                            write_buffers,
                        }));
                    }
                    _ => {}
                }
            }

            Ok(PreparedComputeBatch {
                init_dummy_img,
                steps,
            })
        })();
        self.compute = Some(comp);
        res
    }

    /// Executes a single already-chunked segment of non-management compute ops synchronously
    /// with hardware GPU timestamping.
    fn execute_compute_batch_sync(&mut self, ops: &[ComputeOp]) -> Result<Option<u64>, FfiError> {
        if ops.is_empty() {
            return Ok(None);
        }
        self.finish()?;
        let batch = self.stage_compute_ops(0, ops)?;
        let timer_pool = self
            .compute
            .as_ref()
            .map_or(vk::QueryPool::null(), |c| c.timer_pool);
        let period = self.timer.1;

        self.submit([vk::Semaphore::null(); 2], |_, d, cmd| {
            if !timer_pool.is_null() {
                // SAFETY: recording buffer; `timer_pool` has 2 timestamp queries.
                unsafe {
                    d.cmd_reset_query_pool(cmd, timer_pool, 0, 2);
                    d.cmd_write_timestamp(cmd, vk::PipelineStageFlags::TOP_OF_PIPE, timer_pool, 0);
                }
            }
            batch.record(d, cmd);
            if !timer_pool.is_null() {
                // SAFETY: recording buffer; `timer_pool` holds query index 1.
                unsafe {
                    d.cmd_write_timestamp(
                        cmd,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        timer_pool,
                        1,
                    );
                }
            }
            Ok(())
        })?;

        let mut gpu_ns = None;
        if !timer_pool.is_null() && period > 0.0 {
            let d = self.dev()?;
            let mut ts = [0u64; 2];
            // SAFETY: fence completed in `submit`; `ts` holds 2 u64 timestamps.
            let r = unsafe {
                d.get_query_pool_results(
                    timer_pool,
                    0,
                    &mut ts,
                    vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                )
            };
            if r.is_ok() && ts[1] >= ts[0] {
                gpu_ns = Some((ts[1].saturating_sub(ts[0]) as f64 * period) as u64);
            }
        }
        Ok(gpu_ns)
    }

    /// Executes a sequence of generic [`ComputeOp`]s synchronously with hardware GPU timestamping
    /// (for differential oracle tests, standalone utilities, and benchmarks; production `MorfEditor`
    /// frames use [`Self::queue_compute_op`] for zero-stall inline execution).
    pub fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError> {
        if ops.is_empty() {
            return Ok(None);
        }
        if !self.compute_cap.supported {
            return Err(FfiError::Backend(
                "Vulkan device lacks compute or storage-image support",
            ));
        }

        let mut total_gpu_ns: Option<u64> = None;
        let mut batch: Vec<ComputeOp> = Vec::new();
        let mut batch_dispatches = 0usize;

        let flush = |dev: &mut Self,
                     batch: &mut Vec<ComputeOp>,
                     total: &mut Option<u64>|
         -> Result<(), FfiError> {
            if batch.is_empty() {
                return Ok(());
            }
            let ns = dev.execute_compute_batch_sync(batch)?;
            if let Some(n) = ns {
                *total = Some(total.unwrap_or(0).saturating_add(n));
            }
            batch.clear();
            Ok(())
        };

        for op in ops {
            if is_management_op(&op) {
                flush(self, &mut batch, &mut total_gpu_ns)?;
                batch_dispatches = 0;
                self.apply_management_op(op)?;
            } else {
                let is_disp = matches!(op, ComputeOp::Dispatch(_));
                if is_disp && batch_dispatches >= MAX_SLOT_DISPATCHES as usize {
                    flush(self, &mut batch, &mut total_gpu_ns)?;
                    batch_dispatches = 0;
                }
                if is_disp {
                    batch_dispatches += 1;
                }
                batch.push(op);
            }
        }
        flush(self, &mut batch, &mut total_gpu_ns)?;
        Ok(total_gpu_ns)
    }

    /// Reads back `[offset .. offset + size]` bytes from a registered [`ComputeBufferId`]
    /// (test & diagnostic use only — production uses zero readback).
    pub fn read_compute_buffer(
        &mut self,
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
        self.finish()?;
        let dev_ash = self.dev()?.clone();
        let mut comp = self
            .compute
            .take()
            .ok_or(FfiError::Backend("compute subsystem not initialized"))?;
        let prep = (|| -> Result<(vk::Buffer, vk::Buffer, *mut u8), FfiError> {
            let src = comp
                .buffers
                .get(&id)
                .ok_or(FfiError::Backend("unknown compute buffer"))?;
            let off_usize =
                usize::try_from(offset).map_err(|_| FfiError::Backend("read offset overflow"))?;
            if off_usize.checked_add(size).is_none_or(|e| e > src.capacity) {
                return Err(FfiError::UploadOutOfBounds {
                    offset: off_usize,
                    len: size,
                    capacity: src.capacity,
                });
            }
            let src_buf = src.buffer;
            for slot in &mut comp.slots {
                slot.ensure_staging(self, &dev_ash, DEFAULT_STAGING_SLOT_BYTES)?;
            }
            comp.slots[0].ensure_staging(self, &dev_ash, size)?;
            Ok((
                src_buf,
                comp.slots[0].staging.buffer,
                comp.slots[0].staging_ptr,
            ))
        })();
        self.compute = Some(comp);
        let (src_buf, dst_buf, dst_ptr) = prep?;

        self.submit([vk::Semaphore::null(); 2], |_, d, cmd| {
            memory_barrier(
                d,
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::SHADER_WRITE,
                vk::AccessFlags::TRANSFER_READ,
            );
            let copy = vk::BufferCopy {
                src_offset: offset,
                dst_offset: 0,
                size: size as u64,
            };
            // SAFETY: recording buffer; bounds validated above and staging fits `size`.
            unsafe { d.cmd_copy_buffer(cmd, src_buf, dst_buf, &[copy]) };
            memory_barrier(
                d,
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::HOST_READ,
            );
            Ok(())
        })?;

        let mut out = vec![0u8; size];
        // SAFETY: `dst_ptr` is persistently mapped for at least `size` bytes and fence + host barrier completed.
        unsafe {
            core::ptr::copy_nonoverlapping(dst_ptr, out.as_mut_ptr(), size);
        }
        Ok(out)
    }

    /// Reads back raw bytes of a registered storage-capable `Rgba8Unorm` atlas texture
    /// (intended ONLY for differential oracle tests and diagnostics — production uses zero readback).
    pub fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
        let (desc, img) = self.find_storage_atlas(id)?;
        if desc.format != AtlasFormat::Rgba8Unorm || !desc.storage {
            return Err(FfiError::AtlasFormatMismatch(id));
        }
        self.finish()?;
        let len = (desc.width as usize)
            .saturating_mul(desc.height as usize)
            .saturating_mul(desc.format.bytes_per_texel() as usize);
        self.ensure_staging(0, len.div_ceil(FRAMES_IN_FLIGHT))?;
        let st = self.staging;
        if len > st.capacity - st.atlas_offset {
            return Err(FfiError::AtlasStagingFull {
                required: len,
                capacity: st.capacity - st.atlas_offset,
            });
        }
        self.submit([vk::Semaphore::null(); 2], |_, d, cmd| {
            image_barrier(
                d,
                cmd,
                img.image,
                [
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                ],
                [vk::AccessFlags::SHADER_READ, vk::AccessFlags::TRANSFER_READ],
                [
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::PipelineStageFlags::TRANSFER,
                ],
            );
            let region = vk::BufferImageCopy::default()
                .buffer_offset(st.atlas_offset as u64)
                .image_subresource(COLOR_LAYERS)
                .image_extent(vk::Extent3D {
                    width: desc.width,
                    height: desc.height,
                    depth: 1,
                });
            // SAFETY: recording buffer; image in TRANSFER_SRC layout; `len` fits after `atlas_offset`.
            unsafe {
                d.cmd_copy_image_to_buffer(
                    cmd,
                    img.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    st.buffer,
                    &[region],
                );
            }
            memory_barrier(
                d,
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::HOST_READ,
            );
            image_barrier(
                d,
                cmd,
                img.image,
                [
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                ],
                [vk::AccessFlags::TRANSFER_READ, vk::AccessFlags::SHADER_READ],
                [
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                ],
            );
            Ok(())
        })?;
        // SAFETY: `atlas_offset + len <= capacity` checked and fence + host barrier completed.
        Ok(unsafe { core::slice::from_raw_parts(st.ptr.add(st.atlas_offset), len) }.to_vec())
    }
}
