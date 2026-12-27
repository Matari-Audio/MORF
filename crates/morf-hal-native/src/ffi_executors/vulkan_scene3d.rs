//! Vulkan 1.1+ (`ash 0.38`) zero-copy 3D-in-2D render pass executor.
//!
//! Implements [`morf_hal_core::scene3d::Scene3dExecutor`] for [`VulkanDevice`]:
//! - Offscreen 1× / 4× MSAA color targets (`R8G8B8A8_UNORM` or `R16G16B16A16_SFLOAT`) with optional
//!   `D32_SFLOAT` Reverse-Z depth, resolving directly into a `VkImage` registered in
//!   [`VulkanDevice::atlases`] with `finalLayout = SHADER_READ_ONLY_OPTIMAL` and an external
//!   `COLOR_ATTACHMENT_OUTPUT -> VERTEX_SHADER | FRAGMENT_SHADER | TRANSFER` subpass dependency.
//! - Fixed cross-API 3-set descriptor layout (`@group(0)` Frame/IBL, `@group(1)` Material,
//!   `@group(2)` Dynamic draw constants + read-only storage buffers).
//! - Vulkan 1.1 (`VK_KHR_maintenance1`) negative-height viewport for D3D11 / Metal Y-up NDC parity.

use super::*;
use morf_hal_core::atlas::{AtlasTextureDesc, AtlasTextureId};
use morf_hal_core::scene3d::{
    CompareOp, CullMode, FrontFace, IndexFormat, MAX_SCENE3D_DRAW_CONSTANTS,
    MAX_SCENE3D_TARGET_DIM, MeshBufferDesc, MeshBufferId, MeshBufferUsage, MsaaSamples,
    Scene3dBufferUpload, Scene3dCapability, Scene3dColorFormat, Scene3dExecutor, Scene3dPass,
    Scene3dPipelineDesc, Scene3dPipelineId, Scene3dReceipt, Scene3dTargetDesc, Scene3dTargetId,
    VertexBufferLayout, VertexFormat,
};
use std::collections::{BTreeMap, HashMap};
use std::ffi::CString;

/// Default initial descriptor set budget (`3` sets per draw, `32` draws per pass before growing).
const INITIAL_DESC_POOL_SETS: u32 = 96;
/// Byte capacity of internal zero-filled fallback UBO and SSBO bound for omitted draw slots.
const DUMMY_BUFFER_BYTES: usize = 4096;
/// All graphics stages that may access the fixed 3-set scene3d contract.
const SCENE3D_STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::VERTEX.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw(),
);

const DEPTH_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::DEPTH,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

#[inline]
const fn vk_color_format(fmt: Scene3dColorFormat) -> vk::Format {
    match fmt {
        Scene3dColorFormat::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
        Scene3dColorFormat::Rgba16Float => vk::Format::R16G16B16A16_SFLOAT,
    }
}

#[inline]
const fn vk_samples(samples: MsaaSamples) -> vk::SampleCountFlags {
    match samples {
        MsaaSamples::X1 => vk::SampleCountFlags::TYPE_1,
        MsaaSamples::X4 => vk::SampleCountFlags::TYPE_4,
    }
}

#[inline]
const fn vk_compare_op(op: CompareOp) -> vk::CompareOp {
    match op {
        CompareOp::Always => vk::CompareOp::ALWAYS,
        CompareOp::Less => vk::CompareOp::LESS,
        CompareOp::LessEqual => vk::CompareOp::LESS_OR_EQUAL,
        CompareOp::Greater => vk::CompareOp::GREATER,
        CompareOp::GreaterEqual => vk::CompareOp::GREATER_OR_EQUAL,
    }
}

#[inline]
const fn vk_cull_mode(mode: CullMode) -> vk::CullModeFlags {
    match mode {
        CullMode::None => vk::CullModeFlags::NONE,
        CullMode::Front => vk::CullModeFlags::FRONT,
        CullMode::Back => vk::CullModeFlags::BACK,
    }
}

#[inline]
const fn vk_front_face(face: FrontFace) -> vk::FrontFace {
    match face {
        FrontFace::Ccw => vk::FrontFace::COUNTER_CLOCKWISE,
        FrontFace::Cw => vk::FrontFace::CLOCKWISE,
    }
}

#[inline]
const fn vk_index_type(fmt: IndexFormat) -> vk::IndexType {
    match fmt {
        IndexFormat::Uint16 => vk::IndexType::UINT16,
        IndexFormat::Uint32 => vk::IndexType::UINT32,
    }
}

#[inline]
const fn vk_vertex_format(fmt: VertexFormat) -> vk::Format {
    match fmt {
        VertexFormat::Float32x2 => vk::Format::R32G32_SFLOAT,
        VertexFormat::Float32x3 => vk::Format::R32G32B32_SFLOAT,
        VertexFormat::Float32x4 => vk::Format::R32G32B32A32_SFLOAT,
        VertexFormat::Float16x4 => vk::Format::R16G16B16A16_SFLOAT,
        VertexFormat::Unorm8x4 => vk::Format::R8G8B8A8_UNORM,
    }
}

/// Queries hardware `scene3d` capabilities from Vulkan physical-device limits and format features.
pub(super) fn query_scene3d_capability(
    limits: &vk::PhysicalDeviceLimits,
    rgba8_optimal_features: vk::FormatFeatureFlags,
    rgba16f_optimal_features: vk::FormatFeatureFlags,
    d32f_optimal_features: vk::FormatFeatureFlags,
) -> Scene3dCapability {
    let color_and_sampled =
        vk::FormatFeatureFlags::COLOR_ATTACHMENT | vk::FormatFeatureFlags::SAMPLED_IMAGE;
    let max_target_dim = limits
        .max_framebuffer_width
        .min(limits.max_framebuffer_height)
        .min(MAX_SCENE3D_TARGET_DIM);
    let supported = max_target_dim > 0 && rgba8_optimal_features.contains(color_and_sampled);
    let msaa4_color = limits
        .framebuffer_color_sample_counts
        .contains(vk::SampleCountFlags::TYPE_4);
    let msaa4_depth = limits
        .framebuffer_depth_sample_counts
        .contains(vk::SampleCountFlags::TYPE_4);
    let max_msaa_samples = if msaa4_color && msaa4_depth {
        MsaaSamples::X4
    } else {
        MsaaSamples::X1
    };
    let supports_rgba16f_target = rgba16f_optimal_features.contains(color_and_sampled);
    let supports_d32f_depth =
        d32f_optimal_features.contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT);
    Scene3dCapability {
        supported,
        max_msaa_samples,
        supports_rgba16f_target,
        supports_d32f_depth,
        max_target_dim,
    }
}

/// Render-pass cache key covering format, MSAA count, depth presence, and clear ops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RenderPassKey {
    color_format: Scene3dColorFormat,
    samples: MsaaSamples,
    has_depth: bool,
    clear_color: bool,
    clear_depth: bool,
}

impl RenderPassKey {
    /// Canonical key used for compatible framebuffers and pipelines (Vulkan §8.2).
    const fn compatible(
        color_format: Scene3dColorFormat,
        samples: MsaaSamples,
        has_depth: bool,
    ) -> Self {
        Self {
            color_format,
            samples,
            has_depth,
            clear_color: true,
            clear_depth: has_depth,
        }
    }
}

/// Persistently mapped `HOST_VISIBLE | HOST_COHERENT` Vulkan buffer.
#[derive(Debug)]
struct MappedVulkanBuffer {
    buf: VulkanBuffer,
    mapped: *mut u8,
}

impl Default for MappedVulkanBuffer {
    fn default() -> Self {
        Self {
            buf: VulkanBuffer::default(),
            mapped: null_mut(),
        }
    }
}

impl MappedVulkanBuffer {
    fn create(
        dev: &VulkanDevice,
        d: &ash::Device,
        capacity: usize,
        vk_usage: vk::BufferUsageFlags,
    ) -> Result<Self, FfiError> {
        let ci = vk::BufferCreateInfo::default()
            .size(capacity as u64)
            .usage(vk_usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: stack create-info on live `d`.
        let buffer = vk_res("vkCreateBuffer(scene3d)", unsafe {
            d.create_buffer(&ci, None)
        })?;
        // SAFETY: live buffer handle on `d`.
        let req = unsafe { d.get_buffer_memory_requirements(buffer) };
        let memory = match dev.allocate(
            d,
            req,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        ) {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: freshly created buffer on `d`, destroyed once on allocation failure.
                unsafe { d.destroy_buffer(buffer, None) };
                return Err(e);
            }
        };
        // SAFETY: fresh buffer and host-coherent memory sized to `req`.
        if let Err(e) = vk_res("vkBindBufferMemory(scene3d)", unsafe {
            d.bind_buffer_memory(buffer, memory, 0)
        }) {
            // SAFETY: freshly allocated handles on `d`, cleaned up on bind failure.
            unsafe {
                d.destroy_buffer(buffer, None);
                d.free_memory(memory, None);
            }
            return Err(e);
        }
        // SAFETY: host-visible coherent allocation of `capacity` bytes, mapped once for its lifetime.
        let mapped = match vk_res("vkMapMemory(scene3d)", unsafe {
            d.map_memory(memory, 0, capacity as u64, vk::MemoryMapFlags::empty())
        }) {
            Ok(ptr) if !ptr.is_null() => ptr.cast::<u8>(),
            Ok(_) => {
                // SAFETY: freshly allocated handles on `d`, cleaned up on null map pointer.
                unsafe {
                    d.destroy_buffer(buffer, None);
                    d.free_memory(memory, None);
                }
                return Err(FfiError::Backend("vkMapMemory(scene3d) returned null"));
            }
            Err(e) => {
                // SAFETY: freshly allocated handles on `d`, cleaned up on map failure.
                unsafe {
                    d.destroy_buffer(buffer, None);
                    d.free_memory(memory, None);
                }
                return Err(e);
            }
        };
        // SAFETY: `mapped` points to `capacity` valid writable bytes in host-coherent memory.
        unsafe { ptr::write_bytes(mapped, 0, capacity) };
        Ok(Self {
            buf: VulkanBuffer {
                buffer,
                memory,
                capacity,
            },
            mapped,
        })
    }

    fn destroy(&mut self, dev: &VulkanDevice, d: &ash::Device) {
        let buf = core::mem::take(&mut self.buf);
        // Freeing `VkDeviceMemory` unmaps the memory automatically per Vulkan spec.
        dev.destroy_buffer(d, buf);
        self.mapped = null_mut();
    }
}

/// Host-coherent Vulkan mesh/index/uniform/storage buffer paired with its declared usage.
#[derive(Debug)]
struct VkScene3dBuffer {
    usage: MeshBufferUsage,
    backing: MappedVulkanBuffer,
}

impl VkScene3dBuffer {
    fn destroy(&mut self, dev: &VulkanDevice, d: &ash::Device) {
        self.backing.destroy(dev, d);
    }
}

/// Offscreen 3D target owning MSAA/depth attachments and framebuffer; its 1× resolved color image
/// is registered directly in [`VulkanDevice::atlases`] under `color_atlas_id`.
#[derive(Debug)]
struct Scene3dTarget {
    width: u32,
    height: u32,
    color_format: Scene3dColorFormat,
    samples: MsaaSamples,
    has_depth: bool,
    color_atlas_id: AtlasTextureId,
    /// Non-owning copy of the atlas image view so we can validate ownership on execute/destroy.
    resolved_view: vk::ImageView,
    msaa_color: Option<VulkanImage>,
    depth_image: Option<VulkanImage>,
    framebuffer: vk::Framebuffer,
}

impl Scene3dTarget {
    fn destroy_attachments(&mut self, dev: &VulkanDevice, d: &ash::Device) {
        if !self.framebuffer.is_null() {
            // SAFETY: caller drained GPU work referencing this target; framebuffer destroyed once.
            unsafe { d.destroy_framebuffer(self.framebuffer, None) };
            self.framebuffer = vk::Framebuffer::null();
        }
        if let Some(msaa) = self.msaa_color.take() {
            dev.destroy_image(d, msaa);
        }
        if let Some(depth) = self.depth_image.take() {
            dev.destroy_image(d, depth);
        }
    }
}

/// Registered 3D graphics pipeline and shader modules.
#[derive(Debug)]
struct RegisteredScene3dPipeline {
    vs_module: vk::ShaderModule,
    fs_module: vk::ShaderModule,
    vs_entry: CString,
    fs_entry: CString,
    vertex_layouts: Vec<VertexBufferLayout>,
    color_format: Scene3dColorFormat,
    samples: MsaaSamples,
    depth_compare: Option<CompareOp>,
    cull_mode: CullMode,
    front_face: FrontFace,
    blend_alpha: bool,
    /// Primary compiled pipeline matching `has_depth = depth_compare.is_some()`.
    pipeline_primary: vk::Pipeline,
    /// Optional compiled variant for `depth_compare.is_none()` rendered into a `depth: true` target.
    pipeline_with_depth: vk::Pipeline,
}

impl RegisteredScene3dPipeline {
    fn destroy(&mut self, d: &ash::Device) {
        // SAFETY: caller ensured device/queue is idle; every handle belongs to `d` and is freed once.
        unsafe {
            if !self.pipeline_primary.is_null() {
                d.destroy_pipeline(self.pipeline_primary, None);
                self.pipeline_primary = vk::Pipeline::null();
            }
            if !self.pipeline_with_depth.is_null() {
                d.destroy_pipeline(self.pipeline_with_depth, None);
                self.pipeline_with_depth = vk::Pipeline::null();
            }
            if !self.vs_module.is_null() {
                d.destroy_shader_module(self.vs_module, None);
                self.vs_module = vk::ShaderModule::null();
            }
            if !self.fs_module.is_null() {
                d.destroy_shader_module(self.fs_module, None);
                self.fs_module = vk::ShaderModule::null();
            }
        }
    }
}

/// Owned Vulkan 1.1 state for `scene3d` targets, mesh buffers, pipelines, and pass execution.
#[derive(Debug)]
pub(super) struct VulkanScene3d {
    set_layouts: [vk::DescriptorSetLayout; 3],
    pipeline_layout: vk::PipelineLayout,
    desc_pool: vk::DescriptorPool,
    desc_pool_max_sets: u32,
    sampler_repeat: vk::Sampler,
    sampler_clamp: vk::Sampler,
    dummy_ubo: MappedVulkanBuffer,
    dummy_ssbo: MappedVulkanBuffer,
    draw_constants_buf: MappedVulkanBuffer,
    ubo_stride: usize,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    fence_timed_out: bool,
    render_passes: HashMap<RenderPassKey, vk::RenderPass>,
    targets: BTreeMap<Scene3dTargetId, Scene3dTarget>,
    buffers: BTreeMap<MeshBufferId, VkScene3dBuffer>,
    pipelines: BTreeMap<Scene3dPipelineId, RegisteredScene3dPipeline>,
}

impl VulkanScene3d {
    fn create(dev: &VulkanDevice, d: &ash::Device, min_ubo_align: u64) -> Result<Self, FfiError> {
        let align = usize::try_from(min_ubo_align.max(16)).unwrap_or(256);
        let ubo_stride = MAX_SCENE3D_DRAW_CONSTANTS.next_multiple_of(align);
        let mut s3d = Self {
            set_layouts: [vk::DescriptorSetLayout::null(); 3],
            pipeline_layout: vk::PipelineLayout::null(),
            desc_pool: vk::DescriptorPool::null(),
            desc_pool_max_sets: 0,
            sampler_repeat: vk::Sampler::null(),
            sampler_clamp: vk::Sampler::null(),
            dummy_ubo: MappedVulkanBuffer::default(),
            dummy_ssbo: MappedVulkanBuffer::default(),
            draw_constants_buf: MappedVulkanBuffer::default(),
            ubo_stride,
            cmd: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
            fence_timed_out: false,
            render_passes: HashMap::new(),
            targets: BTreeMap::new(),
            buffers: BTreeMap::new(),
            pipelines: BTreeMap::new(),
        };

        let init = (|| -> Result<(), FfiError> {
            // Fixed Cross-API 3D Binding Contract descriptor set layouts:
            // Set 0: binding 0 UBO, bindings 1..=3 SAMPLED_IMAGE, bindings 4..=5 SAMPLER
            let set0_bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(3)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(4)
                    .descriptor_type(vk::DescriptorType::SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(5)
                    .descriptor_type(vk::DescriptorType::SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
            ];
            let set0_ci = vk::DescriptorSetLayoutCreateInfo::default().bindings(&set0_bindings);
            // SAFETY: stack create-info and binding slice live through the call on `d`.
            s3d.set_layouts[0] = vk_res("vkCreateDescriptorSetLayout(scene3d_set0)", unsafe {
                d.create_descriptor_set_layout(&set0_ci, None)
            })?;

            // Set 1: binding 0 UBO, bindings 1..=4 SAMPLED_IMAGE
            let set1_bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(3)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(4)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
            ];
            let set1_ci = vk::DescriptorSetLayoutCreateInfo::default().bindings(&set1_bindings);
            // SAFETY: stack create-info and binding slice live through the call on `d`.
            s3d.set_layouts[1] = vk_res("vkCreateDescriptorSetLayout(scene3d_set1)", unsafe {
                d.create_descriptor_set_layout(&set1_ci, None)
            })?;

            // Set 2: binding 0 UBO (draw constants <= 128 B), bindings 1..=2 STORAGE_BUFFER
            let set2_bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(SCENE3D_STAGES),
            ];
            let set2_ci = vk::DescriptorSetLayoutCreateInfo::default().bindings(&set2_bindings);
            // SAFETY: stack create-info and binding slice live through the call on `d`.
            s3d.set_layouts[2] = vk_res("vkCreateDescriptorSetLayout(scene3d_set2)", unsafe {
                d.create_descriptor_set_layout(&set2_ci, None)
            })?;

            let plci = vk::PipelineLayoutCreateInfo::default().set_layouts(&s3d.set_layouts);
            // SAFETY: stack create-info referencing live descriptor set layouts on `d`.
            s3d.pipeline_layout = vk_res("vkCreatePipelineLayout(scene3d)", unsafe {
                d.create_pipeline_layout(&plci, None)
            })?;

            s3d.recreate_descriptor_pool(d, INITIAL_DESC_POOL_SETS)?;

            let repeat_ci = vk::SamplerCreateInfo::default()
                .mag_filter(vk::Filter::LINEAR)
                .min_filter(vk::Filter::LINEAR)
                .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                .address_mode_u(vk::SamplerAddressMode::REPEAT)
                .address_mode_v(vk::SamplerAddressMode::REPEAT)
                .address_mode_w(vk::SamplerAddressMode::REPEAT)
                .max_lod(vk::LOD_CLAMP_NONE);
            // SAFETY: stack sampler create-info on live `d`.
            s3d.sampler_repeat = vk_res("vkCreateSampler(scene3d_repeat)", unsafe {
                d.create_sampler(&repeat_ci, None)
            })?;

            let clamp_ci = vk::SamplerCreateInfo::default()
                .mag_filter(vk::Filter::LINEAR)
                .min_filter(vk::Filter::LINEAR)
                .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .max_lod(vk::LOD_CLAMP_NONE);
            // SAFETY: stack sampler create-info on live `d`.
            s3d.sampler_clamp = vk_res("vkCreateSampler(scene3d_clamp)", unsafe {
                d.create_sampler(&clamp_ci, None)
            })?;

            s3d.dummy_ubo = MappedVulkanBuffer::create(
                dev,
                d,
                DUMMY_BUFFER_BYTES,
                vk::BufferUsageFlags::UNIFORM_BUFFER,
            )?;
            s3d.dummy_ssbo = MappedVulkanBuffer::create(
                dev,
                d,
                DUMMY_BUFFER_BYTES,
                vk::BufferUsageFlags::STORAGE_BUFFER,
            )?;
            s3d.draw_constants_buf = MappedVulkanBuffer::create(
                dev,
                d,
                s3d.ubo_stride * 32,
                vk::BufferUsageFlags::UNIFORM_BUFFER,
            )?;

            let alloc = vk::CommandBufferAllocateInfo::default()
                .command_pool(dev.pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            // SAFETY: live command pool on `d`.
            let cmds = vk_res("vkAllocateCommandBuffers(scene3d)", unsafe {
                d.allocate_command_buffers(&alloc)
            })?;
            s3d.cmd = cmds[0];

            let fci = vk::FenceCreateInfo::default();
            // SAFETY: stack fence create-info on live `d`.
            s3d.fence = vk_res("vkCreateFence(scene3d)", unsafe {
                d.create_fence(&fci, None)
            })?;

            Ok(())
        })();

        match init {
            Ok(()) => Ok(s3d),
            Err(e) => {
                s3d.destroy(dev, d);
                Err(e)
            }
        }
    }

    fn recreate_descriptor_pool(&mut self, d: &ash::Device, max_sets: u32) -> Result<(), FfiError> {
        let draws = (max_sets / 3).max(1);
        let pool_sizes = [
            // Set 0 (1), Set 1 (1), Set 2 (1) => 3 UBOs per draw
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(draws * 3),
            // Set 0 (3), Set 1 (4) => 7 sampled images per draw
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(draws * 7),
            // Set 0 (2) => 2 samplers per draw
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::SAMPLER)
                .descriptor_count(draws * 2),
            // Set 2 (2) => 2 storage buffers per draw
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(draws * 2),
        ];
        let dpci = vk::DescriptorPoolCreateInfo::default()
            .max_sets(draws * 3)
            .pool_sizes(&pool_sizes);
        // SAFETY: stack create-info and pool_sizes slice live through the call on `d`.
        let new_pool = vk_res("vkCreateDescriptorPool(scene3d)", unsafe {
            d.create_descriptor_pool(&dpci, None)
        })?;
        if !self.desc_pool.is_null() {
            // SAFETY: prior scene3d passes have waited on `self.fence`, so old pool is idle.
            unsafe { d.destroy_descriptor_pool(self.desc_pool, None) };
        }
        self.desc_pool = new_pool;
        self.desc_pool_max_sets = draws * 3;
        Ok(())
    }

    fn ensure_draw_constants_capacity(
        &mut self,
        dev: &VulkanDevice,
        d: &ash::Device,
        draw_count: usize,
    ) -> Result<(), FfiError> {
        let needed = draw_count
            .max(1)
            .checked_mul(self.ubo_stride)
            .ok_or(FfiError::Backend("scene3d draw constant buffer overflow"))?;
        if self.draw_constants_buf.buf.capacity >= needed {
            return Ok(());
        }
        let grow = needed.next_power_of_two().max(self.ubo_stride * 32);
        let new_buf =
            MappedVulkanBuffer::create(dev, d, grow, vk::BufferUsageFlags::UNIFORM_BUFFER)?;
        self.draw_constants_buf.destroy(dev, d);
        self.draw_constants_buf = new_buf;
        Ok(())
    }

    fn get_or_create_render_pass(
        &mut self,
        d: &ash::Device,
        key: RenderPassKey,
    ) -> Result<vk::RenderPass, FfiError> {
        if let Some(&rp) = self.render_passes.get(&key) {
            return Ok(rp);
        }
        let color_fmt = vk_color_format(key.color_format);
        let samples = vk_samples(key.samples);
        let mut attachments = Vec::with_capacity(3);
        let color_ref = [vk::AttachmentReference::default()
            .attachment(0)
            .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
        let resolve_ref = [vk::AttachmentReference::default()
            .attachment(1)
            .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];

        match key.samples {
            MsaaSamples::X1 => {
                attachments.push(
                    vk::AttachmentDescription::default()
                        .format(color_fmt)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .load_op(if key.clear_color {
                            vk::AttachmentLoadOp::CLEAR
                        } else {
                            vk::AttachmentLoadOp::LOAD
                        })
                        .store_op(vk::AttachmentStoreOp::STORE)
                        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                        .initial_layout(if key.clear_color {
                            vk::ImageLayout::UNDEFINED
                        } else {
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                        })
                        .final_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
                );
            }
            MsaaSamples::X4 => {
                // Attachment 0: 4× MSAA color attachment.
                attachments.push(
                    vk::AttachmentDescription::default()
                        .format(color_fmt)
                        .samples(samples)
                        .load_op(if key.clear_color {
                            vk::AttachmentLoadOp::CLEAR
                        } else {
                            vk::AttachmentLoadOp::LOAD
                        })
                        .store_op(vk::AttachmentStoreOp::STORE)
                        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                        .initial_layout(if key.clear_color {
                            vk::ImageLayout::UNDEFINED
                        } else {
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
                        })
                        .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
                );
                // Attachment 1: 1× resolved color atlas texture (`finalLayout = SHADER_READ_ONLY_OPTIMAL`).
                attachments.push(
                    vk::AttachmentDescription::default()
                        .format(color_fmt)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .load_op(vk::AttachmentLoadOp::DONT_CARE)
                        .store_op(vk::AttachmentStoreOp::STORE)
                        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                        .initial_layout(vk::ImageLayout::UNDEFINED)
                        .final_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
                );
            }
        }

        let depth_ref = if key.has_depth {
            let depth_idx = attachments.len() as u32;
            attachments.push(
                vk::AttachmentDescription::default()
                    .format(vk::Format::D32_SFLOAT)
                    .samples(samples)
                    .load_op(if key.clear_depth {
                        vk::AttachmentLoadOp::CLEAR
                    } else {
                        vk::AttachmentLoadOp::LOAD
                    })
                    .store_op(vk::AttachmentStoreOp::DONT_CARE)
                    .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                    .initial_layout(if key.clear_depth {
                        vk::ImageLayout::UNDEFINED
                    } else {
                        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
                    })
                    .final_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            );
            Some(
                vk::AttachmentReference::default()
                    .attachment(depth_idx)
                    .layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            )
        } else {
            None
        };

        let mut subpass = vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_ref);
        if key.samples == MsaaSamples::X4 {
            subpass = subpass.resolve_attachments(&resolve_ref);
        }
        if let Some(ref dref) = depth_ref {
            subpass = subpass.depth_stencil_attachment(dref);
        }
        let subpasses = [subpass];

        let mut in_src_stage = vk::PipelineStageFlags::VERTEX_SHADER
            | vk::PipelineStageFlags::FRAGMENT_SHADER
            | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            | vk::PipelineStageFlags::TRANSFER;
        let mut in_dst_stage = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        let mut in_src_access = vk::AccessFlags::SHADER_READ
            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE
            | vk::AccessFlags::TRANSFER_WRITE;
        let mut in_dst_access =
            vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE;
        if key.has_depth {
            in_src_stage |= vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
            in_dst_stage |= vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
            in_src_access |= vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE;
            in_dst_access |= vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE;
        }

        let dependencies = [
            vk::SubpassDependency::default()
                .src_subpass(vk::SUBPASS_EXTERNAL)
                .dst_subpass(0)
                .src_stage_mask(in_src_stage)
                .dst_stage_mask(in_dst_stage)
                .src_access_mask(in_src_access)
                .dst_access_mask(in_dst_access),
            vk::SubpassDependency::default()
                .src_subpass(0)
                .dst_subpass(vk::SUBPASS_EXTERNAL)
                .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                .dst_stage_mask(
                    vk::PipelineStageFlags::VERTEX_SHADER
                        | vk::PipelineStageFlags::FRAGMENT_SHADER
                        | vk::PipelineStageFlags::TRANSFER,
                )
                .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_READ),
        ];

        let rpci = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpasses)
            .dependencies(&dependencies);
        // SAFETY: stack create-info and slices live through the call on `d`.
        let rp = vk_res("vkCreateRenderPass(scene3d)", unsafe {
            d.create_render_pass(&rpci, None)
        })?;
        self.render_passes.insert(key, rp);
        Ok(rp)
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_graphics_pipeline(
        &mut self,
        dev: &VulkanDevice,
        d: &ash::Device,
        vs_module: vk::ShaderModule,
        fs_module: vk::ShaderModule,
        vs_entry: &CStr,
        fs_entry: &CStr,
        vertex_layouts: &[VertexBufferLayout],
        color_format: Scene3dColorFormat,
        samples: MsaaSamples,
        has_depth: bool,
        depth_compare: Option<CompareOp>,
        depth_write: bool,
        cull_mode: CullMode,
        front_face: FrontFace,
        blend_alpha: bool,
    ) -> Result<vk::Pipeline, FfiError> {
        let rp = self.get_or_create_render_pass(
            d,
            RenderPassKey::compatible(color_format, samples, has_depth),
        )?;

        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vs_module)
                .name(vs_entry),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fs_module)
                .name(fs_entry),
        ];

        let mut bindings = Vec::with_capacity(vertex_layouts.len());
        let mut attrs = Vec::new();
        for layout in vertex_layouts {
            bindings.push(
                vk::VertexInputBindingDescription::default()
                    .binding(layout.slot)
                    .stride(layout.stride)
                    .input_rate(if layout.step_instance {
                        vk::VertexInputRate::INSTANCE
                    } else {
                        vk::VertexInputRate::VERTEX
                    }),
            );
            for attr in &layout.attributes {
                attrs.push(
                    vk::VertexInputAttributeDescription::default()
                        .location(attr.location)
                        .binding(layout.slot)
                        .format(vk_vertex_format(attr.format))
                        .offset(attr.offset),
                );
            }
        }
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attrs);

        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST)
            .primitive_restart_enable(false);

        let viewport_state = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);

        let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk_cull_mode(cull_mode))
            .front_face(vk_front_face(front_face))
            .line_width(1.0);

        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk_samples(samples));

        let depth_enabled = has_depth && depth_compare.is_some();
        let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(depth_enabled)
            .depth_write_enable(depth_enabled && depth_write)
            .depth_compare_op(depth_compare.map_or(vk::CompareOp::ALWAYS, vk_compare_op))
            .depth_bounds_test_enable(false)
            .stencil_test_enable(false);

        let blend_att = if blend_alpha {
            vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .alpha_blend_op(vk::BlendOp::ADD)
                .color_write_mask(vk::ColorComponentFlags::RGBA)
        } else {
            vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(false)
                .color_write_mask(vk::ColorComponentFlags::RGBA)
        };
        let blend_atts = [blend_att];
        let color_blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_atts);

        let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);

        let ci = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&rasterization)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth_stencil)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic)
            .layout(self.pipeline_layout)
            .render_pass(rp)
            .subpass(0);

        // SAFETY: all create-info structures and live shader/layout/render-pass handles outlive the call.
        let pipes = match unsafe { d.create_graphics_pipelines(dev.pipeline_cache, &[ci], None) } {
            Ok(p) => p,
            Err((partial, res)) => {
                for p in partial {
                    if !p.is_null() {
                        // SAFETY: partially created pipeline on `d`, never exposed.
                        unsafe { d.destroy_pipeline(p, None) };
                    }
                }
                return Err(vk_err("vkCreateGraphicsPipelines(scene3d)", res));
            }
        };
        dev.mark_pipeline_cache_dirty();
        Ok(pipes[0])
    }

    pub(super) fn destroy(&mut self, dev: &VulkanDevice, d: &ash::Device) {
        // Note: target resolved color images live in `dev.atlases` and are destroyed by `VulkanDevice::drop`.
        for mut target in core::mem::take(&mut self.targets).into_values() {
            target.destroy_attachments(dev, d);
        }
        for mut pipe in core::mem::take(&mut self.pipelines).into_values() {
            pipe.destroy(d);
        }
        for mut buf in core::mem::take(&mut self.buffers).into_values() {
            buf.destroy(dev, d);
        }
        self.draw_constants_buf.destroy(dev, d);
        self.dummy_ssbo.destroy(dev, d);
        self.dummy_ubo.destroy(dev, d);
        // SAFETY: device is idle during teardown (or init rollback); every handle belongs to `d` and is freed once.
        unsafe {
            for rp in core::mem::take(&mut self.render_passes).into_values() {
                if !rp.is_null() {
                    d.destroy_render_pass(rp, None);
                }
            }
            if !self.desc_pool.is_null() {
                d.destroy_descriptor_pool(self.desc_pool, None);
                self.desc_pool = vk::DescriptorPool::null();
            }
            if !self.pipeline_layout.is_null() {
                d.destroy_pipeline_layout(self.pipeline_layout, None);
                self.pipeline_layout = vk::PipelineLayout::null();
            }
            for layout in &mut self.set_layouts {
                if !layout.is_null() {
                    d.destroy_descriptor_set_layout(*layout, None);
                    *layout = vk::DescriptorSetLayout::null();
                }
            }
            if !self.sampler_repeat.is_null() {
                d.destroy_sampler(self.sampler_repeat, None);
                self.sampler_repeat = vk::Sampler::null();
            }
            if !self.sampler_clamp.is_null() {
                d.destroy_sampler(self.sampler_clamp, None);
                self.sampler_clamp = vk::Sampler::null();
            }
            if !self.fence.is_null() {
                d.destroy_fence(self.fence, None);
                self.fence = vk::Fence::null();
            }
            if !self.cmd.is_null() && !dev.pool.is_null() {
                d.free_command_buffers(dev.pool, &[self.cmd]);
                self.cmd = vk::CommandBuffer::null();
            }
        }
    }
}

fn create_attachment_image(
    dev: &VulkanDevice,
    d: &ash::Device,
    extent: [u32; 2],
    format: vk::Format,
    samples: vk::SampleCountFlags,
    usage: vk::ImageUsageFlags,
    subresource_range: vk::ImageSubresourceRange,
) -> Result<VulkanImage, FfiError> {
    dev.validate_image_extent_2d(extent[0], extent[1])?;
    let mut img = VulkanImage::default();
    let mut build = || -> Result<(), FfiError> {
        let ci = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: extent[0],
                height: extent[1],
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(samples)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: stack create-info on live `d`.
        img.image = vk_res("vkCreateImage(scene3d)", unsafe {
            d.create_image(&ci, None)
        })?;
        // SAFETY: live image handle on `d`.
        let req = unsafe { d.get_image_memory_requirements(img.image) };
        img.memory = dev.allocate(d, req, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        // SAFETY: fresh image and DEVICE_LOCAL memory sized to `req`.
        vk_res("vkBindImageMemory(scene3d)", unsafe {
            d.bind_image_memory(img.image, img.memory, 0)
        })?;
        let vci = vk::ImageViewCreateInfo::default()
            .image(img.image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(subresource_range);
        // SAFETY: stack create-info referencing live image on `d`.
        img.view = vk_res("vkCreateImageView(scene3d)", unsafe {
            d.create_image_view(&vci, None)
        })?;
        Ok(())
    };
    match build() {
        Ok(()) => Ok(img),
        Err(e) => {
            dev.destroy_image(d, img);
            Err(e)
        }
    }
}

fn spirv_bytes_to_words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&chunk| u32::from_le_bytes(chunk))
        .collect()
}

/// Pre-validated draw record ready for command buffer recording.
struct PreparedDraw {
    pipeline: vk::Pipeline,
    sets: [vk::DescriptorSet; 3],
    vertex_buffers: Vec<(u32, vk::Buffer)>,
    index_buffer: Option<(vk::Buffer, vk::IndexType)>,
    vertex_or_index_count: u32,
    instance_count: u32,
    first_vertex_or_index: u32,
    vertex_offset: i32,
}

impl VulkanDevice {
    fn check_scene3d_not_lost(&self) -> Result<(), FfiError> {
        if self.scene3d.as_ref().is_some_and(|s3d| s3d.fence_timed_out) {
            return Err(vk_err(
                "vkWaitForFences(scene3d)",
                vk::Result::ERROR_DEVICE_LOST,
            ));
        }
        Ok(())
    }

    fn ensure_scene3d(&mut self) -> Result<(), FfiError> {
        if !self.scene3d_cap.supported {
            return Err(FfiError::Backend(
                "Vulkan device does not support scene3d rendering",
            ));
        }
        self.check_scene3d_not_lost()?;
        if self.scene3d.is_none() {
            let d = self.dev()?.clone();
            self.scene3d = Some(VulkanScene3d::create(self, &d, self.scene3d_min_ubo_align)?);
        }
        Ok(())
    }
}

impl Scene3dExecutor for VulkanDevice {
    fn scene3d_capability(&self) -> Scene3dCapability {
        self.scene3d_cap
    }

    fn create_scene3d_target(
        &mut self,
        desc: Scene3dTargetDesc,
    ) -> Result<AtlasTextureId, FfiError> {
        desc.validate_against(&self.scene3d_cap)?;
        self.ensure_scene3d()?;
        self.finish()?;

        let d = self.dev()?.clone();
        let vk_fmt = vk_color_format(desc.color_format);
        let samples = vk_samples(desc.samples);

        // 1× resolved color image registered directly in `self.atlases` for zero-copy 2D compositing.
        let resolved_img = create_attachment_image(
            self,
            &d,
            [desc.width, desc.height],
            vk_fmt,
            vk::SampleCountFlags::TYPE_1,
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
            COLOR_RANGE,
        )?;

        let mut msaa_color: Option<VulkanImage> = None;
        let mut depth_image: Option<VulkanImage> = None;
        let mut framebuffer = vk::Framebuffer::null();

        let build = (|| -> Result<(), FfiError> {
            if desc.samples == MsaaSamples::X4 {
                msaa_color = Some(create_attachment_image(
                    self,
                    &d,
                    [desc.width, desc.height],
                    vk_fmt,
                    samples,
                    vk::ImageUsageFlags::COLOR_ATTACHMENT
                        | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT,
                    COLOR_RANGE,
                )?);
            }
            if desc.depth {
                depth_image = Some(create_attachment_image(
                    self,
                    &d,
                    [desc.width, desc.height],
                    vk::Format::D32_SFLOAT,
                    samples,
                    vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
                    DEPTH_RANGE,
                )?);
            }

            // Initialize image layouts so the atlas is immediately sampleable in `SHADER_READ_ONLY_OPTIMAL`
            // and MSAA/depth attachments are valid even if the first pass uses `clear_* = None`.
            let msaa_handle = msaa_color.map(|m| m.image);
            let depth_handle = depth_image.map(|di| di.image);
            let zero_clear = vk::ClearColorValue { float32: [0.0; 4] };
            self.submit([vk::Semaphore::null(); 2], |_, d, cmd| {
                image_barrier(
                    d,
                    cmd,
                    resolved_img.image,
                    [
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    ],
                    [vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE],
                    [
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                    ],
                );
                // SAFETY: recording command buffer; `resolved_img` is in TRANSFER_DST_OPTIMAL.
                unsafe {
                    d.cmd_clear_color_image(
                        cmd,
                        resolved_img.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &zero_clear,
                        &[COLOR_RANGE],
                    );
                }
                image_barrier(
                    d,
                    cmd,
                    resolved_img.image,
                    [
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ],
                    [
                        vk::AccessFlags::TRANSFER_WRITE,
                        vk::AccessFlags::SHADER_READ,
                    ],
                    [
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::VERTEX_SHADER
                            | vk::PipelineStageFlags::FRAGMENT_SHADER,
                    ],
                );
                if let Some(m_img) = msaa_handle {
                    image_barrier(
                        d,
                        cmd,
                        m_img,
                        [
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        ],
                        [
                            vk::AccessFlags::empty(),
                            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                        ],
                        [
                            vk::PipelineStageFlags::TOP_OF_PIPE,
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        ],
                    );
                }
                if let Some(d_img) = depth_handle {
                    let depth_barrier = vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(d_img)
                        .subresource_range(DEPTH_RANGE);
                    // SAFETY: recording command buffer; live depth image and stack barrier struct.
                    unsafe {
                        d.cmd_pipeline_barrier(
                            cmd,
                            vk::PipelineStageFlags::TOP_OF_PIPE,
                            vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS,
                            vk::DependencyFlags::empty(),
                            &[],
                            &[],
                            &[depth_barrier],
                        );
                    }
                }
                Ok(())
            })?;

            let s3d = self
                .scene3d
                .as_mut()
                .ok_or(FfiError::Backend("scene3d state not initialized"))?;
            let compat_rp = s3d.get_or_create_render_pass(
                &d,
                RenderPassKey::compatible(desc.color_format, desc.samples, desc.depth),
            )?;

            let mut fb_views = Vec::with_capacity(3);
            if let Some(msaa) = msaa_color {
                fb_views.push(msaa.view);
            }
            fb_views.push(resolved_img.view);
            if let Some(depth) = depth_image {
                fb_views.push(depth.view);
            }
            let fbci = vk::FramebufferCreateInfo::default()
                .render_pass(compat_rp)
                .attachments(&fb_views)
                .width(desc.width)
                .height(desc.height)
                .layers(1);
            // SAFETY: stack create-info referencing live compatible render pass and image views.
            framebuffer = vk_res("vkCreateFramebuffer(scene3d)", unsafe {
                d.create_framebuffer(&fbci, None)
            })?;
            Ok(())
        })();

        if let Err(e) = build {
            if !framebuffer.is_null() {
                // SAFETY: freshly created framebuffer on `d`, never submitted.
                unsafe { d.destroy_framebuffer(framebuffer, None) };
            }
            if let Some(msaa) = msaa_color {
                self.destroy_image(&d, msaa);
            }
            if let Some(depth) = depth_image {
                self.destroy_image(&d, depth);
            }
            self.destroy_image(&d, resolved_img);
            return Err(e);
        }

        // Replace any previous target with the same ID cleanly.
        let old_target = self
            .scene3d
            .as_mut()
            .and_then(|s3d| s3d.targets.remove(&desc.id));
        if let Some(mut old) = old_target {
            old.destroy_attachments(self, &d);
            if let Some(pos) = self
                .atlases
                .iter()
                .position(|(a, img)| a.id == old.color_atlas_id && img.view == old.resolved_view)
            {
                let (_, old_atlas_img) = self.atlases.swap_remove(pos);
                self.destroy_image(&d, old_atlas_img);
            }
        }
        // Replace any existing atlas occupying `desc.color_atlas_id`.
        if let Some(pos) = self
            .atlases
            .iter()
            .position(|(a, _)| a.id == desc.color_atlas_id)
        {
            let (_, old_img) = self.atlases.swap_remove(pos);
            self.destroy_image(&d, old_img);
        }

        let atlas_desc = AtlasTextureDesc {
            id: desc.color_atlas_id,
            format: desc.color_format.to_atlas_format(),
            width: desc.width,
            height: desc.height,
            storage: false,
        };
        self.atlases.push((atlas_desc, resolved_img));

        let target = Scene3dTarget {
            width: desc.width,
            height: desc.height,
            color_format: desc.color_format,
            samples: desc.samples,
            has_depth: desc.depth,
            color_atlas_id: desc.color_atlas_id,
            resolved_view: resolved_img.view,
            msaa_color,
            depth_image,
            framebuffer,
        };
        if let Some(s3d) = self.scene3d.as_mut() {
            s3d.targets.insert(desc.id, target);
        }
        Ok(desc.color_atlas_id)
    }

    fn destroy_scene3d_target(&mut self, id: Scene3dTargetId) {
        if self.device_loss.should_leak_on_teardown()
            || self.scene3d.as_ref().is_some_and(|s3d| s3d.fence_timed_out)
        {
            return;
        }
        let has = self
            .scene3d
            .as_ref()
            .is_some_and(|s3d| s3d.targets.contains_key(&id));
        if !has {
            return;
        }
        if self.finish().is_err() && !self.device_loss.is_driver_lost() {
            // Fence wait timed out or failed without driver-confirmed device loss: skip
            // synchronous destroy so in-flight GPU work never hits `VUID-05149`.
            return;
        }
        let Ok(d) = self.dev().cloned() else {
            return;
        };
        let removed = self
            .scene3d
            .as_mut()
            .and_then(|s3d| s3d.targets.remove(&id));
        if let Some(mut target) = removed {
            target.destroy_attachments(self, &d);
            if let Some(pos) = self.atlases.iter().position(|(a, img)| {
                a.id == target.color_atlas_id && img.view == target.resolved_view
            }) {
                let (_, img) = self.atlases.swap_remove(pos);
                self.destroy_image(&d, img);
            }
        }
    }

    fn target_color_atlas_id(&self, id: Scene3dTargetId) -> Option<AtlasTextureId> {
        self.scene3d
            .as_ref()?
            .targets
            .get(&id)
            .map(|t| t.color_atlas_id)
    }

    fn create_mesh_buffer(&mut self, desc: MeshBufferDesc) -> Result<(), FfiError> {
        desc.validate()?;
        self.ensure_scene3d()?;
        let replacing = self
            .scene3d
            .as_ref()
            .is_some_and(|s3d| s3d.buffers.contains_key(&desc.id));
        if replacing {
            self.finish()?;
        }
        let d = self.dev()?.clone();
        let size = usize::try_from(desc.byte_len)
            .map_err(|_| FfiError::Backend("scene3d mesh buffer exceeds address space"))?;
        let vk_usage = match desc.usage {
            MeshBufferUsage::Vertex => vk::BufferUsageFlags::VERTEX_BUFFER,
            MeshBufferUsage::Index => vk::BufferUsageFlags::INDEX_BUFFER,
            MeshBufferUsage::Uniform => vk::BufferUsageFlags::UNIFORM_BUFFER,
            MeshBufferUsage::StorageRead => vk::BufferUsageFlags::STORAGE_BUFFER,
        } | vk::BufferUsageFlags::TRANSFER_DST;
        let new_buf = VkScene3dBuffer {
            usage: desc.usage,
            backing: MappedVulkanBuffer::create(self, &d, size, vk_usage)?,
        };
        let old = self
            .scene3d
            .as_mut()
            .and_then(|s3d| s3d.buffers.insert(desc.id, new_buf));
        if let Some(mut old_buf) = old {
            old_buf.destroy(self, &d);
        }
        Ok(())
    }

    fn destroy_mesh_buffer(&mut self, id: MeshBufferId) {
        if self.device_loss.should_leak_on_teardown()
            || self.scene3d.as_ref().is_some_and(|s3d| s3d.fence_timed_out)
        {
            return;
        }
        let has = self
            .scene3d
            .as_ref()
            .is_some_and(|s3d| s3d.buffers.contains_key(&id));
        if !has {
            return;
        }
        if self.finish().is_err() && !self.device_loss.is_driver_lost() {
            return;
        }
        let Ok(d) = self.dev().cloned() else {
            return;
        };
        if let Some(mut old) = self
            .scene3d
            .as_mut()
            .and_then(|s3d| s3d.buffers.remove(&id))
        {
            old.destroy(self, &d);
        }
    }

    fn upload_mesh_buffer(&mut self, upload: Scene3dBufferUpload<'_>) -> Result<(), FfiError> {
        self.check_scene3d_not_lost()?;
        let buf = self
            .scene3d
            .as_ref()
            .and_then(|s3d| s3d.buffers.get(&upload.buffer))
            .ok_or(FfiError::Backend("unknown scene3d mesh buffer"))?;
        upload.validate(buf.backing.buf.capacity as u64)?;
        if upload.bytes.is_empty() {
            return Ok(());
        }
        let offset = usize::try_from(upload.offset)
            .map_err(|_| FfiError::Backend("scene3d upload offset exceeds address space"))?;
        let mapped = buf.backing.mapped;
        if mapped.is_null() {
            return Err(FfiError::Backend("scene3d mesh buffer is not mapped"));
        }
        // SAFETY: `upload.validate` verified `offset + upload.bytes.len() <= buf.backing.buf.capacity`,
        // `mapped` is persistently mapped HOST_COHERENT memory, and prior passes have completed.
        unsafe {
            ptr::copy_nonoverlapping(
                upload.bytes.as_ptr(),
                mapped.add(offset),
                upload.bytes.len(),
            );
        }
        Ok(())
    }

    fn register_scene3d_pipeline(&mut self, desc: Scene3dPipelineDesc) -> Result<(), FfiError> {
        desc.validate()?;
        if desc.spirv_vs.is_empty() || desc.spirv_fs.is_empty() {
            return Err(FfiError::Backend(
                "scene3d pipeline missing SPIR-V vertex/fragment payload",
            ));
        }
        if desc.samples.count() > self.scene3d_cap.max_msaa_samples.count() {
            return Err(FfiError::Backend(
                "scene3d pipeline MSAA sample count exceeds backend capability",
            ));
        }
        self.ensure_scene3d()?;
        let replacing = self
            .scene3d
            .as_ref()
            .is_some_and(|s3d| s3d.pipelines.contains_key(&desc.id));
        if replacing {
            self.finish()?;
        }

        let vs_entry = CString::new(desc.vs_entry.as_str())
            .map_err(|_| FfiError::Backend("invalid scene3d vertex shader entry point"))?;
        let fs_entry = CString::new(desc.fs_entry.as_str())
            .map_err(|_| FfiError::Backend("invalid scene3d fragment shader entry point"))?;
        let vs_words = spirv_bytes_to_words(&desc.spirv_vs);
        let fs_words = spirv_bytes_to_words(&desc.spirv_fs);

        let d = self.dev()?.clone();
        let vs_ci = vk::ShaderModuleCreateInfo::default().code(&vs_words);
        // SAFETY: `vs_words` is validated 4-byte-aligned SPIR-V living through the call on `d`.
        let vs_module = vk_res("vkCreateShaderModule(scene3d_vs)", unsafe {
            d.create_shader_module(&vs_ci, None)
        })?;
        let fs_ci = vk::ShaderModuleCreateInfo::default().code(&fs_words);
        // SAFETY: `fs_words` is validated 4-byte-aligned SPIR-V living through the call on `d`.
        let fs_module = match vk_res("vkCreateShaderModule(scene3d_fs)", unsafe {
            d.create_shader_module(&fs_ci, None)
        }) {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: freshly created `vs_module` on `d`, cleaned up on FS failure.
                unsafe { d.destroy_shader_module(vs_module, None) };
                return Err(e);
            }
        };

        let mut s3d = self
            .scene3d
            .take()
            .ok_or(FfiError::Backend("scene3d state not initialized"))?;
        let primary_res = s3d.compile_graphics_pipeline(
            self,
            &d,
            vs_module,
            fs_module,
            &vs_entry,
            &fs_entry,
            &desc.vertex_layouts,
            desc.color_format,
            desc.samples,
            desc.depth_compare.is_some(),
            desc.depth_compare,
            desc.depth_write,
            desc.cull_mode,
            desc.front_face,
            desc.blend_alpha,
        );
        self.scene3d = Some(s3d);

        let pipeline_primary = match primary_res {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: freshly created shader modules on `d`, cleaned up on pipeline failure.
                unsafe {
                    d.destroy_shader_module(vs_module, None);
                    d.destroy_shader_module(fs_module, None);
                }
                return Err(e);
            }
        };

        let registered = RegisteredScene3dPipeline {
            vs_module,
            fs_module,
            vs_entry,
            fs_entry,
            vertex_layouts: desc.vertex_layouts,
            color_format: desc.color_format,
            samples: desc.samples,
            depth_compare: desc.depth_compare,
            cull_mode: desc.cull_mode,
            front_face: desc.front_face,
            blend_alpha: desc.blend_alpha,
            pipeline_primary,
            pipeline_with_depth: vk::Pipeline::null(),
        };
        if let Some(mut old) = self
            .scene3d
            .as_mut()
            .and_then(|s3d| s3d.pipelines.insert(desc.id, registered))
        {
            old.destroy(&d);
        }
        Ok(())
    }

    fn destroy_scene3d_pipeline(&mut self, id: Scene3dPipelineId) {
        if self.device_loss.should_leak_on_teardown()
            || self.scene3d.as_ref().is_some_and(|s3d| s3d.fence_timed_out)
        {
            return;
        }
        let has = self
            .scene3d
            .as_ref()
            .is_some_and(|s3d| s3d.pipelines.contains_key(&id));
        if !has {
            return;
        }
        if self.finish().is_err() && !self.device_loss.is_driver_lost() {
            return;
        }
        let Ok(d) = self.dev().cloned() else {
            return;
        };
        if let Some(mut old) = self
            .scene3d
            .as_mut()
            .and_then(|s3d| s3d.pipelines.remove(&id))
        {
            old.destroy(&d);
        }
    }

    fn execute_scene3d_pass(&mut self, pass: &Scene3dPass<'_>) -> Result<Scene3dReceipt, FfiError> {
        self.check_scene3d_not_lost()?;
        pass.validate()?;
        if !self.scene3d_cap.supported {
            return Err(FfiError::Backend(
                "Vulkan device does not support scene3d rendering",
            ));
        }

        // Drain any in-flight 2D frames before mutating the target's atlas image.
        self.finish()?;
        let d = self.dev()?.clone();
        let timeout = self.fence_timeout_ns();

        // Take `scene3d` temporarily so we can borrow `&self` cleanly during preparation and restore on every exit.
        let mut s3d = self
            .scene3d
            .take()
            .ok_or(FfiError::Backend("unknown scene3d render target"))?;

        let result = (|| -> Result<Scene3dReceipt, FfiError> {
            let (
                target_w,
                target_h,
                target_fmt,
                target_samples,
                target_has_depth,
                target_atlas_id,
                target_resolved_view,
                target_fb,
            ) = {
                let target = s3d
                    .targets
                    .get(&pass.target)
                    .ok_or(FfiError::Backend("unknown scene3d render target"))?;
                (
                    target.width,
                    target.height,
                    target.color_format,
                    target.samples,
                    target.has_depth,
                    target.color_atlas_id,
                    target.resolved_view,
                    target.framebuffer,
                )
            };

            let atlas_alive = self
                .atlases
                .iter()
                .any(|(a, img)| a.id == target_atlas_id && img.view == target_resolved_view);
            if !atlas_alive {
                return Err(FfiError::Backend(
                    "scene3d target atlas was replaced or removed",
                ));
            }
            if target_samples == MsaaSamples::X4 && pass.clear_color.is_none() {
                return Err(FfiError::Backend(
                    "scene3d 4x MSAA target requires pass.clear_color = Some(_)",
                ));
            }
            if target_has_depth && pass.clear_depth.is_none() {
                return Err(FfiError::Backend(
                    "scene3d depth target requires pass.clear_depth = Some(_)",
                ));
            }

            let [vx, vy, vw, vh] =
                pass.viewport
                    .unwrap_or([0.0, 0.0, target_w as f32, target_h as f32]);
            if vx >= target_w as f32 || vy >= target_h as f32 {
                return Err(FfiError::Backend(
                    "scene3d viewport origin exceeds target dimensions",
                ));
            }
            let sx = (vx.floor() as i32).max(0);
            let sy = (vy.floor() as i32).max(0);
            let sw = ((vx + vw).ceil().min(target_w as f32) as u32).saturating_sub(sx as u32);
            let sh = ((vy + vh).ceil().min(target_h as f32) as u32).saturating_sub(sy as u32);
            if sw == 0 || sh == 0 {
                return Err(FfiError::Backend("scene3d scissor rectangle is empty"));
            }

            // Ensure draw constants staging buffer and descriptor pool can hold every draw in the pass.
            s3d.ensure_draw_constants_capacity(self, &d, pass.draws.len())?;
            let needed_sets = (pass.draws.len() as u32)
                .checked_mul(3)
                .ok_or(FfiError::Backend("scene3d draw count overflow"))?;
            if needed_sets > s3d.desc_pool_max_sets {
                let grow_sets = needed_sets.next_power_of_two().max(INITIAL_DESC_POOL_SETS);
                // Keep exact multiple of 3 sets per draw.
                let aligned = grow_sets.div_ceil(3) * 3;
                s3d.recreate_descriptor_pool(&d, aligned)?;
            } else {
                // SAFETY: previous `execute_scene3d_pass` waited on `s3d.fence`, so the pool is idle.
                vk_res("vkResetDescriptorPool(scene3d)", unsafe {
                    d.reset_descriptor_pool(s3d.desc_pool, vk::DescriptorPoolResetFlags::empty())
                })?;
            }

            let dummy_tex_view = self.dummies[1].view;
            let mut prepared = Vec::with_capacity(pass.draws.len());
            let mut total_triangles = 0u64;

            for (draw_idx, draw) in pass.draws.iter().enumerate() {
                // Validate pipeline compatibility and lazily compile the depth-compatible variant when a
                // depthless pipeline renders into a target that carries a depth attachment.
                let needs_depth_variant = {
                    let p = s3d
                        .pipelines
                        .get(&draw.pipeline)
                        .ok_or(FfiError::Backend("unknown scene3d pipeline"))?;
                    if p.color_format != target_fmt {
                        return Err(FfiError::Backend(
                            "scene3d pipeline color format does not match target",
                        ));
                    }
                    if p.samples != target_samples {
                        return Err(FfiError::Backend(
                            "scene3d pipeline MSAA samples do not match target",
                        ));
                    }
                    if p.depth_compare.is_some() && !target_has_depth {
                        return Err(FfiError::Backend(
                            "scene3d pipeline requires a depth attachment",
                        ));
                    }
                    p.depth_compare.is_none() && target_has_depth && p.pipeline_with_depth.is_null()
                };

                if needs_depth_variant {
                    let (
                        vs_module,
                        fs_module,
                        vs_entry,
                        fs_entry,
                        vertex_layouts,
                        color_format,
                        samples,
                        cull_mode,
                        front_face,
                        blend_alpha,
                    ) = {
                        let p = s3d
                            .pipelines
                            .get(&draw.pipeline)
                            .ok_or(FfiError::Backend("unknown scene3d pipeline"))?;
                        (
                            p.vs_module,
                            p.fs_module,
                            p.vs_entry.clone(),
                            p.fs_entry.clone(),
                            p.vertex_layouts.clone(),
                            p.color_format,
                            p.samples,
                            p.cull_mode,
                            p.front_face,
                            p.blend_alpha,
                        )
                    };
                    let variant = s3d.compile_graphics_pipeline(
                        self,
                        &d,
                        vs_module,
                        fs_module,
                        &vs_entry,
                        &fs_entry,
                        &vertex_layouts,
                        color_format,
                        samples,
                        true,
                        None,
                        false,
                        cull_mode,
                        front_face,
                        blend_alpha,
                    )?;
                    if let Some(p) = s3d.pipelines.get_mut(&draw.pipeline) {
                        p.pipeline_with_depth = variant;
                    }
                }

                let vk_pipe = {
                    let p = s3d
                        .pipelines
                        .get(&draw.pipeline)
                        .ok_or(FfiError::Backend("unknown scene3d pipeline"))?;
                    if p.depth_compare.is_none() && target_has_depth {
                        p.pipeline_with_depth
                    } else {
                        p.pipeline_primary
                    }
                };

                // Resolve vertex buffers.
                let mut vbs = Vec::with_capacity(draw.vertex_buffers.len());
                for &(slot, vb_id) in draw.vertex_buffers {
                    let b = s3d
                        .buffers
                        .get(&vb_id)
                        .ok_or(FfiError::Backend("unknown scene3d vertex buffer"))?;
                    if b.usage != MeshBufferUsage::Vertex {
                        return Err(FfiError::Backend(
                            "scene3d buffer bound to vertex slot is not MeshBufferUsage::Vertex",
                        ));
                    }
                    vbs.push((slot, b.backing.buf.buffer));
                }

                // Resolve optional index buffer with bounds validation.
                let ib = if let Some((ib_id, idx_fmt)) = draw.index_buffer {
                    let b = s3d
                        .buffers
                        .get(&ib_id)
                        .ok_or(FfiError::Backend("unknown scene3d index buffer"))?;
                    if b.usage != MeshBufferUsage::Index {
                        return Err(FfiError::Backend(
                            "scene3d buffer bound to index slot is not MeshBufferUsage::Index",
                        ));
                    }
                    let end_bytes = (u64::from(draw.first_vertex_or_index)
                        + u64::from(draw.vertex_or_index_count))
                    .saturating_mul(u64::from(idx_fmt.byte_size()));
                    if end_bytes > b.backing.buf.capacity as u64 {
                        return Err(FfiError::Backend(
                            "scene3d indexed draw exceeds index buffer bounds",
                        ));
                    }
                    Some((b.backing.buf.buffer, vk_index_type(idx_fmt)))
                } else {
                    None
                };

                // Resolve UBOs (`frame_uniform`, `material_uniform`).
                let frame_ubo = match draw.frame_uniform {
                    Some(id) => {
                        let b = s3d
                            .buffers
                            .get(&id)
                            .ok_or(FfiError::Backend("unknown scene3d frame uniform buffer"))?;
                        if b.usage != MeshBufferUsage::Uniform {
                            return Err(FfiError::Backend(
                                "scene3d buffer bound to frame uniform slot is not MeshBufferUsage::Uniform",
                            ));
                        }
                        vk::DescriptorBufferInfo::default()
                            .buffer(b.backing.buf.buffer)
                            .offset(0)
                            .range(b.backing.buf.capacity as u64)
                    }
                    None => vk::DescriptorBufferInfo::default()
                        .buffer(s3d.dummy_ubo.buf.buffer)
                        .offset(0)
                        .range(s3d.dummy_ubo.buf.capacity as u64),
                };
                let mat_ubo = match draw.material_uniform {
                    Some(id) => {
                        let b = s3d
                            .buffers
                            .get(&id)
                            .ok_or(FfiError::Backend("unknown scene3d material uniform buffer"))?;
                        if b.usage != MeshBufferUsage::Uniform {
                            return Err(FfiError::Backend(
                                "scene3d buffer bound to material uniform slot is not MeshBufferUsage::Uniform",
                            ));
                        }
                        vk::DescriptorBufferInfo::default()
                            .buffer(b.backing.buf.buffer)
                            .offset(0)
                            .range(b.backing.buf.capacity as u64)
                    }
                    None => vk::DescriptorBufferInfo::default()
                        .buffer(s3d.dummy_ubo.buf.buffer)
                        .offset(0)
                        .range(s3d.dummy_ubo.buf.capacity as u64),
                };

                // Stage draw constants into this draw's aligned UBO slice.
                let dc_offset = draw_idx * s3d.ubo_stride;
                // SAFETY: `ensure_draw_constants_capacity` guarantees `dc_offset + MAX_SCENE3D_DRAW_CONSTANTS <= capacity`.
                unsafe {
                    let slot_ptr = s3d.draw_constants_buf.mapped.add(dc_offset);
                    ptr::write_bytes(slot_ptr, 0, MAX_SCENE3D_DRAW_CONSTANTS);
                    if !draw.draw_constants.is_empty() {
                        ptr::copy_nonoverlapping(
                            draw.draw_constants.as_ptr(),
                            slot_ptr,
                            draw.draw_constants.len(),
                        );
                    }
                }
                let draw_const_ubo = vk::DescriptorBufferInfo::default()
                    .buffer(s3d.draw_constants_buf.buf.buffer)
                    .offset(dc_offset as u64)
                    .range(MAX_SCENE3D_DRAW_CONSTANTS as u64);

                // Resolve read-only storage buffers (`slot 0 -> binding 1`, `slot 1 -> binding 2`).
                let mut storage_infos = [
                    vk::DescriptorBufferInfo::default()
                        .buffer(s3d.dummy_ssbo.buf.buffer)
                        .offset(0)
                        .range(s3d.dummy_ssbo.buf.capacity as u64),
                    vk::DescriptorBufferInfo::default()
                        .buffer(s3d.dummy_ssbo.buf.buffer)
                        .offset(0)
                        .range(s3d.dummy_ssbo.buf.capacity as u64),
                ];
                for &(slot, sb_id) in draw.storage_buffers {
                    let b = s3d
                        .buffers
                        .get(&sb_id)
                        .ok_or(FfiError::Backend("unknown scene3d storage buffer"))?;
                    if b.usage != MeshBufferUsage::StorageRead {
                        return Err(FfiError::Backend(
                            "scene3d buffer bound to storage slot is not MeshBufferUsage::StorageRead",
                        ));
                    }
                    storage_infos[slot as usize] = vk::DescriptorBufferInfo::default()
                        .buffer(b.backing.buf.buffer)
                        .offset(0)
                        .range(b.backing.buf.capacity as u64);
                }

                // Resolve sampled atlas textures across slots 0..8.
                // Slots 0..=2 -> Set 0 bindings 1..=3; slots 4..=7 -> Set 1 bindings 1..=4.
                let mut tex_views = [dummy_tex_view; 8];
                for &(slot, tex_id) in draw.textures {
                    if tex_id == target_atlas_id {
                        return Err(FfiError::Backend(
                            "scene3d draw cannot sample its active render target",
                        ));
                    }
                    let view = self
                        .atlases
                        .iter()
                        .find(|(a, _)| a.id == tex_id)
                        .map(|(_, img)| img.view)
                        .ok_or(FfiError::UnknownAtlas(tex_id))?;
                    tex_views[slot as usize] = view;
                }

                // Allocate 3 descriptor sets for this draw.
                let alloc_info = vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(s3d.desc_pool)
                    .set_layouts(&s3d.set_layouts);
                // SAFETY: pool was reset/sized for `pass.draws.len() * 3` sets; layouts are live.
                let sets_vec = vk_res("vkAllocateDescriptorSets(scene3d)", unsafe {
                    d.allocate_descriptor_sets(&alloc_info)
                })?;
                let sets = [sets_vec[0], sets_vec[1], sets_vec[2]];

                let frame_ubo_arr = [frame_ubo];
                let mat_ubo_arr = [mat_ubo];
                let dc_ubo_arr = [draw_const_ubo];
                let sb0_arr = [storage_infos[0]];
                let sb1_arr = [storage_infos[1]];
                let img_infos = tex_views.map(|v| {
                    [vk::DescriptorImageInfo::default()
                        .image_view(v)
                        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]
                });
                let samp0_arr = [vk::DescriptorImageInfo::default().sampler(s3d.sampler_repeat)];
                let samp1_arr = [vk::DescriptorImageInfo::default().sampler(s3d.sampler_clamp)];

                let writes = [
                    // Set 0: Frame UBO + 3 IBL/LUT textures + 2 samplers
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[0])
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                        .buffer_info(&frame_ubo_arr),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[0])
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&img_infos[0]),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[0])
                        .dst_binding(2)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&img_infos[1]),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[0])
                        .dst_binding(3)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&img_infos[2]),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[0])
                        .dst_binding(4)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .image_info(&samp0_arr),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[0])
                        .dst_binding(5)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .image_info(&samp1_arr),
                    // Set 1: Material UBO + 4 material textures (slots 4..=7)
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[1])
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                        .buffer_info(&mat_ubo_arr),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[1])
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&img_infos[4]),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[1])
                        .dst_binding(2)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&img_infos[5]),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[1])
                        .dst_binding(3)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&img_infos[6]),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[1])
                        .dst_binding(4)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&img_infos[7]),
                    // Set 2: Draw constants UBO + 2 read-only storage buffers
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[2])
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                        .buffer_info(&dc_ubo_arr),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[2])
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&sb0_arr),
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[2])
                        .dst_binding(2)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&sb1_arr),
                ];
                // SAFETY: all descriptor sets, buffers, views, samplers, and write structs live through the call.
                unsafe { d.update_descriptor_sets(&writes, &[]) };

                total_triangles = total_triangles.saturating_add(draw.triangle_count());
                prepared.push(PreparedDraw {
                    pipeline: vk_pipe,
                    sets,
                    vertex_buffers: vbs,
                    index_buffer: ib,
                    vertex_or_index_count: draw.vertex_or_index_count,
                    instance_count: draw.instance_count,
                    first_vertex_or_index: draw.first_vertex_or_index,
                    vertex_offset: draw.vertex_offset,
                });
            }

            let rp = s3d.get_or_create_render_pass(
                &d,
                RenderPassKey {
                    color_format: target_fmt,
                    samples: target_samples,
                    has_depth: target_has_depth,
                    clear_color: pass.clear_color.is_some(),
                    clear_depth: target_has_depth && pass.clear_depth.is_some(),
                },
            )?;

            let mut clear_values = Vec::with_capacity(3);
            clear_values.push(vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: pass.clear_color.unwrap_or([0.0; 4]),
                },
            });
            if target_samples == MsaaSamples::X4 {
                // Attachment 1 is the resolve target (`load_op = DONT_CARE`), slot still required before depth index 2.
                clear_values.push(vk::ClearValue {
                    color: vk::ClearColorValue { float32: [0.0; 4] },
                });
            }
            if target_has_depth {
                clear_values.push(vk::ClearValue {
                    depth_stencil: vk::ClearDepthStencilValue {
                        depth: pass.clear_depth.unwrap_or(0.0),
                        stencil: 0,
                    },
                });
            }

            let cmd = s3d.cmd;
            // SAFETY: `s3d.cmd` is idle (prior pass waited on `s3d.fence`).
            vk_res("vkResetCommandBuffer(scene3d)", unsafe {
                d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
            })?;
            let begin_info = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            // SAFETY: stack begin-info on idle command buffer.
            vk_res("vkBeginCommandBuffer(scene3d)", unsafe {
                d.begin_command_buffer(cmd, &begin_info)
            })?;

            let rp_begin = vk::RenderPassBeginInfo::default()
                .render_pass(rp)
                .framebuffer(target_fb)
                .render_area(vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: vk::Extent2D {
                        width: target_w,
                        height: target_h,
                    },
                })
                .clear_values(&clear_values);

            // Vulkan 1.1 (`VK_KHR_maintenance1`) negative-height viewport for D3D11/Metal Y-up NDC parity.
            let viewport = vk::Viewport {
                x: vx,
                y: vy + vh,
                width: vw,
                height: -vh,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            let scissor = vk::Rect2D {
                offset: vk::Offset2D { x: sx, y: sy },
                extent: vk::Extent2D {
                    width: sw,
                    height: sh,
                },
            };

            // SAFETY: `cmd` is recording; `rp`, `target_fb`, pipelines, sets, and buffers are live and validated.
            unsafe {
                d.cmd_begin_render_pass(cmd, &rp_begin, vk::SubpassContents::INLINE);
                d.cmd_set_viewport(cmd, 0, &[viewport]);
                d.cmd_set_scissor(cmd, 0, &[scissor]);

                for draw in &prepared {
                    d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, draw.pipeline);
                    d.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        s3d.pipeline_layout,
                        0,
                        &draw.sets,
                        &[],
                    );
                    for &(slot, vb) in &draw.vertex_buffers {
                        d.cmd_bind_vertex_buffers(cmd, slot, &[vb], &[0]);
                    }
                    if let Some((ib, idx_ty)) = draw.index_buffer {
                        d.cmd_bind_index_buffer(cmd, ib, 0, idx_ty);
                        d.cmd_draw_indexed(
                            cmd,
                            draw.vertex_or_index_count,
                            draw.instance_count,
                            draw.first_vertex_or_index,
                            draw.vertex_offset,
                            0,
                        );
                    } else {
                        d.cmd_draw(
                            cmd,
                            draw.vertex_or_index_count,
                            draw.instance_count,
                            draw.first_vertex_or_index,
                            0,
                        );
                    }
                }

                d.cmd_end_render_pass(cmd);
            }

            // SAFETY: `cmd` is in recording state with render pass closed.
            vk_res("vkEndCommandBuffer(scene3d)", unsafe {
                d.end_command_buffer(cmd)
            })?;

            let cmds = [cmd];
            let si = vk::SubmitInfo::default().command_buffers(&cmds);
            // SAFETY: executable command buffer and unsignaled `s3d.fence` submitted on graphics queue.
            let submitted = unsafe { d.queue_submit(self.queue, &[si], s3d.fence) };
            self.device_loss
                .check_vk_result("vkQueueSubmit(scene3d)", submitted)?;
            // SAFETY: `s3d.fence` was just submitted above.
            let waited = unsafe { d.wait_for_fences(&[s3d.fence], true, timeout) };
            finalize_scene3d_fence_wait(
                &self.device_loss,
                &mut s3d.fence_timed_out,
                waited,
                || {
                    // SAFETY: `s3d.fence` is signaled and no longer in use after `wait_for_fences` succeeded.
                    unsafe { d.reset_fences(&[s3d.fence]) }
                },
            )?;

            Ok(Scene3dReceipt {
                draw_calls: prepared.len() as u32,
                triangles_submitted: total_triangles,
                resolved_atlas_id: target_atlas_id,
            })
        })();

        self.scene3d = Some(s3d);
        result
    }
}

/// Applies the shared [`super::DeviceLossGate`] to a `scene3d` fence wait/reset while preserving
/// the local `fence_timed_out` guard so timed-out command buffers and fences are never reused.
fn finalize_scene3d_fence_wait(
    device_loss: &super::DeviceLossGate,
    fence_timed_out: &mut bool,
    wait_result: ash::prelude::VkResult<()>,
    reset_fence: impl FnOnce() -> ash::prelude::VkResult<()>,
) -> Result<(), FfiError> {
    let wait_res = device_loss.check_fence_wait_call("vkWaitForFences(scene3d)", wait_result);
    let reset_res = if wait_res.is_ok() {
        device_loss.check_vk_result("vkResetFences(scene3d)", reset_fence())
    } else {
        // Mark `fence_timed_out` so no subsequent pass can reset the still-in-flight
        // command buffer / descriptor pool or reuse the active fence.
        *fence_timed_out = true;
        Ok(())
    };
    if reset_res.is_err() {
        *fence_timed_out = true;
    }
    wait_res?;
    reset_res?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene3d_fence_timeout_trips_device_loss_gate_and_skips_device_wait_idle() {
        let gate = super::super::DeviceLossGate::default();
        let mut fence_timed_out = false;
        let mut reset_calls = 0usize;

        let err = finalize_scene3d_fence_wait(
            &gate,
            &mut fence_timed_out,
            Err(vk::Result::TIMEOUT),
            || {
                reset_calls += 1;
                Ok(())
            },
        )
        .expect_err("scene3d fence timeout must fail with DeviceLost");

        assert_eq!(
            err,
            FfiError::Vulkan {
                call: "vkWaitForFences(scene3d)",
                result: super::super::VK_ERROR_DEVICE_LOST,
            }
        );
        assert!(super::super::is_fatal_vulkan_error(&err));
        assert_eq!(
            super::super::classify_vulkan_error(&err),
            crate::resilience::GpuErrorClass::DeviceLost
        );
        assert!(
            fence_timed_out,
            "local fence_timed_out guard must remain set"
        );
        assert_eq!(
            reset_calls, 0,
            "timed-out scene3d fence must never be reset"
        );
        assert!(
            gate.is_lost(),
            "scene3d fence timeout must latch shared DeviceLossGate"
        );

        let mut wait_idle_calls = 0usize;
        gate.wait_idle_for_teardown(
            || Ok(()),
            || {
                wait_idle_calls += 1;
                Ok(())
            },
        );
        assert_eq!(
            wait_idle_calls, 0,
            "teardown must skip unbounded device_wait_idle after scene3d fence timeout"
        );
    }

    #[test]
    fn scene3d_reset_device_lost_marks_fence_timed_out_and_latches_device_loss() {
        let gate = super::super::DeviceLossGate::default();
        let mut fence_timed_out = false;

        let err = finalize_scene3d_fence_wait(&gate, &mut fence_timed_out, Ok(()), || {
            Err(vk::Result::ERROR_DEVICE_LOST)
        })
        .expect_err("scene3d reset ERROR_DEVICE_LOST must fail");

        assert!(super::super::is_fatal_vulkan_error(&err));
        assert!(fence_timed_out);
        assert!(gate.is_lost());
    }
}
