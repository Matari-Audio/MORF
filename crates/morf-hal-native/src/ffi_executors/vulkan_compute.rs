//! Generic Vulkan 1.3/1.4 zero-readback GPU compute hook.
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

const L_GENERAL: u32 = 1;
const A_SHADER_WRITE: u32 = 0x40;
const S_COMPUTE: u32 = 0x800;
const D_STORAGE_IMAGE: u32 = 3;
const VK_SHADER_STAGE_COMPUTE_BIT: u32 = 0x20;
const VK_PIPELINE_BIND_POINT_COMPUTE: u32 = 1;
const VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT: u32 = 0x2;
const VK_FORMAT_R8G8B8A8_UNORM: u32 = 37;
const VK_BUFFER_USAGE_TRANSFER_SRC: u32 = 0x1;
const VK_BUFFER_USAGE_TRANSFER_DST: u32 = 0x2;
const VK_BUFFER_USAGE_STORAGE: u32 = 0x20;
const VK_IMAGE_USAGE_TRANSFER_DST: u32 = 0x2;
const VK_IMAGE_USAGE_STORAGE: u32 = 0x8;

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
    limits: &VkPhysicalDeviceLimits,
    queue_flags: u32,
    rgba8_optimal_features: u32,
) -> ComputeCapability {
    let has_compute_queue = (queue_flags & 0x2) != 0;
    let has_storage_rgba8 = (rgba8_optimal_features & VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT) != 0;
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
    f: &'a VkDeviceFns,
    buf: VulkanBuffer,
}

impl<'a> ScopedVulkanBuffer<'a> {
    fn new_mapped_staging(
        dev: &'a VulkanDevice,
        f: &'a VkDeviceFns,
        cap: usize,
        usage: u32,
    ) -> Result<(VulkanBuffer, *mut u8), FfiError> {
        let sci = VkBufferCreateInfo {
            s_type: 12,
            size: cap as u64,
            usage,
            ..Zero::ZERO
        };
        let mut handle = 0;
        // SAFETY: stack create-info, valid out-pointer on live device.
        vk("vkCreateBuffer(compute_staging)", unsafe {
            (f.create_buffer)(dev.device, &sci, null(), &mut handle)
        })?;
        let mut guard = Self {
            dev,
            f,
            buf: VulkanBuffer {
                buffer: handle,
                memory: 0,
                capacity: cap,
            },
        };
        let mut req = VkMemoryRequirements::ZERO;
        // SAFETY: live buffer handle, valid out-pointer.
        unsafe { (f.buffer_requirements)(dev.device, handle, &mut req) };
        guard.buf.memory = dev.allocate(f, req, 0x2 | 0x4)?;
        // SAFETY: fresh buffer and host-visible coherent allocation sized to `req`.
        vk("vkBindBufferMemory(compute_staging)", unsafe {
            (f.bind_buffer_memory)(dev.device, handle, guard.buf.memory, 0)
        })?;
        let mut mapped: *mut c_void = null_mut();
        // SAFETY: host-visible allocation of `cap` bytes, mapped once for its lifetime.
        vk("vkMapMemory(compute_staging)", unsafe {
            (f.map_memory)(dev.device, guard.buf.memory, 0, cap as u64, 0, &mut mapped)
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
        self.dev.destroy_buffer(self.f, buf);
    }
}

/// One application-registered Vulkan compute pipeline and its descriptor/pipeline layouts.
#[derive(Debug)]
struct RegisteredPipeline {
    module: VkHandle,
    set_layout: VkHandle,
    pipe_layout: VkHandle,
    pipe: VkPipeline,
    push_constant_size: u32,
    bindings: Vec<ComputeBindingDesc>,
}

impl RegisteredPipeline {
    fn create(
        dev: &VulkanDevice,
        f: &VkDeviceFns,
        desc: &ComputePipelineDesc,
    ) -> Result<Self, FfiError> {
        desc.validate()?;
        let d = dev.device;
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
            module: 0,
            set_layout: 0,
            pipe_layout: 0,
            pipe: 0,
            push_constant_size: desc.push_constant_size,
            bindings: desc.bindings.clone(),
        };

        let init = (|| -> Result<(), FfiError> {
            let sm = VkShaderModuleCreateInfo {
                s_type: 16,
                code_size: core::mem::size_of_val(words.as_slice()),
                p_code: words.as_ptr(),
                ..Zero::ZERO
            };
            // SAFETY: `words` is a 4-byte-aligned valid SPIR-V binary living through the call.
            vk("vkCreateShaderModule(compute)", unsafe {
                (f.create_shader_module)(d, &sm, null(), &mut rp.module)
            })?;

            let vk_bindings: Vec<VkDescriptorSetLayoutBinding> = desc
                .bindings
                .iter()
                .map(|b| VkDescriptorSetLayoutBinding {
                    binding: b.binding,
                    descriptor_type: match b.kind {
                        ComputeBindingKind::StorageBuffer => D_STORAGE,
                        ComputeBindingKind::StorageImage => D_STORAGE_IMAGE,
                    },
                    descriptor_count: 1,
                    stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
                    p_immutable_samplers: null(),
                })
                .collect();
            let slci = VkDescriptorSetLayoutCreateInfo {
                s_type: 32,
                binding_count: vk_bindings.len() as u32,
                p_bindings: if vk_bindings.is_empty() {
                    null()
                } else {
                    vk_bindings.as_ptr()
                },
                ..Zero::ZERO
            };
            // SAFETY: stack create-info and `vk_bindings` live through the call.
            vk("vkCreateDescriptorSetLayout(compute)", unsafe {
                (f.create_set_layout)(d, &slci, null(), &mut rp.set_layout)
            })?;

            let push_range = VkPushConstantRange {
                stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
                offset: 0,
                size: desc.push_constant_size,
            };
            let plci = VkPipelineLayoutCreateInfo {
                s_type: 30,
                set_layout_count: 1,
                p_set_layouts: ptr::from_ref(&rp.set_layout).cast(),
                push_constant_range_count: u32::from(desc.push_constant_size > 0),
                p_push_constant_ranges: if desc.push_constant_size > 0 {
                    ptr::from_ref(&push_range).cast()
                } else {
                    null()
                },
                ..Zero::ZERO
            };
            // SAFETY: stack create-info referencing live `set_layout` and optional `push_range`.
            vk("vkCreatePipelineLayout(compute)", unsafe {
                (f.create_pipeline_layout)(d, &plci, null(), &mut rp.pipe_layout)
            })?;

            let ci = VkComputePipelineCreateInfo {
                s_type: 29,
                stage: VkPipelineShaderStageCreateInfo {
                    s_type: 18,
                    stage: VK_SHADER_STAGE_COMPUTE_BIT,
                    module: rp.module,
                    p_name: entry.as_ptr(),
                    ..Zero::ZERO
                },
                layout: rp.pipe_layout,
                base_pipeline_index: -1,
                ..Zero::ZERO
            };
            // SAFETY: create-info references live `module`, `entry`, and `pipe_layout`.
            vk("vkCreateComputePipelines", unsafe {
                (f.create_compute_pipelines)(
                    d,
                    dev.pipeline_cache,
                    1,
                    &ci,
                    null(),
                    &mut rp.pipe,
                )
            })?;
            dev.pipeline_cache_dirty.set(true);
            Ok(())
        })();

        match init {
            Ok(()) => Ok(rp),
            Err(e) => {
                rp.destroy(d, f);
                Err(e)
            }
        }
    }

    fn destroy(&mut self, d: VkDevice, f: &VkDeviceFns) {
        // SAFETY: every handle belongs to `d`, device is idle (or init failed), and is freed once.
        unsafe {
            if self.pipe != 0 {
                (f.destroy_pipeline)(d, self.pipe, null());
                self.pipe = 0;
            }
            if self.pipe_layout != 0 {
                (f.destroy_pipeline_layout)(d, self.pipe_layout, null());
                self.pipe_layout = 0;
            }
            if self.set_layout != 0 {
                (f.destroy_set_layout)(d, self.set_layout, null());
                self.set_layout = 0;
            }
            if self.module != 0 {
                (f.destroy_shader_module)(d, self.module, null());
                self.module = 0;
            }
        }
    }
}

/// Per-frame-slot resettable descriptor pool and lazy host-visible staging buffer.
#[derive(Debug)]
struct ComputeSlot {
    desc_pool: VkHandle,
    staging: VulkanBuffer,
    staging_ptr: *mut u8,
}

impl Default for ComputeSlot {
    fn default() -> Self {
        Self {
            desc_pool: 0,
            staging: VulkanBuffer::default(),
            staging_ptr: null_mut(),
        }
    }
}

impl ComputeSlot {
    fn ensure_staging(
        &mut self,
        dev: &VulkanDevice,
        f: &VkDeviceFns,
        needed_bytes: usize,
    ) -> Result<(), FfiError> {
        let target = needed_bytes.max(DEFAULT_STAGING_SLOT_BYTES);
        if self.staging.capacity >= target {
            return Ok(());
        }
        let grow = target.next_power_of_two().max(DEFAULT_STAGING_SLOT_BYTES);
        let (buf, ptr) = ScopedVulkanBuffer::new_mapped_staging(
            dev,
            f,
            grow,
            VK_BUFFER_USAGE_TRANSFER_SRC | VK_BUFFER_USAGE_TRANSFER_DST,
        )?;
        dev.destroy_buffer(f, core::mem::take(&mut self.staging));
        self.staging = buf;
        self.staging_ptr = ptr;
        Ok(())
    }

    fn destroy(&mut self, dev: &VulkanDevice, f: &VkDeviceFns) {
        if self.desc_pool != 0 {
            // SAFETY: live descriptor pool on idle device, destroyed once.
            unsafe { (f.destroy_descriptor_pool)(dev.device, self.desc_pool, null()) };
            self.desc_pool = 0;
        }
        dev.destroy_buffer(f, core::mem::take(&mut self.staging));
        self.staging_ptr = null_mut();
    }
}

/// Queued compute operation awaiting the next graphics command buffer.
#[derive(Debug)]
pub(super) struct PendingCompute(ComputeOp);

struct PreparedDispatch {
    pipe: VkPipeline,
    pipe_layout: VkHandle,
    desc_set: VkHandle,
    push: [u8; MAX_COMPUTE_PUSH_BYTES],
    push_len: u32,
    workgroups: [u32; 3],
    target_images: Vec<VkImage>,
    read_buffers: Vec<VkBuffer>,
    write_buffers: Vec<VkBuffer>,
}

enum PreparedStep {
    CopyBuffer {
        src_buf: VkBuffer,
        dst_buf: VkBuffer,
        region: VkBufferCopy,
    },
    Dispatch(PreparedDispatch),
}

/// Prepared per-slot GPU compute batch ready to record into an active command buffer.
pub(super) struct PreparedComputeBatch {
    init_dummy_img: VkImage,
    steps: Vec<PreparedStep>,
}

#[inline]
fn memory_barrier(
    c: &VkCmdFns,
    cmd: VkCommandBuffer,
    src_stage: u32,
    dst_stage: u32,
    src_access: u32,
    dst_access: u32,
) {
    let barrier = VkMemoryBarrier {
        s_type: 46,
        p_next: null(),
        src_access_mask: src_access,
        dst_access_mask: dst_access,
    };
    // SAFETY: active recording command buffer and stack barrier struct valid for call duration.
    unsafe {
        (c.cmd_pipeline_barrier)(
            cmd,
            src_stage,
            dst_stage,
            0,
            1,
            &barrier,
            0,
            null(),
            0,
            null(),
        );
    }
}

impl PreparedComputeBatch {
    /// Records the barrier chain (`COMPUTE -> TRANSFER -> COMPUTE -> COMPUTE -> FRAGMENT`)
    /// directly before graphics draws with zero extra `vkQueueSubmit` calls or fence stalls.
    pub(super) fn record(&self, f: &VkDeviceFns, c: &VkCmdFns, cmd: VkCommandBuffer) {
        if self.steps.is_empty() && self.init_dummy_img == 0 {
            return;
        }
        if self.init_dummy_img != 0 {
            image_barrier(
                c,
                cmd,
                self.init_dummy_img,
                [L_UNDEFINED, L_GENERAL],
                [0, A_SHADER_WRITE],
                [S_TOP, S_COMPUTE],
            );
        }

        let mut transfer_dirty = false;
        // Cross-frame guard: prior in-flight compute frames may still be reading or writing
        // persistent buffers on the same queue before this batch overwrites them.
        let mut compute_since_transfer_guard = true;
        let mut cross_frame_write_guard_done = false;
        let mut dirty_written_buffers: Vec<VkBuffer> = Vec::new();
        let mut transitioned_images: Vec<VkImage> = Vec::new();

        for step in &self.steps {
            match step {
                PreparedStep::CopyBuffer {
                    src_buf,
                    dst_buf,
                    region,
                } => {
                    if compute_since_transfer_guard {
                        memory_barrier(
                            c,
                            cmd,
                            S_COMPUTE,
                            S_TRANSFER,
                            A_SHADER_READ | A_SHADER_WRITE,
                            A_TRANSFER_WRITE,
                        );
                        compute_since_transfer_guard = false;
                        dirty_written_buffers.clear();
                    }
                    // SAFETY: recording buffer; validated staging and destination byte bounds.
                    unsafe { (c.cmd_copy_buffer)(cmd, *src_buf, *dst_buf, 1, region) };
                    transfer_dirty = true;
                }
                PreparedStep::Dispatch(d) => {
                    if transfer_dirty {
                        memory_barrier(
                            c,
                            cmd,
                            S_TRANSFER,
                            S_COMPUTE,
                            A_TRANSFER_WRITE,
                            A_SHADER_READ | A_SHADER_WRITE,
                        );
                        transfer_dirty = false;
                    }
                    let writes_any = !d.write_buffers.is_empty();
                    let reads_dirty = d
                        .read_buffers
                        .iter()
                        .any(|b| dirty_written_buffers.contains(b))
                        || d.write_buffers
                            .iter()
                            .any(|b| dirty_written_buffers.contains(b));

                    if writes_any && !cross_frame_write_guard_done {
                        memory_barrier(
                            c,
                            cmd,
                            S_COMPUTE,
                            S_COMPUTE,
                            A_SHADER_READ | A_SHADER_WRITE,
                            A_SHADER_READ | A_SHADER_WRITE,
                        );
                        cross_frame_write_guard_done = true;
                        dirty_written_buffers.clear();
                    } else if reads_dirty {
                        memory_barrier(
                            c,
                            cmd,
                            S_COMPUTE,
                            S_COMPUTE,
                            A_SHADER_WRITE,
                            A_SHADER_READ | A_SHADER_WRITE,
                        );
                        dirty_written_buffers.clear();
                    }

                    for &img in &d.target_images {
                        if !transitioned_images.contains(&img) {
                            image_barrier(
                                c,
                                cmd,
                                img,
                                [L_SHADER_READ, L_GENERAL],
                                [A_SHADER_READ, A_SHADER_WRITE],
                                [S_FRAGMENT, S_COMPUTE],
                            );
                            transitioned_images.push(img);
                        } else {
                            image_barrier(
                                c,
                                cmd,
                                img,
                                [L_GENERAL, L_GENERAL],
                                [A_SHADER_WRITE, A_SHADER_WRITE],
                                [S_COMPUTE, S_COMPUTE],
                            );
                        }
                    }

                    // SAFETY: recording buffer; pipeline, layout, descriptor set, and push bytes are valid.
                    unsafe {
                        (c.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, d.pipe);
                        (c.cmd_bind_descriptor_sets)(
                            cmd,
                            VK_PIPELINE_BIND_POINT_COMPUTE,
                            d.pipe_layout,
                            0,
                            1,
                            &d.desc_set,
                            0,
                            null(),
                        );
                        if d.push_len > 0 {
                            (c.cmd_push_constants)(
                                cmd,
                                d.pipe_layout,
                                VK_SHADER_STAGE_COMPUTE_BIT,
                                0,
                                d.push_len,
                                d.push.as_ptr().cast(),
                            );
                        }
                        (f.cmd_dispatch)(
                            cmd,
                            d.workgroups[0],
                            d.workgroups[1],
                            d.workgroups[2],
                        );
                    }

                    for &b in &d.write_buffers {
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
                c,
                cmd,
                S_TRANSFER,
                S_COMPUTE,
                A_TRANSFER_WRITE,
                A_SHADER_READ,
            );
        }
        for img in transitioned_images {
            image_barrier(
                c,
                cmd,
                img,
                [L_GENERAL, L_SHADER_READ],
                [A_SHADER_WRITE, A_SHADER_READ],
                [S_COMPUTE, S_FRAGMENT],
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
    timer_pool: VkHandle,
}

impl VulkanCompute {
    pub(super) fn create(dev: &VulkanDevice, f: &VkDeviceFns) -> Result<Self, FfiError> {
        let d = dev.device;
        let mut comp = Self {
            pipelines: BTreeMap::new(),
            buffers: BTreeMap::new(),
            slots: core::array::from_fn(|_| ComputeSlot::default()),
            dummy_ssbo: VulkanBuffer::default(),
            dummy_storage_img: VulkanImage::default(),
            dummy_img_ready: false,
            timer_pool: 0,
        };

        let init = (|| -> Result<(), FfiError> {
            comp.dummy_ssbo = dev.create_device_buffer(
                f,
                DUMMY_SSBO_BYTES,
                VK_BUFFER_USAGE_TRANSFER_DST | VK_BUFFER_USAGE_STORAGE,
            )?;
            comp.dummy_storage_img = dev.create_image_in(
                f,
                1,
                1,
                VK_FORMAT_R8G8B8A8_UNORM,
                VK_IMAGE_USAGE_STORAGE | VK_IMAGE_USAGE_TRANSFER_DST,
                None,
            )?;

            let pool_sizes = [
                VkDescriptorPoolSize {
                    descriptor_type: D_STORAGE,
                    descriptor_count: MAX_SLOT_DISPATCHES * MAX_COMPUTE_BINDINGS as u32,
                },
                VkDescriptorPoolSize {
                    descriptor_type: D_STORAGE_IMAGE,
                    descriptor_count: MAX_SLOT_DISPATCHES * 4,
                },
            ];
            let dpci = VkDescriptorPoolCreateInfo {
                s_type: 33,
                max_sets: MAX_SLOT_DISPATCHES,
                pool_size_count: pool_sizes.len() as u32,
                p_pool_sizes: pool_sizes.as_ptr(),
                ..Zero::ZERO
            };
            for slot in &mut comp.slots {
                // SAFETY: stack create-info, valid out-pointer.
                vk("vkCreateDescriptorPool(compute)", unsafe {
                    (f.create_descriptor_pool)(d, &dpci, null(), &mut slot.desc_pool)
                })?;
            }

            if dev.timer.1 > 0.0 {
                let qci = VkQueryPoolCreateInfo {
                    s_type: 11,
                    query_type: 2,
                    query_count: 2,
                    ..Zero::ZERO
                };
                // SAFETY: stack create-info, valid out-pointer.
                vk("vkCreateQueryPool(compute)", unsafe {
                    (f.create_query_pool)(d, &qci, null(), &mut comp.timer_pool)
                })?;
            }
            Ok(())
        })();

        match init {
            Ok(()) => Ok(comp),
            Err(e) => {
                comp.destroy(dev, f);
                Err(e)
            }
        }
    }

    fn buffer_bytes(&self) -> (usize, usize) {
        let device_local: usize = self.buffers.values().map(|b| b.capacity).sum();
        let host_staging: usize = self.slots.iter().map(|s| s.staging.capacity).sum();
        (device_local, host_staging)
    }

    pub(super) fn destroy(&mut self, dev: &VulkanDevice, f: &VkDeviceFns) {
        let d = dev.device;
        for mut rp in core::mem::take(&mut self.pipelines).into_values() {
            rp.destroy(d, f);
        }
        for buf in core::mem::take(&mut self.buffers).into_values() {
            dev.destroy_buffer(f, buf);
        }
        dev.destroy_buffer(f, core::mem::take(&mut self.dummy_ssbo));
        dev.destroy_image(f, core::mem::take(&mut self.dummy_storage_img));
        self.dummy_img_ready = false;
        if self.timer_pool != 0 {
            // SAFETY: live query pool on idle device, destroyed once.
            unsafe { (f.destroy_query_pool)(d, self.timer_pool, null()) };
            self.timer_pool = 0;
        }
        for slot in &mut self.slots {
            slot.destroy(dev, f);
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
            let (f, _) = self.fns()?;
            self.compute = Some(VulkanCompute::create(self, &f)?);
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
        let (f, _) = self.fns()?;
        let rp = RegisteredPipeline::create(self, &f, &desc)?;
        let comp = self.compute.as_mut().expect("compute ensured");
        if let Some(mut old) = comp.pipelines.insert(desc.id, rp) {
            old.destroy(self.device, &f);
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
        let (f, _) = self.fns()?;
        if let Some(mut old) = self.compute.as_mut().and_then(|c| c.pipelines.remove(&id)) {
            old.destroy(self.device, &f);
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
        let (f, _) = self.fns()?;
        let size = usize::try_from(desc.size)
            .map_err(|_| FfiError::Backend("compute buffer size exceeds address space"))?;
        let buf = self.create_device_buffer(
            &f,
            size,
            VK_BUFFER_USAGE_TRANSFER_SRC | VK_BUFFER_USAGE_TRANSFER_DST | VK_BUFFER_USAGE_STORAGE,
        )?;
        let comp = self.compute.as_mut().expect("compute ensured");
        if let Some(old) = comp.buffers.insert(desc.id, buf) {
            self.destroy_buffer(&f, old);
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
        let (f, _) = self.fns()?;
        if let Some(old) = self.compute.as_mut().and_then(|c| c.buffers.remove(&id)) {
            self.destroy_buffer(&f, old);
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
        let (f, _) = self.fns()?;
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
                            let aligned = align_up(total_staging_bytes, 8).ok_or(
                                FfiError::Backend("compute staging offset overflow"),
                            )?;
                            total_staging_bytes = aligned
                                .checked_add(up.data.len())
                                .ok_or(FfiError::Backend("compute staging size overflow"))?;
                        }
                    }
                    ComputeOp::Dispatch(d) => {
                        dispatch_count += 1;
                        let rp = comp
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
                                        usize::try_from(size)
                                            .map_err(|_| FfiError::Backend("buffer size overflow"))?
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
                    slot.ensure_staging(self, &f, DEFAULT_STAGING_SLOT_BYTES)?;
                }
                comp.slots[k].ensure_staging(self, &f, total_staging_bytes)?;
            }
            if dispatch_count > 0 {
                // SAFETY: slot `k` is idle (its fence was waited on), so resetting its descriptor pool is valid.
                vk("vkResetDescriptorPool(compute)", unsafe {
                    (f.reset_descriptor_pool)(self.device, comp.slots[k].desc_pool, 0)
                })?;
            }

            let mut staging_used = 0usize;
            let mut steps = Vec::with_capacity(ops.len());
            let mut init_dummy_img: VkImage = 0;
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
                            region: VkBufferCopy {
                                src_offset: src_off as u64,
                                dst_offset: up.dst_offset,
                                size: up.data.len() as u64,
                            },
                        });
                    }
                    ComputeOp::Dispatch(d) => {
                        let rp = &comp.pipelines[&d.pipeline];
                        let ai = VkDescriptorSetAllocateInfo {
                            s_type: 34,
                            descriptor_pool: desc_pool,
                            descriptor_set_count: 1,
                            p_set_layouts: ptr::from_ref(&rp.set_layout).cast(),
                            ..Zero::ZERO
                        };
                        let mut desc_set = 0;
                        // SAFETY: valid pool and layout on live device, valid out-pointer.
                        vk("vkAllocateDescriptorSets(compute)", unsafe {
                            (f.allocate_descriptor_sets)(self.device, &ai, &mut desc_set)
                        })?;

                        let mut buf_infos =
                            [VkDescriptorBufferInfo::ZERO; MAX_COMPUTE_BINDINGS];
                        let mut img_infos =
                            [VkDescriptorImageInfo::ZERO; MAX_COMPUTE_BINDINGS];
                        let mut writes = [VkWriteDescriptorSet::ZERO; MAX_COMPUTE_BINDINGS];
                        let mut write_count = 0usize;
                        let mut target_images = Vec::new();
                        let mut read_buffers = Vec::new();
                        let mut write_buffers = Vec::new();

                        for decl in &rp.bindings {
                            let idx = write_count;
                            match decl.kind {
                                ComputeBindingKind::StorageBuffer => {
                                    let found = d.bindings.iter().find_map(|b| match *b {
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
                                        VkDescriptorBufferInfo {
                                            buffer: vb.buffer,
                                            offset: off,
                                            range,
                                        }
                                    } else {
                                        VkDescriptorBufferInfo {
                                            buffer: comp.dummy_ssbo.buffer,
                                            offset: 0,
                                            range: DUMMY_SSBO_BYTES as u64,
                                        }
                                    };
                                    buf_infos[idx] = info;
                                    writes[idx] = VkWriteDescriptorSet {
                                        s_type: 35,
                                        dst_set: desc_set,
                                        dst_binding: decl.binding,
                                        descriptor_count: 1,
                                        descriptor_type: D_STORAGE,
                                        p_buffer_info: &buf_infos[idx],
                                        ..Zero::ZERO
                                    };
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
                                    img_infos[idx] = VkDescriptorImageInfo {
                                        sampler: 0,
                                        image_view: view,
                                        image_layout: L_GENERAL,
                                    };
                                    writes[idx] = VkWriteDescriptorSet {
                                        s_type: 35,
                                        dst_set: desc_set,
                                        dst_binding: decl.binding,
                                        descriptor_count: 1,
                                        descriptor_type: D_STORAGE_IMAGE,
                                        p_image_info: &img_infos[idx],
                                        ..Zero::ZERO
                                    };
                                }
                            }
                            write_count += 1;
                        }

                        if write_count > 0 {
                            // SAFETY: freshly allocated descriptor set; `buf_infos`, `img_infos`, and `writes` live for the call.
                            unsafe {
                                (f.update_descriptor_sets)(
                                    self.device,
                                    write_count as u32,
                                    writes.as_ptr(),
                                    0,
                                    null(),
                                );
                            }
                        }

                        let mut push = [0u8; MAX_COMPUTE_PUSH_BYTES];
                        push[..d.push_constants.len()].copy_from_slice(&d.push_constants);
                        steps.push(PreparedStep::Dispatch(PreparedDispatch {
                            pipe: rp.pipe,
                            pipe_layout: rp.pipe_layout,
                            desc_set,
                            push,
                            push_len: d.push_constants.len() as u32,
                            workgroups: d.workgroups,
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
        let timer_pool = self.compute.as_ref().map_or(0, |c| c.timer_pool);
        let period = self.timer.1;

        self.submit([0; 2], |_, f, c, cmd| {
            if timer_pool != 0 {
                // SAFETY: recording buffer; `timer_pool` has 2 timestamp queries.
                unsafe {
                    (f.cmd_reset_query_pool)(cmd, timer_pool, 0, 2);
                    (f.cmd_write_timestamp)(cmd, S_TOP, timer_pool, 0);
                }
            }
            batch.record(f, c, cmd);
            if timer_pool != 0 {
                // SAFETY: recording buffer; `timer_pool` holds query index 1.
                unsafe {
                    (f.cmd_write_timestamp)(cmd, S_BOTTOM, timer_pool, 1);
                }
            }
            Ok(())
        })?;

        let mut gpu_ns = None;
        if timer_pool != 0 && period > 0.0 {
            let (f, _) = self.fns()?;
            let mut ts = [0u64; 2];
            // SAFETY: fence completed in `submit`; `ts` holds 2 u64 timestamps.
            let r = unsafe {
                (f.get_query_results)(
                    self.device,
                    timer_pool,
                    0,
                    2,
                    16,
                    ts.as_mut_ptr().cast(),
                    8,
                    0x1 | 0x2,
                )
            };
            if r == 0 && ts[1] >= ts[0] {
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
        let (f, _) = self.fns()?;
        let mut comp = self
            .compute
            .take()
            .ok_or(FfiError::Backend("compute subsystem not initialized"))?;
        let prep = (|| -> Result<(VkBuffer, VkBuffer, *mut u8), FfiError> {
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
                slot.ensure_staging(self, &f, DEFAULT_STAGING_SLOT_BYTES)?;
            }
            comp.slots[0].ensure_staging(self, &f, size)?;
            Ok((src_buf, comp.slots[0].staging.buffer, comp.slots[0].staging_ptr))
        })();
        self.compute = Some(comp);
        let (src_buf, dst_buf, dst_ptr) = prep?;

        self.submit([0; 2], |_, _, c, cmd| {
            memory_barrier(
                c,
                cmd,
                S_COMPUTE,
                S_TRANSFER,
                A_SHADER_WRITE,
                A_TRANSFER_READ,
            );
            let copy = VkBufferCopy {
                src_offset: offset,
                dst_offset: 0,
                size: size as u64,
            };
            // SAFETY: recording buffer; bounds validated above and staging fits `size`.
            unsafe { (c.cmd_copy_buffer)(cmd, src_buf, dst_buf, 1, &copy) };
            memory_barrier(c, cmd, S_TRANSFER, S_HOST, A_TRANSFER_WRITE, A_HOST_READ);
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
        self.submit([0; 2], |_, f, c, cmd| {
            image_barrier(
                c,
                cmd,
                img.image,
                [L_SHADER_READ, L_TRANSFER_SRC],
                [A_SHADER_READ, A_TRANSFER_READ],
                [S_FRAGMENT, S_TRANSFER],
            );
            let region = VkBufferImageCopy {
                buffer_offset: st.atlas_offset as u64,
                image_subresource: COLOR_LAYERS,
                image_extent: VkExtent3D {
                    width: desc.width,
                    height: desc.height,
                    depth: 1,
                },
                ..Zero::ZERO
            };
            // SAFETY: recording buffer; image in TRANSFER_SRC layout; `len` fits after `atlas_offset`.
            unsafe {
                (f.cmd_copy_image_to_buffer)(cmd, img.image, L_TRANSFER_SRC, st.buffer, 1, &region);
            }
            memory_barrier(c, cmd, S_TRANSFER, S_HOST, A_TRANSFER_WRITE, A_HOST_READ);
            image_barrier(
                c,
                cmd,
                img.image,
                [L_TRANSFER_SRC, L_SHADER_READ],
                [A_TRANSFER_READ, A_SHADER_READ],
                [S_TRANSFER, S_FRAGMENT],
            );
            Ok(())
        })?;
        // SAFETY: `atlas_offset + len <= capacity` checked and fence + host barrier completed.
        Ok(unsafe { core::slice::from_raw_parts(st.ptr.add(st.atlas_offset), len) }.to_vec())
    }
}
