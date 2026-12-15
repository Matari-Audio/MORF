//! Raw C-ABI Vulkan 1.1+ loader, offscreen device, and command executor (zero external
//! dependencies). [`VulkanDevice`] owns a host-coherent staging/SSBO buffer, atlas images,
//! an RGBA16F linear render target, cached `VkRenderPass`/`VkFramebuffer` objects, and the
//! instanced-quad pipeline (one descriptor set: primitive/style SSBO slices of the ring plus
//! the glyph-curve and colour-ramp data textures), and keeps up to [`FRAMES_IN_FLIGHT`] frames
//! in flight (one fence per slot; setup, resize and readback drain them). An optional post chain
//! (Dual-Kawase bloom + HDR present) writes an RGBA8 image or, with an attached [`NativeSurface`], a
//! `VK_KHR_swapchain` image that is presented without any CPU readback. The present pass redraws only
//! the part of its image that [`PresentAges`] reports stale.

use super::*;
use crate::atlas::{AtlasFormat, AtlasTextureId};
use crate::{AdapterFilter, AdapterInfo, DeviceType, HardwareSelection};

#[path = "vulkan_effects.rs"]
mod fx;
#[path = "vulkan_compute.rs"]
pub mod compute;
use core::ffi::{CStr, c_char, c_void};
use core::ptr::{self, null, null_mut};

pub type VkResult = i32;
pub type VkInstance = *mut c_void;
pub type VkPhysicalDevice = *mut c_void;
pub type VkDevice = *mut c_void;
pub type VkQueue = *mut c_void;
pub type VkCommandBuffer = *mut c_void;
/// Non-dispatchable handle (`VkBuffer`, `VkImage`, `VkPipeline`, ...).
pub type VkHandle = u64;
pub type VkBuffer = VkHandle;
pub type VkImage = VkHandle;
pub type VkPipeline = VkHandle;
pub type PFN_vkVoidFunction = Option<unsafe extern "system" fn()>;
pub type PFN_vkGetInstanceProcAddr = unsafe extern "system" fn(VkInstance, *const c_char) -> PFN_vkVoidFunction;
pub type PFN_vkCreateInstance = unsafe extern "system" fn(*const VkInstanceCreateInfo, P, *mut VkInstance) -> VkResult;
pub type PFN_vkDestroyInstance = unsafe extern "system" fn(VkInstance, P);
type P = *const c_void;

pub const VK_SUCCESS: VkResult = 0;
pub const VK_INCOMPLETE: VkResult = 5;
pub const VK_SUBOPTIMAL_KHR: VkResult = 1_000_001_003;
pub const VK_ERROR_OUT_OF_DATE_KHR: VkResult = -1_000_001_004;
pub const VK_ERROR_SURFACE_LOST_KHR: VkResult = -1_000_000_000;
pub const VK_ERROR_NATIVE_WINDOW_IN_USE_KHR: VkResult = -1_000_000_001;
pub const VK_ERROR_DEVICE_LOST: VkResult = -4;
pub const VK_API_VERSION_1_1: u32 = (1 << 22) | (1 << 12);
pub const VK_API_VERSION_1_3: u32 = (1 << 22) | (3 << 12);

/// Returns `true` when `result` is a recoverable WSI surface error rather than a lost logical device.
#[inline]
#[must_use]
pub const fn is_recoverable_surface_error(result: VkResult) -> bool {
    matches!(result, VK_ERROR_SURFACE_LOST_KHR | VK_ERROR_OUT_OF_DATE_KHR | VK_ERROR_NATIVE_WINDOW_IN_USE_KHR)
}

/// Returns `true` when `err` represents a fatal Vulkan device error that requires tearing down [`VulkanDevice`].
/// Recoverable WSI surface errors (`VK_ERROR_SURFACE_LOST_KHR`, `VK_ERROR_OUT_OF_DATE_KHR`) return `false`.
#[inline]
#[must_use]
pub const fn is_fatal_vulkan_error(err: &FfiError) -> bool {
    match *err {
        FfiError::Vulkan { result, .. } => !is_recoverable_surface_error(result),
        _ => false,
    }
}

/// Returns the `pWaitDstStageMask` used for the swapchain acquire semaphore in `vkQueueSubmit`.
/// Direct LDR frames present via `vkCmdCopyImage` (transfer stage), so `VK_PIPELINE_STAGE_TRANSFER_BIT`
/// must be included alongside `VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT` to prevent SyncVal hazards.
#[inline]
#[must_use]
pub const fn swapchain_wait_stage_mask(direct_copy: bool) -> u32 {
    if direct_copy { S_COLOR_OUT | S_TRANSFER } else { S_COLOR_OUT }
}
/// Linear-light render target format (`VK_FORMAT_R16G16B16A16_SFLOAT`).
pub const TARGET_FORMAT: u32 = 97;
/// IEEE half to `f32` (subnormals, infinities and NaN included).
fn f16_to_f32(h: u16) -> f32 {
    let (sign, exp, mant) = (u32::from(h >> 15) << 31, u32::from(h >> 10) & 0x1f, u32::from(h) & 0x3ff);
    match exp {
        0 => f32::from_bits(sign) + if sign == 0 { 1.0 } else { -1.0 } * mant as f32 * 2f32.powi(-24),
        31 => f32::from_bits(sign | 0x7f80_0000 | mant << 13),
        _ => f32::from_bits(sign | (exp + 112) << 23 | mant << 13),
    }
}

/// Frames a target keeps the HDR format after drawing HDR content, so content that flickers across the HDR
/// threshold does not switch targets (a full frame each way) every frame.
const HDR_HOLD: u64 = 30;
/// Offscreen present output format (`VK_FORMAT_R8G8B8A8_UNORM`, software sRGB OETF).
pub const OUTPUT_FORMAT: u32 = 37;
/// Bytes reserved after the ring region of the staging buffer for atlas rows and readback.
/// Default per-slot atlas staging capacity in bytes (one disjoint slice per [`FRAMES_IN_FLIGHT`] slot; grows
/// dynamically on demand when a frame uploads more bytes, e.g. a 4096×4096 RGBA8 image atlas).
pub const ATLAS_STAGING_BYTES: usize = 20 << 20;

/// Computes the exact 16-byte-aligned staging byte footprint required by `uploads` in one frame slot.
#[must_use]
pub fn atlas_uploads_bytes(uploads: &[AtlasUploadDesc<'_>]) -> usize {
    let mut cursor = 0usize;
    for up in uploads {
        cursor = cursor.next_multiple_of(16);
        let row_bytes = (up.rect.width as usize).saturating_mul(up.format.bytes_per_texel() as usize);
        let total = row_bytes.saturating_mul(up.rect.height as usize);
        cursor = cursor.saturating_add(total);
    }
    cursor
}
const FENCE_TIMEOUT_NS: u64 = 5_000_000_000;
/// Software Vulkan rasterizers (e.g. lavapipe) under SyncVal + GPU-AV run orders of magnitude slower than
/// hardware GPUs; give `DeviceType::Cpu` adapters a generous wait budget while keeping the 5s hardware guard.
const SOFTWARE_FENCE_TIMEOUT_NS: u64 = 60_000_000_000;
/// Frames the CPU may record while the GPU still runs earlier ones (each owns a command buffer, fence,
/// quad descriptor set, acquire semaphore and two timestamp queries).
pub const FRAMES_IN_FLIGHT: usize = 2;
const L_UNDEFINED: u32 = 0; const L_COLOR: u32 = 2; const L_SHADER_READ: u32 = 5; const L_TRANSFER_SRC: u32 = 6; const L_TRANSFER_DST: u32 = 7; const L_PRESENT: u32 = 1_000_001_002;
const A_SHADER_READ: u32 = 0x20; const A_COLOR_READ: u32 = 0x80; const A_COLOR_WRITE: u32 = 0x100; const A_TRANSFER_READ: u32 = 0x800; const A_TRANSFER_WRITE: u32 = 0x1000; const A_HOST_READ: u32 = 0x2000;
const S_TOP: u32 = 0x1; const S_VERTEX: u32 = 0x8; const S_FRAGMENT: u32 = 0x80; const S_COLOR_OUT: u32 = 0x400; const S_TRANSFER: u32 = 0x1000; const S_HOST: u32 = 0x4000; const S_BOTTOM: u32 = 0x2000;

/// All-zero constant used for `..Zero::ZERO` struct initialisation of C structs.
pub trait Zero { const ZERO: Self; }
macro_rules! zero_num { ($($t:ty),*) => { $(impl Zero for $t { const ZERO: Self = 0 as $t; })* } }
zero_num!(u8, i8, u32, i32, u64, usize, f32);
impl<T> Zero for *const T { const ZERO: Self = null(); }
impl<T> Zero for *mut T { const ZERO: Self = null_mut(); }
impl<T: Zero + Copy, const N: usize> Zero for [T; N] { const ZERO: Self = [T::ZERO; N]; }

macro_rules! vk_structs { ($($name:ident { $($f:ident: $t:ty),* $(,)? })*) => { $(
    #[repr(C)] #[derive(Debug, Clone, Copy)] pub struct $name { $(pub $f: $t),* }
    impl Zero for $name { const ZERO: Self = Self { $($f: <$t as Zero>::ZERO),* }; }
)* } }

vk_structs! {
    VkOffset2D { x: i32, y: i32 }
    VkExtent2D { width: u32, height: u32 }
    VkRect2D { offset: VkOffset2D, extent: VkExtent2D }
    VkClearAttachment { aspect_mask: u32, color_attachment: u32, clear_value: [f32; 4] }
    VkClearRect { rect: VkRect2D, base_array_layer: u32, layer_count: u32 }
    VkOffset3D { x: i32, y: i32, z: i32 }
    VkExtent3D { width: u32, height: u32, depth: u32 }
    VkViewport { x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32 }
    VkApplicationInfo { s_type: u32, p_next: P, p_application_name: *const c_char, application_version: u32, p_engine_name: *const c_char, engine_version: u32, api_version: u32 }
    VkInstanceCreateInfo { s_type: u32, p_next: P, flags: u32, p_application_info: *const VkApplicationInfo, enabled_layer_count: u32, pp_enabled_layer_names: *const *const c_char, enabled_extension_count: u32, pp_enabled_extension_names: *const *const c_char }
    VkPhysicalDeviceLimits {
        _pre_ssbo: [u32; 7],
        max_storage_buffer_range: u32,
        max_push_constants_size: u32,
        _pre_compute: [u8; 180],
        max_compute_shared_memory_size: u32,
        max_compute_work_group_count: [u32; 3],
        max_compute_work_group_invocations: u32,
        max_compute_work_group_size: [u32; 3],
        _pre_timestamp: [u8; 176],
        timestamp_period: f32,
        _post_timestamp: [u8; 76],
    }
    VkPhysicalDeviceSparseProperties { _fields: [u32; 5] }
    VkPhysicalDeviceProperties {
        api_version: u32,
        driver_version: u32,
        vendor_id: u32,
        device_id: u32,
        device_type: u32,
        device_name: [c_char; 256],
        pipeline_cache_uuid: [u8; 16],
        _pad_limits: u32,
        limits: VkPhysicalDeviceLimits,
        sparse_properties: VkPhysicalDeviceSparseProperties,
        _pad_end: u32,
    }
    VkFormatProperties { linear_tiling_features: u32, optimal_tiling_features: u32, buffer_features: u32 }
    VkMemoryType { property_flags: u32, heap_index: u32 }
    VkMemoryHeap { size: u64, flags: u32 }
    VkPhysicalDeviceMemoryProperties { memory_type_count: u32, memory_types: [VkMemoryType; 32], memory_heap_count: u32, memory_heaps: [VkMemoryHeap; 16] }
    VkQueueFamilyProperties { queue_flags: u32, queue_count: u32, timestamp_valid_bits: u32, min_image_transfer_granularity: VkExtent3D }
    VkDeviceQueueCreateInfo { s_type: u32, p_next: P, flags: u32, queue_family_index: u32, queue_count: u32, p_queue_priorities: *const f32 }
    VkDeviceCreateInfo { s_type: u32, p_next: P, flags: u32, queue_create_info_count: u32, p_queue_create_infos: *const VkDeviceQueueCreateInfo, enabled_layer_count: u32, pp_enabled_layer_names: *const *const c_char, enabled_extension_count: u32, pp_enabled_extension_names: *const *const c_char, p_enabled_features: P }
    VkPhysicalDeviceDynamicRenderingFeatures { s_type: u32, p_next: P, dynamic_rendering: u32 }
    VkShaderModuleCreateInfo { s_type: u32, p_next: P, flags: u32, code_size: usize, p_code: *const u32 }
    VkBufferCreateInfo { s_type: u32, p_next: P, flags: u32, size: u64, usage: u32, sharing_mode: u32, queue_family_index_count: u32, p_queue_family_indices: *const u32 }
    VkMemoryRequirements { size: u64, alignment: u64, memory_type_bits: u32 }
    VkMemoryAllocateInfo { s_type: u32, p_next: P, allocation_size: u64, memory_type_index: u32 }
    VkImageCreateInfo { s_type: u32, p_next: P, flags: u32, image_type: u32, format: u32, extent: VkExtent3D, mip_levels: u32, array_layers: u32, samples: u32, tiling: u32, usage: u32, sharing_mode: u32, queue_family_index_count: u32, p_queue_family_indices: *const u32, initial_layout: u32 }
    VkImageSubresourceRange { aspect_mask: u32, base_mip_level: u32, level_count: u32, base_array_layer: u32, layer_count: u32 }
    VkImageSubresourceLayers { aspect_mask: u32, mip_level: u32, base_array_layer: u32, layer_count: u32 }
    VkImageViewCreateInfo { s_type: u32, p_next: P, flags: u32, image: VkHandle, view_type: u32, format: u32, components: [u32; 4], subresource_range: VkImageSubresourceRange }
    VkCommandPoolCreateInfo { s_type: u32, p_next: P, flags: u32, queue_family_index: u32 }
    VkCommandBufferAllocateInfo { s_type: u32, p_next: P, command_pool: VkHandle, level: u32, command_buffer_count: u32 }
    VkCommandBufferBeginInfo { s_type: u32, p_next: P, flags: u32, p_inheritance_info: P }
    VkFenceCreateInfo { s_type: u32, p_next: P, flags: u32 }
    VkQueryPoolCreateInfo { s_type: u32, p_next: P, flags: u32, query_type: u32, query_count: u32, pipeline_statistics: u32 }
    VkSubmitInfo { s_type: u32, p_next: P, wait_semaphore_count: u32, p_wait_semaphores: *const VkHandle, p_wait_dst_stage_mask: *const u32, command_buffer_count: u32, p_command_buffers: *const VkCommandBuffer, signal_semaphore_count: u32, p_signal_semaphores: *const VkHandle }
    VkMemoryBarrier { s_type: u32, p_next: P, src_access_mask: u32, dst_access_mask: u32 }
    VkImageMemoryBarrier { s_type: u32, p_next: P, src_access_mask: u32, dst_access_mask: u32, old_layout: u32, new_layout: u32, src_queue_family_index: u32, dst_queue_family_index: u32, image: VkHandle, subresource_range: VkImageSubresourceRange }
    VkSpecializationMapEntry { constant_id: u32, offset: u32, size: usize }
    VkSpecializationInfo { map_entry_count: u32, p_map_entries: *const VkSpecializationMapEntry, data_size: usize, p_data: P }
    VkImageCopy { src_subresource: VkImageSubresourceLayers, src_offset: VkOffset3D, dst_subresource: VkImageSubresourceLayers, dst_offset: VkOffset3D, extent: VkExtent3D }
    VkBufferCopy { src_offset: u64, dst_offset: u64, size: u64 }
    VkBufferImageCopy { buffer_offset: u64, buffer_row_length: u32, buffer_image_height: u32, image_subresource: VkImageSubresourceLayers, image_offset: VkOffset3D, image_extent: VkExtent3D }
    // Legacy ABI/mock-table compatibility structs (unused by Vulkan 1.1 `VkRenderPass` runtime).
    VkRenderingAttachmentInfo { s_type: u32, p_next: P, image_view: VkHandle, image_layout: u32, resolve_mode: u32, resolve_image_view: VkHandle, resolve_image_layout: u32, load_op: u32, store_op: u32, clear_value: [f32; 4] }
    VkRenderingInfo { s_type: u32, p_next: P, flags: u32, render_area: VkRect2D, layer_count: u32, view_mask: u32, color_attachment_count: u32, p_color_attachments: *const VkRenderingAttachmentInfo, p_depth_attachment: P, p_stencil_attachment: P }
    VkAttachmentDescription { flags: u32, format: u32, samples: u32, load_op: u32, store_op: u32, stencil_load_op: u32, stencil_store_op: u32, initial_layout: u32, final_layout: u32 }
    VkAttachmentReference { attachment: u32, layout: u32 }
    VkSubpassDescription { flags: u32, pipeline_bind_point: u32, input_attachment_count: u32, p_input_attachments: *const VkAttachmentReference, color_attachment_count: u32, p_color_attachments: *const VkAttachmentReference, p_resolve_attachments: *const VkAttachmentReference, p_depth_stencil_attachment: *const VkAttachmentReference, preserve_attachment_count: u32, p_preserve_attachments: *const u32 }
    VkSubpassDependency { src_subpass: u32, dst_subpass: u32, src_stage_mask: u32, dst_stage_mask: u32, src_access_mask: u32, dst_access_mask: u32, dependency_flags: u32 }
    VkRenderPassCreateInfo { s_type: u32, p_next: P, flags: u32, attachment_count: u32, p_attachments: *const VkAttachmentDescription, subpass_count: u32, p_subpasses: *const VkSubpassDescription, dependency_count: u32, p_dependencies: *const VkSubpassDependency }
    VkFramebufferCreateInfo { s_type: u32, p_next: P, flags: u32, render_pass: VkHandle, attachment_count: u32, p_attachments: *const VkHandle, width: u32, height: u32, layers: u32 }
    VkRenderPassBeginInfo { s_type: u32, p_next: P, render_pass: VkHandle, framebuffer: VkHandle, render_area: VkRect2D, clear_value_count: u32, p_clear_values: P }
    VkPipelineShaderStageCreateInfo { s_type: u32, p_next: P, flags: u32, stage: u32, module: VkHandle, p_name: *const c_char, p_specialization_info: P }
    VkPipelineCacheCreateInfo { s_type: u32, p_next: P, flags: u32, initial_data_size: usize, p_initial_data: P }
    VkPipelineVertexInputStateCreateInfo { s_type: u32, p_next: P, flags: u32, vertex_binding_description_count: u32, p_vertex_binding_descriptions: P, vertex_attribute_description_count: u32, p_vertex_attribute_descriptions: P }
    VkPipelineInputAssemblyStateCreateInfo { s_type: u32, p_next: P, flags: u32, topology: u32, primitive_restart_enable: u32 }
    VkPipelineViewportStateCreateInfo { s_type: u32, p_next: P, flags: u32, viewport_count: u32, p_viewports: P, scissor_count: u32, p_scissors: P }
    VkPipelineRasterizationStateCreateInfo { s_type: u32, p_next: P, flags: u32, depth_clamp_enable: u32, rasterizer_discard_enable: u32, polygon_mode: u32, cull_mode: u32, front_face: u32, depth_bias_enable: u32, depth_bias_constant_factor: f32, depth_bias_clamp: f32, depth_bias_slope_factor: f32, line_width: f32 }
    VkPipelineMultisampleStateCreateInfo { s_type: u32, p_next: P, flags: u32, rasterization_samples: u32, sample_shading_enable: u32, min_sample_shading: f32, p_sample_mask: P, alpha_to_coverage_enable: u32, alpha_to_one_enable: u32 }
    VkPipelineColorBlendAttachmentState { blend_enable: u32, src_color_blend_factor: u32, dst_color_blend_factor: u32, color_blend_op: u32, src_alpha_blend_factor: u32, dst_alpha_blend_factor: u32, alpha_blend_op: u32, color_write_mask: u32 }
    VkPipelineColorBlendStateCreateInfo { s_type: u32, p_next: P, flags: u32, logic_op_enable: u32, logic_op: u32, attachment_count: u32, p_attachments: *const VkPipelineColorBlendAttachmentState, blend_constants: [f32; 4] }
    VkPipelineDynamicStateCreateInfo { s_type: u32, p_next: P, flags: u32, dynamic_state_count: u32, p_dynamic_states: *const u32 }
    VkPipelineLayoutCreateInfo { s_type: u32, p_next: P, flags: u32, set_layout_count: u32, p_set_layouts: P, push_constant_range_count: u32, p_push_constant_ranges: P }
    VkPushConstantRange { stage_flags: u32, offset: u32, size: u32 }
    VkSamplerCreateInfo { s_type: u32, p_next: P, flags: u32, mag_filter: u32, min_filter: u32, mipmap_mode: u32, address_modes: [u32; 3], mip_lod_bias: f32, anisotropy_enable: u32, max_anisotropy: f32, compare_enable: u32, compare_op: u32, min_lod: f32, max_lod: f32, border_color: u32, unnormalized_coordinates: u32 }
    VkDescriptorSetLayoutBinding { binding: u32, descriptor_type: u32, descriptor_count: u32, stage_flags: u32, p_immutable_samplers: P }
    VkDescriptorSetLayoutCreateInfo { s_type: u32, p_next: P, flags: u32, binding_count: u32, p_bindings: *const VkDescriptorSetLayoutBinding }
    VkDescriptorPoolSize { descriptor_type: u32, descriptor_count: u32 }
    VkDescriptorPoolCreateInfo { s_type: u32, p_next: P, flags: u32, max_sets: u32, pool_size_count: u32, p_pool_sizes: *const VkDescriptorPoolSize }
    VkDescriptorSetAllocateInfo { s_type: u32, p_next: P, descriptor_pool: VkHandle, descriptor_set_count: u32, p_set_layouts: *const VkHandle }
    VkDescriptorBufferInfo { buffer: VkHandle, offset: u64, range: u64 }
    VkDescriptorImageInfo { sampler: VkHandle, image_view: VkHandle, image_layout: u32 }
    VkWriteDescriptorSet { s_type: u32, p_next: P, dst_set: VkHandle, dst_binding: u32, dst_array_element: u32, descriptor_count: u32, descriptor_type: u32, p_image_info: *const VkDescriptorImageInfo, p_buffer_info: *const VkDescriptorBufferInfo, p_texel_buffer_view: P }
    VkExtensionProperties { extension_name: [c_char; 256], spec_version: u32 }
    VkSurfaceCapabilitiesKHR { min_image_count: u32, max_image_count: u32, current_extent: VkExtent2D, min_image_extent: VkExtent2D, max_image_extent: VkExtent2D, max_image_array_layers: u32, supported_transforms: u32, current_transform: u32, supported_composite_alpha: u32, supported_usage_flags: u32 }
    VkSurfaceFormatKHR { format: u32, color_space: u32 }
    VkXlibSurfaceCreateInfoKHR { s_type: u32, p_next: P, flags: u32, dpy: *mut c_void, window: u64 }
    VkXcbSurfaceCreateInfoKHR { s_type: u32, p_next: P, flags: u32, connection: *mut c_void, window: u32 }
    VkWaylandSurfaceCreateInfoKHR { s_type: u32, p_next: P, flags: u32, display: *mut c_void, surface: *mut c_void }
    VkSwapchainCreateInfoKHR { s_type: u32, p_next: P, flags: u32, surface: VkHandle, min_image_count: u32, image_format: u32, image_color_space: u32, image_extent: VkExtent2D, image_array_layers: u32, image_usage: u32, image_sharing_mode: u32, queue_family_index_count: u32, p_queue_family_indices: *const u32, pre_transform: u32, composite_alpha: u32, present_mode: u32, clipped: u32, old_swapchain: VkHandle }
    VkPresentInfoKHR { s_type: u32, p_next: P, wait_semaphore_count: u32, p_wait_semaphores: *const VkHandle, swapchain_count: u32, p_swapchains: *const VkHandle, p_image_indices: *const u32, p_results: *mut VkResult }
    VkGraphicsPipelineCreateInfo { s_type: u32, p_next: P, flags: u32, stage_count: u32, p_stages: *const VkPipelineShaderStageCreateInfo, p_vertex_input_state: *const VkPipelineVertexInputStateCreateInfo, p_input_assembly_state: *const VkPipelineInputAssemblyStateCreateInfo, p_tessellation_state: P, p_viewport_state: *const VkPipelineViewportStateCreateInfo, p_rasterization_state: *const VkPipelineRasterizationStateCreateInfo, p_multisample_state: *const VkPipelineMultisampleStateCreateInfo, p_depth_stencil_state: P, p_color_blend_state: *const VkPipelineColorBlendStateCreateInfo, p_dynamic_state: *const VkPipelineDynamicStateCreateInfo, layout: VkHandle, render_pass: VkHandle, subpass: u32, base_pipeline_handle: VkHandle, base_pipeline_index: i32 }
    VkComputePipelineCreateInfo { s_type: u32, p_next: P, flags: u32, stage: VkPipelineShaderStageCreateInfo, layout: VkHandle, base_pipeline_handle: VkHandle, base_pipeline_index: i32 }
}

const COLOR_RANGE: VkImageSubresourceRange = VkImageSubresourceRange { aspect_mask: 1, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 };
const COLOR_LAYERS: VkImageSubresourceLayers = VkImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 };

macro_rules! vk_fns { ($table:ident { $($f:ident = $sym:literal ($($a:ty),*) $(-> $r:ty)?;)* }) => {
    #[derive(Debug, Clone, Copy)] pub struct $table { $(pub $f: unsafe extern "system" fn($($a),*) $(-> $r)?),* }
    impl $table {
        /// Resolves every entry point through `get`; `None` when any is missing.
        /// # Safety
        /// `get` must return `None` or the address of the named Vulkan command.
        pub unsafe fn load(mut get: impl FnMut(&CStr) -> PFN_vkVoidFunction) -> Option<Self> {
            Some(Self { $($f: {
                let f = get($sym)?;
                // SAFETY: per the contract `f` is the named command, whose C signature is spelled out in this table.
                unsafe { core::mem::transmute::<unsafe extern "system" fn(), unsafe extern "system" fn($($a),*) $(-> $r)?>(f) }
            }),* })
        }
    }
} }

vk_fns!(VkInstanceFns {
    enumerate_physical_devices = c"vkEnumeratePhysicalDevices" (VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
    get_properties = c"vkGetPhysicalDeviceProperties" (VkPhysicalDevice, *mut VkPhysicalDeviceProperties);
    get_format_properties = c"vkGetPhysicalDeviceFormatProperties" (VkPhysicalDevice, u32, *mut VkFormatProperties);
    get_memory_properties = c"vkGetPhysicalDeviceMemoryProperties" (VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties);
    get_queue_families = c"vkGetPhysicalDeviceQueueFamilyProperties" (VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties);
    create_device = c"vkCreateDevice" (VkPhysicalDevice, *const VkDeviceCreateInfo, P, *mut VkDevice) -> VkResult;
    destroy_device = c"vkDestroyDevice" (VkDevice, P);
    get_device_proc_addr = c"vkGetDeviceProcAddr" (VkDevice, *const c_char) -> PFN_vkVoidFunction;
    enumerate_device_extensions = c"vkEnumerateDeviceExtensionProperties" (VkPhysicalDevice, *const c_char, *mut u32, *mut VkExtensionProperties) -> VkResult;
});

vk_fns!(VkSurfaceFns {
    destroy_surface = c"vkDestroySurfaceKHR" (VkInstance, VkHandle, P);
    surface_support = c"vkGetPhysicalDeviceSurfaceSupportKHR" (VkPhysicalDevice, u32, VkHandle, *mut u32) -> VkResult;
    surface_caps = c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR" (VkPhysicalDevice, VkHandle, *mut VkSurfaceCapabilitiesKHR) -> VkResult;
    surface_formats = c"vkGetPhysicalDeviceSurfaceFormatsKHR" (VkPhysicalDevice, VkHandle, *mut u32, *mut VkSurfaceFormatKHR) -> VkResult;
    present_modes = c"vkGetPhysicalDeviceSurfacePresentModesKHR" (VkPhysicalDevice, VkHandle, *mut u32, *mut u32) -> VkResult;
});
vk_fns!(VkXlibFns { create = c"vkCreateXlibSurfaceKHR" (VkInstance, *const VkXlibSurfaceCreateInfoKHR, P, *mut VkHandle) -> VkResult; });
vk_fns!(VkXcbFns { create = c"vkCreateXcbSurfaceKHR" (VkInstance, *const VkXcbSurfaceCreateInfoKHR, P, *mut VkHandle) -> VkResult; });
vk_fns!(VkWaylandFns { create = c"vkCreateWaylandSurfaceKHR" (VkInstance, *const VkWaylandSurfaceCreateInfoKHR, P, *mut VkHandle) -> VkResult; });

vk_fns!(VkSwapchainFns {
    create_swapchain = c"vkCreateSwapchainKHR" (VkDevice, *const VkSwapchainCreateInfoKHR, P, *mut VkHandle) -> VkResult;
    destroy_swapchain = c"vkDestroySwapchainKHR" (VkDevice, VkHandle, P);
    swapchain_images = c"vkGetSwapchainImagesKHR" (VkDevice, VkHandle, *mut u32, *mut VkImage) -> VkResult;
    acquire_image = c"vkAcquireNextImageKHR" (VkDevice, VkHandle, u64, VkHandle, VkHandle, *mut u32) -> VkResult;
    queue_present = c"vkQueuePresentKHR" (VkQueue, *const VkPresentInfoKHR) -> VkResult;
    create_semaphore = c"vkCreateSemaphore" (VkDevice, *const VkFenceCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_semaphore = c"vkDestroySemaphore" (VkDevice, VkHandle, P);
});

vk_fns!(VkDeviceFns {
    device_wait_idle = c"vkDeviceWaitIdle" (VkDevice) -> VkResult;
    get_device_queue = c"vkGetDeviceQueue" (VkDevice, u32, u32, *mut VkQueue);
    create_buffer = c"vkCreateBuffer" (VkDevice, *const VkBufferCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_buffer = c"vkDestroyBuffer" (VkDevice, VkHandle, P);
    create_image = c"vkCreateImage" (VkDevice, *const VkImageCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_image = c"vkDestroyImage" (VkDevice, VkHandle, P);
    create_image_view = c"vkCreateImageView" (VkDevice, *const VkImageViewCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_image_view = c"vkDestroyImageView" (VkDevice, VkHandle, P);
    buffer_requirements = c"vkGetBufferMemoryRequirements" (VkDevice, VkHandle, *mut VkMemoryRequirements);
    image_requirements = c"vkGetImageMemoryRequirements" (VkDevice, VkHandle, *mut VkMemoryRequirements);
    allocate_memory = c"vkAllocateMemory" (VkDevice, *const VkMemoryAllocateInfo, P, *mut VkHandle) -> VkResult;
    free_memory = c"vkFreeMemory" (VkDevice, VkHandle, P);
    bind_buffer_memory = c"vkBindBufferMemory" (VkDevice, VkHandle, VkHandle, u64) -> VkResult;
    bind_image_memory = c"vkBindImageMemory" (VkDevice, VkHandle, VkHandle, u64) -> VkResult;
    map_memory = c"vkMapMemory" (VkDevice, VkHandle, u64, u64, u32, *mut *mut c_void) -> VkResult;
    create_shader_module = c"vkCreateShaderModule" (VkDevice, *const VkShaderModuleCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_shader_module = c"vkDestroyShaderModule" (VkDevice, VkHandle, P);
    create_pipeline_layout = c"vkCreatePipelineLayout" (VkDevice, *const VkPipelineLayoutCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_pipeline_layout = c"vkDestroyPipelineLayout" (VkDevice, VkHandle, P);
    create_pipeline_cache = c"vkCreatePipelineCache" (VkDevice, *const VkPipelineCacheCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_pipeline_cache = c"vkDestroyPipelineCache" (VkDevice, VkHandle, P);
    get_pipeline_cache_data = c"vkGetPipelineCacheData" (VkDevice, VkHandle, *mut usize, *mut u8) -> VkResult;
    create_graphics_pipelines = c"vkCreateGraphicsPipelines" (VkDevice, VkHandle, u32, *const VkGraphicsPipelineCreateInfo, P, *mut VkHandle) -> VkResult;
    create_compute_pipelines = c"vkCreateComputePipelines" (VkDevice, VkHandle, u32, *const VkComputePipelineCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_pipeline = c"vkDestroyPipeline" (VkDevice, VkHandle, P);
    create_render_pass = c"vkCreateRenderPass" (VkDevice, *const VkRenderPassCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_render_pass = c"vkDestroyRenderPass" (VkDevice, VkHandle, P);
    create_framebuffer = c"vkCreateFramebuffer" (VkDevice, *const VkFramebufferCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_framebuffer = c"vkDestroyFramebuffer" (VkDevice, VkHandle, P);
    cmd_begin_render_pass = c"vkCmdBeginRenderPass" (VkCommandBuffer, *const VkRenderPassBeginInfo, u32);
    cmd_end_render_pass = c"vkCmdEndRenderPass" (VkCommandBuffer);
    create_command_pool = c"vkCreateCommandPool" (VkDevice, *const VkCommandPoolCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_command_pool = c"vkDestroyCommandPool" (VkDevice, VkHandle, P);
    allocate_command_buffers = c"vkAllocateCommandBuffers" (VkDevice, *const VkCommandBufferAllocateInfo, *mut VkCommandBuffer) -> VkResult;
    reset_command_buffer = c"vkResetCommandBuffer" (VkCommandBuffer, u32) -> VkResult;
    begin_command_buffer = c"vkBeginCommandBuffer" (VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult;
    end_command_buffer = c"vkEndCommandBuffer" (VkCommandBuffer) -> VkResult;
    create_fence = c"vkCreateFence" (VkDevice, *const VkFenceCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_fence = c"vkDestroyFence" (VkDevice, VkHandle, P);
    reset_fences = c"vkResetFences" (VkDevice, u32, *const VkHandle) -> VkResult;
    wait_for_fences = c"vkWaitForFences" (VkDevice, u32, *const VkHandle, u32, u64) -> VkResult;
    queue_submit = c"vkQueueSubmit" (VkQueue, u32, *const VkSubmitInfo, VkHandle) -> VkResult;
    create_query_pool = c"vkCreateQueryPool" (VkDevice, *const VkQueryPoolCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_query_pool = c"vkDestroyQueryPool" (VkDevice, VkHandle, P);
    get_query_results = c"vkGetQueryPoolResults" (VkDevice, VkHandle, u32, u32, usize, *mut c_void, u64, u32) -> VkResult;
    cmd_reset_query_pool = c"vkCmdResetQueryPool" (VkCommandBuffer, VkHandle, u32, u32);
    cmd_write_timestamp = c"vkCmdWriteTimestamp" (VkCommandBuffer, u32, VkHandle, u32);
    cmd_clear_color_image = c"vkCmdClearColorImage" (VkCommandBuffer, VkHandle, u32, *const [f32; 4], u32, *const VkImageSubresourceRange);
    cmd_copy_image_to_buffer = c"vkCmdCopyImageToBuffer" (VkCommandBuffer, VkHandle, u32, VkHandle, u32, *const VkBufferImageCopy);
    cmd_copy_image = c"vkCmdCopyImage" (VkCommandBuffer, VkHandle, u32, VkHandle, u32, u32, *const VkImageCopy);
    cmd_dispatch = c"vkCmdDispatch" (VkCommandBuffer, u32, u32, u32);
    create_sampler = c"vkCreateSampler" (VkDevice, *const VkSamplerCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_sampler = c"vkDestroySampler" (VkDevice, VkHandle, P);
    create_set_layout = c"vkCreateDescriptorSetLayout" (VkDevice, *const VkDescriptorSetLayoutCreateInfo, P, *mut VkHandle) -> VkResult;
    destroy_set_layout = c"vkDestroyDescriptorSetLayout" (VkDevice, VkHandle, P);
    create_descriptor_pool = c"vkCreateDescriptorPool" (VkDevice, *const VkDescriptorPoolCreateInfo, P, *mut VkHandle) -> VkResult;
    reset_descriptor_pool = c"vkResetDescriptorPool" (VkDevice, VkHandle, u32) -> VkResult;
    destroy_descriptor_pool = c"vkDestroyDescriptorPool" (VkDevice, VkHandle, P);
    allocate_descriptor_sets = c"vkAllocateDescriptorSets" (VkDevice, *const VkDescriptorSetAllocateInfo, *mut VkHandle) -> VkResult;
    update_descriptor_sets = c"vkUpdateDescriptorSets" (VkDevice, u32, *const VkWriteDescriptorSet, u32, P);
});

vk_fns!(VkCmdFns {
    cmd_bind_pipeline = c"vkCmdBindPipeline" (VkCommandBuffer, u32, VkPipeline);
    cmd_set_viewport = c"vkCmdSetViewport" (VkCommandBuffer, u32, u32, *const VkViewport);
    cmd_set_scissor = c"vkCmdSetScissor" (VkCommandBuffer, u32, u32, *const VkRect2D);
    cmd_draw = c"vkCmdDraw" (VkCommandBuffer, u32, u32, u32, u32);
    cmd_begin_rendering = c"vkCmdBeginRendering" (VkCommandBuffer, *const VkRenderingInfo);
    cmd_end_rendering = c"vkCmdEndRendering" (VkCommandBuffer);
    cmd_clear_attachments = c"vkCmdClearAttachments" (VkCommandBuffer, u32, *const VkClearAttachment, u32, *const VkClearRect);
    cmd_pipeline_barrier = c"vkCmdPipelineBarrier" (VkCommandBuffer, u32, u32, u32, u32, *const VkMemoryBarrier, u32, P, u32, *const VkImageMemoryBarrier);
    cmd_copy_buffer = c"vkCmdCopyBuffer" (VkCommandBuffer, VkBuffer, VkBuffer, u32, *const VkBufferCopy);
    cmd_copy_buffer_to_image = c"vkCmdCopyBufferToImage" (VkCommandBuffer, VkBuffer, VkImage, u32, u32, *const VkBufferImageCopy);
    cmd_bind_descriptor_sets = c"vkCmdBindDescriptorSets" (VkCommandBuffer, u32, VkHandle, u32, u32, *const VkHandle, u32, *const u32);
    cmd_push_constants = c"vkCmdPushConstants" (VkCommandBuffer, VkHandle, u32, u32, u32, P);
});

unsafe extern "system" fn stub_begin_rendering(_: VkCommandBuffer, _: *const VkRenderingInfo) {}
unsafe extern "system" fn stub_end_rendering(_: VkCommandBuffer) {}

impl VkCmdFns {
    /// Loads every Vulkan 1.0/1.1 core command entry point without requiring Vulkan 1.3
    /// `vkCmdBeginRendering`/`vkCmdEndRendering` (live [`VulkanDevice`] uses `vkCmdBeginRenderPass`).
    ///
    /// # Safety
    /// `get` must return `None` or the address of the named Vulkan command.
    pub unsafe fn load_v11(mut get: impl FnMut(&CStr) -> PFN_vkVoidFunction) -> Option<Self> {
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let f = get($name)?;
                // SAFETY: per the contract `f` is the named Vulkan 1.0/1.1 command with C signature `$ty`.
                unsafe { core::mem::transmute::<unsafe extern "system" fn(), $ty>(f) }
            }};
        }
        Some(Self {
            cmd_bind_pipeline: sym!(c"vkCmdBindPipeline", unsafe extern "system" fn(VkCommandBuffer, u32, VkPipeline)),
            cmd_set_viewport: sym!(c"vkCmdSetViewport", unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const VkViewport)),
            cmd_set_scissor: sym!(c"vkCmdSetScissor", unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const VkRect2D)),
            cmd_draw: sym!(c"vkCmdDraw", unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32, u32)),
            cmd_begin_rendering: stub_begin_rendering,
            cmd_end_rendering: stub_end_rendering,
            cmd_clear_attachments: sym!(c"vkCmdClearAttachments", unsafe extern "system" fn(VkCommandBuffer, u32, *const VkClearAttachment, u32, *const VkClearRect)),
            cmd_pipeline_barrier: sym!(c"vkCmdPipelineBarrier", unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32, u32, *const VkMemoryBarrier, u32, P, u32, *const VkImageMemoryBarrier)),
            cmd_copy_buffer: sym!(c"vkCmdCopyBuffer", unsafe extern "system" fn(VkCommandBuffer, VkBuffer, VkBuffer, u32, *const VkBufferCopy)),
            cmd_copy_buffer_to_image: sym!(c"vkCmdCopyBufferToImage", unsafe extern "system" fn(VkCommandBuffer, VkBuffer, VkImage, u32, u32, *const VkBufferImageCopy)),
            cmd_bind_descriptor_sets: sym!(c"vkCmdBindDescriptorSets", unsafe extern "system" fn(VkCommandBuffer, u32, VkHandle, u32, u32, *const VkHandle, u32, *const u32)),
            cmd_push_constants: sym!(c"vkCmdPushConstants", unsafe extern "system" fn(VkCommandBuffer, VkHandle, u32, u32, u32, P)),
        })
    }
}

#[inline] fn vk(call: &'static str, result: VkResult) -> Result<(), FfiError> { if result == VK_SUCCESS { Ok(()) } else { Err(FfiError::Vulkan { call, result }) } }

const _: () = {
    assert!(core::mem::size_of::<VkClearAttachment>() == 24);
    assert!(core::mem::size_of::<VkClearRect>() == 24);
    assert!(core::mem::size_of::<VkAttachmentDescription>() == 36);
    assert!(core::mem::size_of::<VkAttachmentReference>() == 8);
    assert!(core::mem::size_of::<VkSubpassDescription>() == 72);
    assert!(core::mem::size_of::<VkSubpassDependency>() == 28);
    assert!(core::mem::size_of::<VkRenderPassCreateInfo>() == 64);
    assert!(core::mem::size_of::<VkFramebufferCreateInfo>() == 64);
    assert!(core::mem::size_of::<VkRenderPassBeginInfo>() == 64);
    assert!(core::mem::size_of::<VkXcbSurfaceCreateInfoKHR>() == 40);
    assert!(core::mem::size_of::<VkPhysicalDeviceLimits>() == 504);
    assert!(core::mem::size_of::<VkPhysicalDeviceProperties>() == 824);
    assert!(core::mem::offset_of!(VkPhysicalDeviceProperties, pipeline_cache_uuid) == 276);
    assert!(core::mem::offset_of!(VkPhysicalDeviceProperties, limits) == 296);
    assert!(core::mem::offset_of!(VkPhysicalDeviceLimits, max_storage_buffer_range) == 28);
    assert!(core::mem::offset_of!(VkPhysicalDeviceLimits, max_push_constants_size) == 32);
    assert!(core::mem::offset_of!(VkPhysicalDeviceLimits, max_compute_shared_memory_size) == 216);
    assert!(core::mem::offset_of!(VkPhysicalDeviceLimits, max_compute_work_group_size) == 236);
    assert!(core::mem::offset_of!(VkPhysicalDeviceLimits, timestamp_period) == 424);
};

/// `VkPhysicalDeviceLimits::timestampPeriod` (ns per tick).
fn timestamp_period(props: &VkPhysicalDeviceProperties) -> f32 {
    props.limits.timestamp_period.max(0.0)
}

static CACHE_DIR_OVERRIDE: std::sync::Mutex<Option<Option<std::path::PathBuf>>> = std::sync::Mutex::new(None);
static CACHE_TMP_SEQ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static NEXT_THREAD_TAG: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

thread_local! {
    static THREAD_TAG: u64 = NEXT_THREAD_TAG.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

/// Generates a process-, thread-, and sequence-unique sibling temp file path `<name>.tmp.<pid>.<tid>.<seq>`
/// so concurrent plugin instances saving `VkPipelineCache` in one host process never race on atomic rename.
#[must_use]
pub fn unique_cache_tmp_path(path: &std::path::Path) -> std::path::PathBuf {
    let pid = std::process::id();
    let tid = THREAD_TAG.with(|&id| id);
    let seq = CACHE_TMP_SEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().map(std::ffi::OsString::from).unwrap_or_else(|| std::ffi::OsString::from("vk-pso"));
    name.push(format!(".tmp.{pid}.{tid}.{seq}"));
    path.with_file_name(name)
}

/// Overrides the on-disk directory used for `VkPipelineCache` persistence without mutating process env vars.
/// `Some(Some(dir))` uses `dir`, `Some(None)` disables disk persistence, and `None` restores default lookup.
pub fn set_pipeline_cache_dir(dir: Option<Option<std::path::PathBuf>>) {
    if let Ok(mut slot) = CACHE_DIR_OVERRIDE.lock() { *slot = dir; }
}

/// On-disk `VkPipelineCache` path keyed by `(vendor_id, device_id, driver_version, pipelineCacheUUID)`.
/// `MORF_PIPELINE_CACHE_DIR=""` disables disk persistence; setting it overrides the cache directory.
fn pipeline_cache_path(props: &VkPhysicalDeviceProperties) -> Option<std::path::PathBuf> {
    let dir = if let Ok(slot) = CACHE_DIR_OVERRIDE.lock() && let Some(over) = slot.as_ref() {
        over.clone()?
    } else {
        match std::env::var_os("MORF_PIPELINE_CACHE_DIR") {
            Some(v) if v.is_empty() => return None,
            Some(v) => std::path::PathBuf::from(v),
            None => std::env::var_os("XDG_CACHE_HOME")
                .filter(|v| !v.is_empty())
                .map(|v| std::path::PathBuf::from(v).join("morf"))
                .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|v| std::path::PathBuf::from(v).join(".cache").join("morf")))
                .unwrap_or_else(|| std::env::temp_dir().join("morf-vk-cache")),
        }
    };
    let uuid = &props.pipeline_cache_uuid;
    let mut hex = String::with_capacity(32);
    for &b in uuid {
        use core::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Some(dir.join(format!("vk-pso-{:04x}-{:04x}-{:08x}-{hex}.bin", props.vendor_id, props.device_id, props.driver_version)))
}

/// Two-call `count, then fill` enumeration; empty on failure.
fn query_vec<T: Zero + Clone>(mut query: impl FnMut(*mut u32, *mut T) -> VkResult) -> Vec<T> {
    let mut n = 0u32;
    if query(&mut n, null_mut()) != VK_SUCCESS { return Vec::new(); }
    let mut v = vec![T::ZERO; n as usize];
    let r = query(&mut n, v.as_mut_ptr());
    if r != VK_SUCCESS && r != VK_INCOMPLETE { return Vec::new(); }
    v.truncate(n as usize);
    v
}

fn extension_names(props: &[VkExtensionProperties]) -> Vec<Vec<u8>> {
    props.iter().map(|p| p.extension_name.iter().map(|&c| c as u8).take_while(|&b| b != 0).collect()).collect()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
unsafe extern "C" { fn dlopen(filename: *const c_char, flags: core::ffi::c_int) -> *mut c_void; fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void; fn dlclose(handle: *mut c_void) -> core::ffi::c_int; }
#[cfg(target_os = "windows")] #[link(name = "kernel32")]
unsafe extern "system" { fn LoadLibraryA(name: *const c_char) -> *mut c_void; fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void; fn FreeLibrary(module: *mut c_void) -> i32; }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VulkanLoadError { LibraryNotFound, SymbolNotFound(&'static str), VkFailure(VkResult) }

#[cfg(target_os = "linux")]
const DLOPEN_RTLD_NOW_LOCAL: core::ffi::c_int = 0x2; // Linux glibc: RTLD_NOW (0x2) | RTLD_LOCAL (0x0)
#[cfg(target_os = "macos")]
const DLOPEN_RTLD_NOW_LOCAL: core::ffi::c_int = 0x2 | 0x4; // macOS: RTLD_NOW (0x2) | RTLD_LOCAL (0x4)

/// Dynamically loaded Vulkan loader library; closed on drop.
#[derive(Debug)]
pub struct VulkanLoader { lib: *mut c_void, get_instance_proc_addr: PFN_vkGetInstanceProcAddr }

impl VulkanLoader {
    pub fn load() -> Result<Self, VulkanLoadError> {
        // SAFETY: loading a system library by constant NUL-terminated name with RTLD_NOW | RTLD_LOCAL; null on failure.
        #[cfg(target_os = "linux")] let lib = unsafe { dlopen(c"libvulkan.so.1".as_ptr(), DLOPEN_RTLD_NOW_LOCAL) };
        // SAFETY: as above.
        #[cfg(target_os = "macos")] let lib = unsafe { dlopen(c"libMoltenVK.dylib".as_ptr(), DLOPEN_RTLD_NOW_LOCAL) };
        // SAFETY: as above.
        #[cfg(target_os = "windows")] let lib = unsafe { LoadLibraryA(c"vulkan-1.dll".as_ptr()) };
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))] let lib: *mut c_void = null_mut();
        if lib.is_null() { return Err(VulkanLoadError::LibraryNotFound); }
        // SAFETY: `lib` is a live library handle; constant symbol name.
        #[cfg(any(target_os = "linux", target_os = "macos"))] let sym = unsafe { dlsym(lib, c"vkGetInstanceProcAddr".as_ptr()) };
        // SAFETY: as above.
        #[cfg(target_os = "windows")] let sym = unsafe { GetProcAddress(lib, c"vkGetInstanceProcAddr".as_ptr()) };
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))] let sym: *mut c_void = null_mut();
        let mut loader = Self { lib, get_instance_proc_addr: Self::null_gipa };
        if sym.is_null() { return Err(VulkanLoadError::SymbolNotFound("vkGetInstanceProcAddr")); }
        // SAFETY: the Vulkan loader exports `vkGetInstanceProcAddr` with exactly this signature.
        loader.get_instance_proc_addr = unsafe { core::mem::transmute::<*mut c_void, PFN_vkGetInstanceProcAddr>(sym) };
        Ok(loader)
    }

    unsafe extern "system" fn null_gipa(_: VkInstance, _: *const c_char) -> PFN_vkVoidFunction { None }

    /// # Safety
    /// `instance` must be null or a live instance created through this loader.
    #[must_use] pub unsafe fn get_instance_proc_addr(&self, instance: VkInstance, name: &CStr) -> PFN_vkVoidFunction {
        // SAFETY: valid function pointer, NUL-terminated name, instance per the contract.
        unsafe { (self.get_instance_proc_addr)(instance, name.as_ptr()) }
    }

    /// Names of the instance extensions the loader offers.
    #[must_use] pub fn instance_extensions(&self) -> Vec<Vec<u8>> {
        type Enumerate = unsafe extern "system" fn(*const c_char, *mut u32, *mut VkExtensionProperties) -> VkResult;
        // SAFETY: global-level query with a null instance.
        let Some(f) = (unsafe { self.get_instance_proc_addr(null_mut(), c"vkEnumerateInstanceExtensionProperties") }) else { return Vec::new() };
        // SAFETY: `vkEnumerateInstanceExtensionProperties` has this signature.
        let f = unsafe { core::mem::transmute::<unsafe extern "system" fn(), Enumerate>(f) };
        // SAFETY: count query, then a fill of exactly `n` slots (`query_vec` contract).
        extension_names(&query_vec(|n, p| unsafe { f(null(), n, p) }))
    }

    pub fn create_instance(&self, app_name: &CStr, extensions: &[&CStr]) -> Result<VkInstance, VulkanLoadError> {
        // SAFETY: global-level query with a null instance.
        let f = unsafe { self.get_instance_proc_addr(null_mut(), c"vkCreateInstance") }.ok_or(VulkanLoadError::SymbolNotFound("vkCreateInstance"))?;
        // SAFETY: `vkCreateInstance` has this signature.
        let create = unsafe { core::mem::transmute::<unsafe extern "system" fn(), PFN_vkCreateInstance>(f) };
        let app = VkApplicationInfo { s_type: 0, p_application_name: app_name.as_ptr(), application_version: 1, p_engine_name: c"MORF".as_ptr(), engine_version: 1, api_version: VK_API_VERSION_1_1, ..Zero::ZERO };
        let names: Vec<*const c_char> = extensions.iter().map(|e| e.as_ptr()).collect();
        let info = VkInstanceCreateInfo { s_type: 1, p_application_info: &app, enabled_extension_count: names.len() as u32, pp_enabled_extension_names: names.as_ptr(), ..Zero::ZERO };
        let mut instance: VkInstance = null_mut();
        // SAFETY: create-info structs live on the stack for the call; `instance` is a valid out-pointer.
        let res = unsafe { create(&info, null(), &mut instance) };
        if res != VK_SUCCESS { Err(VulkanLoadError::VkFailure(res)) } else { Ok(instance) }
    }

    /// # Safety
    /// `instance` must be a live instance from [`Self::create_instance`] with no live children.
    pub unsafe fn destroy_instance(&self, instance: VkInstance) {
        // SAFETY: per the contract.
        if let Some(f) = unsafe { self.get_instance_proc_addr(instance, c"vkDestroyInstance") } {
            // SAFETY: `vkDestroyInstance` has this signature; the instance is destroyed once.
            unsafe { core::mem::transmute::<unsafe extern "system" fn(), PFN_vkDestroyInstance>(f)(instance, null()) };
        }
    }
}

impl Drop for VulkanLoader {
    fn drop(&mut self) {
        // SAFETY: `lib` came from dlopen/LoadLibrary and is closed exactly once here.
        #[cfg(any(target_os = "linux", target_os = "macos"))] unsafe { let _ = dlclose(self.lib); }
        // SAFETY: as above.
        #[cfg(target_os = "windows")] unsafe { let _ = FreeLibrary(self.lib); }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))] let _ = self.lib;
    }
}

/// Image, its memory, and a 2D colour view (zero handles are absent).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VulkanImage { pub image: VkImage, pub memory: VkHandle, pub view: VkHandle }

/// Render target as seen by the executor; it rests in `COLOR_ATTACHMENT_OPTIMAL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VulkanTarget { pub image: VkImage, pub view: VkHandle, pub extent: [u32; 2] }

#[derive(Debug, Clone, Copy, Default)]
pub struct VulkanBuffer { pub buffer: VkBuffer, pub memory: VkHandle, pub capacity: usize }

/// Persistently mapped staging buffer: ring uploads in `[0, ring_capacity)`, atlas rows
/// and readback in `[atlas_offset, capacity)`. Active slices are copied into `DEVICE_LOCAL` SSBOs.
#[derive(Debug, Clone, Copy)]
pub struct VulkanStaging { pub buffer: VkBuffer, pub ptr: *mut u8, pub ring_capacity: usize, pub atlas_offset: usize, pub capacity: usize }


/// Vertex-extruded stroke pipelines (target direct/composite and `MAX`-blend coverage into `scratch`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VulkanStroke { pub direct: VkPipeline, pub cov: VkPipeline, pub scratch: VulkanImage }

/// Pipeline layout and descriptor set bound with every pipeline.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VulkanBindings { pub layout: VkHandle, pub set: VkHandle }

/// Vertex + fragment stages for the 16-byte push constants `[viewport_w, viewport_h, 0, 0]`.
const PUSH_STAGES: u32 = 0x11;
const D_STORAGE: u32 = 7; const D_IMAGE: u32 = 1;
/// `minStorageBufferOffsetAlignment` is at most 256 on every conformant implementation.
const SSBO_OFFSET_ALIGN: usize = 256;

const fn vk_format(f: AtlasFormat) -> u32 { match f { AtlasFormat::R8Unorm => 9, AtlasFormat::Rgba8Unorm => 37, AtlasFormat::R32Float => 100, AtlasFormat::Rgba16Float => TARGET_FORMAT, AtlasFormat::Rgba32Float => 109 } }

fn image_barrier(c: &VkCmdFns, cmd: VkCommandBuffer, image: VkImage, layouts: [u32; 2], access: [u32; 2], stages: [u32; 2]) {
    let b = VkImageMemoryBarrier { s_type: 45, src_access_mask: access[0], dst_access_mask: access[1], old_layout: layouts[0], new_layout: layouts[1], src_queue_family_index: !0, dst_queue_family_index: !0, image, subresource_range: COLOR_RANGE, ..Zero::ZERO };
    // SAFETY: callers pass a recording command buffer and a live image (executor/device contract); one stack barrier.
    unsafe { (c.cmd_pipeline_barrier)(cmd, stages[0], stages[1], 0, 0, null(), 0, null(), 1, &b) }
}

/// Swapchain state of an attached [`NativeSurface`] (see [`VulkanDevice::swapchain_status`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapchainStatus { pub extent: [u32; 2], pub format: u32, pub image_count: usize, pub presents: u64, pub rebuilds: u32 }

/// Native window handle stored so [`VulkanDevice`] can recreate `VkSurfaceKHR` on `VK_ERROR_SURFACE_LOST_KHR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VulkanSurfaceSource {
    Native(NativeSurface),
    Xcb { connection: usize, window: u32 },
}

/// `images` holds `(image, view, render-done semaphore)`; `handle == 0` while the window is minimised or awaiting recovery.
/// `acquire` has one semaphore per frame slot, so a frame in flight never shares one. `dirty` forces a rebuild
/// (out of date, surface lost, an acquired image never submitted); `surface_lost` recreates `VkSurfaceKHR` before
/// rebuilding the swapchain; `recheck` (suboptimal) rebuilds only when the surface's extent differs from the swapchain's.
#[derive(Debug, Default)]
struct Swapchain {
    source: Option<VulkanSurfaceSource>,
    surface: VkHandle,
    handle: VkHandle,
    format: u32,
    srgb_hw: bool,
    copy_dst: bool,
    transparent: bool,
    composite_alpha: u32,
    extent: [u32; 2],
    requested: [u32; 2],
    images: Vec<(VkImage, VkHandle, VkHandle)>,
    acquire: [VkHandle; FRAMES_IN_FLIGHT],
    present_mode: u32,
    dirty: bool,
    surface_lost: bool,
    recheck: bool,
    presents: u64,
    rebuilds: u32,
}

/// Selects a `VkCompositeAlphaFlagBitsKHR` value from `supported` (`1=OPAQUE, 2=PRE_MULTIPLIED, 4=POST_MULTIPLIED, 8=INHERIT`).
pub fn pick_composite_alpha(supported: u32, transparent: bool) -> u32 {
    let order = if transparent { [2, 8, 4, 1] } else { [1, 8, 2, 4] };
    order.into_iter().find(|b| supported & b != 0).unwrap_or(1)
}

/// Bloom levels (1/2, 1/4, 1/8 res) and the RGBA8 offscreen output. Each slot's seven post descriptor sets:
/// threshold-down(target), down(b0), down(b1), up(b2), up(b1), present(target, b0), present(target, none).
/// `generation` changes whenever a view the post sets name is replaced; each slot rewrites its sets to match.
/// Bloom levels are created on the first frame that blooms.
#[derive(Debug, Default)]
struct PostChain { extent: [u32; 2], cap: [u32; 2], bloom: [VulkanImage; 3], output: VulkanImage, output_recreates: u64, presented: bool, generation: u64, present_pipes: Vec<(u32, VkPipeline)> }

/// One frame in flight: command buffer, fence, quad set, post sets (and the post generation they show),
/// and the number of the frame it last submitted (0 = idle).
#[derive(Debug, Clone, Copy)]
struct Slot { cmd: VkCommandBuffer, fence: VkHandle, set: VkHandle, post: [VkHandle; 7], post_generation: u64, frame: u64 }

/// Where one frame's present pass lands: swapchain image `swap` or the offscreen output (`None`).
#[derive(Debug, Clone, Copy)]
struct PresentOut { image: VkImage, view: VkHandle, format: u32, extent: [u32; 2], fb_extent: [u32; 2], pipe: VkPipeline, srgb_hw: bool, premul: bool, swap: Option<u32>, sems: [VkHandle; 2], area: [u32; 4] }

/// Cached Vulkan 1.1 `VkRenderPass` (keyed by `(format, load_op)`) and `VkFramebuffer` (keyed by `view`)
/// objects. All single-color-attachment passes of the same `format` are mutually compatible (Vulkan §8.2),
/// so one framebuffer per `VkImageView` serves LOAD, CLEAR, and DONT_CARE passes and is evicted before its
/// view is destroyed on resize, detach, or drop.
#[derive(Debug, Default)]
pub(super) struct RenderPassCache {
    passes: Vec<((u32, u32), VkHandle)>,
    framebuffers: Vec<(VkHandle, u32, [u32; 2], VkHandle)>,
}

impl RenderPassCache {
    pub(super) fn get_or_create_pass(&mut self, device: VkDevice, f: &VkDeviceFns, format: u32, load_op: u32) -> Result<VkHandle, FfiError> {
        if let Some(&(_, rp)) = self.passes.iter().find(|&&(k, _)| k == (format, load_op)) {
            return Ok(rp);
        }
        let att = VkAttachmentDescription {
            flags: 0,
            format,
            samples: 1,
            load_op,
            store_op: 0,         // VK_ATTACHMENT_STORE_OP_STORE
            stencil_load_op: 2,  // VK_ATTACHMENT_LOAD_OP_DONT_CARE
            stencil_store_op: 1, // VK_ATTACHMENT_STORE_OP_DONT_CARE
            initial_layout: L_COLOR,
            final_layout: L_COLOR,
        };
        let color_ref = VkAttachmentReference { attachment: 0, layout: L_COLOR };
        let subpass = VkSubpassDescription {
            pipeline_bind_point: 0, // VK_PIPELINE_BIND_POINT_GRAPHICS
            color_attachment_count: 1,
            p_color_attachments: &color_ref,
            ..Zero::ZERO
        };
        let rpci = VkRenderPassCreateInfo {
            s_type: 38,
            attachment_count: 1,
            p_attachments: &att,
            subpass_count: 1,
            p_subpasses: &subpass,
            ..Zero::ZERO
        };
        let mut rp = 0;
        // SAFETY: all create-info structs live on the stack for the call; valid out-pointer on live `device`.
        vk("vkCreateRenderPass", unsafe { (f.create_render_pass)(device, &rpci, null(), &mut rp) })?;
        self.passes.push(((format, load_op), rp));
        Ok(rp)
    }

    pub(super) fn acquire_pass_and_fb(
        &mut self,
        device: VkDevice,
        f: &VkDeviceFns,
        format: u32,
        load_op: u32,
        view: VkHandle,
        fb_extent: [u32; 2],
    ) -> Result<(VkHandle, VkHandle), FfiError> {
        let rp = self.get_or_create_pass(device, f, format, load_op)?;
        if let Some(&(_, _, _, fb)) = self.framebuffers.iter().find(|&&(v, fmt, ext, _)| v == view && fmt == format && ext == fb_extent) {
            return Ok((rp, fb));
        }
        let compat_rp = self.get_or_create_pass(device, f, format, 0)?;
        let fbci = VkFramebufferCreateInfo {
            s_type: 37,
            p_next: null(),
            flags: 0,
            render_pass: compat_rp,
            attachment_count: 1,
            p_attachments: &view,
            width: fb_extent[0].max(1),
            height: fb_extent[1].max(1),
            layers: 1,
        };
        let mut fb = 0;
        // SAFETY: stack create-info referencing live compatible `compat_rp` and `view`; valid out-pointer.
        vk("vkCreateFramebuffer", unsafe { (f.create_framebuffer)(device, &fbci, null(), &mut fb) })?;
        self.framebuffers.push((view, format, fb_extent, fb));
        Ok((rp, fb))
    }

    pub(super) fn destroy_view_fbs(&mut self, device: VkDevice, f: &VkDeviceFns, view: VkHandle) {
        if view == 0 { return; }
        let mut i = 0;
        while i < self.framebuffers.len() {
            if self.framebuffers[i].0 == view {
                let (_, _, _, fb) = self.framebuffers.swap_remove(i);
                // SAFETY: caller drained GPU work referencing `view`; `fb` belongs to `device` and is destroyed once.
                if fb != 0 { unsafe { (f.destroy_framebuffer)(device, fb, null()) }; }
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn destroy_all(&mut self, device: VkDevice, f: &VkDeviceFns) {
        for (_, _, _, fb) in self.framebuffers.drain(..) {
            // SAFETY: device is idle during Drop; every framebuffer is destroyed once.
            if fb != 0 { unsafe { (f.destroy_framebuffer)(device, fb, null()) }; }
        }
        for (_, rp) in self.passes.drain(..) {
            // SAFETY: device is idle during Drop and all pipelines/framebuffers are destroyed; each render pass is destroyed once.
            if rp != 0 { unsafe { (f.destroy_render_pass)(device, rp, null()) }; }
        }
    }

    pub(super) fn pass_count(&self) -> usize { self.passes.len() }
    pub(super) fn framebuffer_count(&self) -> usize { self.framebuffers.len() }
}

/// Borrowed Vulkan 1.1 render-pass/framebuffer helper threaded into `VulkanFfiExecutor` and `VulkanFx`.
#[derive(Debug, Clone, Copy)]
pub(super) struct RenderPassCtx<'a> {
    pub device: VkDevice,
    pub f: &'a VkDeviceFns,
    pub cache: &'a core::cell::RefCell<RenderPassCache>,
}

impl RenderPassCtx<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin(
        self,
        cmd: VkCommandBuffer,
        view: VkHandle,
        format: u32,
        fb_extent: [u32; 2],
        area: VkRect2D,
        load_op: u32,
        clear_color: [f32; 4],
    ) -> Result<(), FfiError> {
        let (rp, fb) = self.cache.borrow_mut().acquire_pass_and_fb(self.device, self.f, format, load_op, view, fb_extent)?;
        let clear_count = u32::from(load_op == 1);
        let bi = VkRenderPassBeginInfo {
            s_type: 43,
            p_next: null(),
            render_pass: rp,
            framebuffer: fb,
            render_area: area,
            clear_value_count: clear_count,
            p_clear_values: if clear_count != 0 { clear_color.as_ptr().cast() } else { null() },
        };
        // SAFETY: `cmd` is recording outside any render pass; `rp` and `fb` are compatible live Vulkan 1.1
        // handles on `self.device`, `area` lies within `fb_extent`, and `clear_color` outlives the call.
        unsafe { (self.f.cmd_begin_render_pass)(cmd, &bi, 0) };
        Ok(())
    }

    pub(super) fn end(self, cmd: VkCommandBuffer) {
        // SAFETY: `cmd` is recording inside an active Vulkan 1.1 render pass started by `Self::begin`.
        unsafe { (self.f.cmd_end_render_pass)(cmd) };
    }
}

/// Device memory of retired target-sized images, kept for the next image of a similar size. A resize then
/// reuses memory instead of allocating fresh VRAM, which the kernel clears before the GPU may touch it (ms of
/// GPU time per resize). A block is only spare once every frame that used its image has finished.
#[derive(Debug, Default)]
struct MemoryPool { blocks: Vec<(VkHandle, u64, u32)>, spare: Vec<VkHandle> }

/// Spare blocks kept for the next resize; older ones are freed.
const SPARE_BLOCKS: usize = 4;

const fn bloom_extent(e: [u32; 2], level: usize) -> [u32; 2] { [max1(e[0] >> (level + 1)), max1(e[1] >> (level + 1))] }
const fn max1(v: u32) -> u32 { if v == 0 { 1 } else { v } }

/// Offscreen Vulkan 1.1+ device selected through [`AdapterFilter`]. All resources are released on drop.
#[derive(Debug)]
pub struct VulkanDevice {
    loader: VulkanLoader, instance: VkInstance, ifns: Option<VkInstanceFns>, device: VkDevice, fns: Option<(VkDeviceFns, VkCmdFns)>,
    queue: VkQueue, mem: VkPhysicalDeviceMemoryProperties, pool: VkHandle, cmd: VkCommandBuffer, fence: VkHandle,
    slots: [Slot; FRAMES_IN_FLIGHT], frames: u64, ages: PresentAges,
    /// Newest finished frame; images a frame in flight may still use, with the frame that last could;
    /// whether the target was just created (the next frame clears it first).
    done: u64, graveyard: Vec<(u64, VulkanImage)>, fresh_target: bool, recycled: MemoryPool,
    staging: VulkanStaging, staging_memory: VkHandle, atlas_slot_bytes: usize,
    /// `DEVICE_LOCAL` SSBO mirror of the 3-slot staging ring (bindings 0 & 1) and persistent record arena (binding 6).
    device_ring: VulkanBuffer, records_buf: VulkanBuffer, records_used: usize,
    atlases: Vec<(AtlasTextureDesc, VulkanImage)>, target: Option<([u32; 2], VulkanImage)>,
    /// The target image's own size: at least the viewport `target` names, so a resize within it keeps the pixels.
    target_cap: [u32; 2],
    /// The target a reallocation replaced, with its viewport: the next frame copies its picture into the new
    /// target (zgui's `composed_survives_configure`), then retires it.
    grown_from: Option<([u32; 2], VulkanImage)>,
    /// The target's format: `TARGET_FORMAT`, or an 8-bit sRGB format for direct frames ([`PresentConfig::direct`]);
    /// the quad pipelines for each `(format, spec)` built on demand; whether the last full frame cleared to an opaque
    /// colour; the frame before which the HDR target stays after HDR content was drawn; whether the last frame was direct.
    target_format: u32, quad_pipes: Vec<(u32, u32, VkPipeline)>, opaque: bool, hdr_until: u64, direct: bool,
    modules: [VkHandle; 6], layout: VkHandle, pipeline_cache: VkHandle, pipeline_cache_path: Option<std::path::PathBuf>, pipeline_cache_loaded_bytes: usize, pipeline_cache_dirty: core::cell::Cell<bool>, stroke_pipes: Vec<(u32, u32, VkPipeline)>, stroke_cov_pipe: VkPipeline, glyph_atlas: VulkanImage, glyph_bake_pipe: VkPipeline, glyph_bake: Option<(u32, u32, bool)>, frame_spec: u32, damage_tiles: [[u32; 4]; 16], damage_tiles_len: usize, adapter: AdapterInfo,
    sampler: VkHandle, set_layout: VkHandle, pool_desc: VkHandle, dummies: [VulkanImage; 2],
    /// Cached Vulkan 1.1 `VkRenderPass` and `VkFramebuffer` objects.
    rp_cache: core::cell::RefCell<RenderPassCache>,
    /// Post set layout and pipeline layout; `[opaque, additive, src_over]` pipelines.
    post_layouts: [VkHandle; 2], post_pipes: [VkPipeline; 3], post: PostChain, config: Option<PresentConfig>,
    /// Union-stroke scratch (created on first use, grown to the largest window).
    blur: ([u32; 2], VulkanImage),
    /// Per-slot pooled RGBA16F layer/effect targets and resettable post descriptor pools.
    fx_pools: [fx::FxPool; FRAMES_IN_FLIGHT],
    /// Custom effect shaders (`post.vert` + user SPIR-V) seen so far; this frame's pipelines by slot.
    effect_shaders: Vec<(u64, VkHandle, VkPipeline)>, frame_effect_pipes: Vec<VkPipeline>,
    /// Custom fill shader modules by shader id; graphics pipelines keyed by `(shader_id, format, BlendMode, uncovered_pass)`.
    shader_modules: Vec<(u64, VkHandle)>, blended_pipes: Vec<(u64, u32, crate::BlendMode, bool, bool, VkPipeline)>,
    frame_pipes: Vec<VkPipeline>, frame_blend_pipes: Vec<(Option<u32>, crate::BlendMode, VkPipeline, VkPipeline)>,
    phys: VkPhysicalDevice, family: u32, wsi: Option<VkSurfaceFns>, xlib: Option<VkXlibFns>, xcb: Option<VkXcbFns>, wayland: Option<VkWaylandFns>, sc: Option<VkSwapchainFns>, swapchain: Option<Swapchain>,
    /// Timestamp query pool, two per slot (0 when the queue cannot time); ns per tick; valid-bit mask;
    /// `(frame, GPU ns)` of the newest finished frame.
    timer: (VkHandle, f64, u64, Option<(u64, u64)>),
    /// Compute capability queried from typed `VkPhysicalDeviceLimits` + `vkGetPhysicalDeviceFormatProperties`.
    compute_cap: crate::ComputeCapability,
    /// Lazily initialized generic zero-readback GPU compute pipelines, buffers, and per-slot pools.
    compute: Option<compute::VulkanCompute>,
    /// Compute jobs queued to execute at the start of the next graphics command buffer (zero queue stall).
    pending_compute: Vec<compute::PendingCompute>,
    /// Largest host-visible non-device-local memory heap reported by the physical device.
    shared_mem_bytes: u64,
}

fn format_vk_driver_version(vendor_id: u32, v: u32) -> String {
    if v == 0 {
        return String::new();
    }
    if vendor_id == 0x10DE {
        // NVIDIA official Vulkan driverVersion packing: 10.8.8.6
        format!("{}.{}.{}.{}", (v >> 22) & 0x3ff, (v >> 14) & 0xff, (v >> 6) & 0xff, v & 0x3f)
    } else {
        // Standard Vulkan VK_API_VERSION major.minor.patch packing: 10.10.12
        format!("{}.{}.{}", (v >> 22) & 0x3ff, (v >> 12) & 0x3ff, v & 0xfff)
    }
}

/// Compiles a single Vulkan 1.1 `VkRenderPass`-backed graphics pipeline against `cache` (thread-safe when
/// `cache` was created with `flags == 0`, Vulkan 1.1 §10.6).
#[allow(clippy::too_many_arguments)]
fn create_graphics_pipeline_raw(
    device: VkDevice,
    f: &VkDeviceFns,
    cache: VkHandle,
    modules: [VkHandle; 2],
    layout: VkHandle,
    render_pass: VkHandle,
    att: VkPipelineColorBlendAttachmentState,
    spec_flags: u32,
) -> Result<VkPipeline, FfiError> {
    let (mut entries, data, mut count) = ([VkSpecializationMapEntry::ZERO; 3], [1u32; 3], 0usize);
    for bit in 0..3u32 {
        if (spec_flags & (1 << bit)) != 0 {
            entries[count] = VkSpecializationMapEntry { constant_id: bit, offset: (count * 4) as u32, size: 4 };
            count += 1;
        }
    }
    let spec = VkSpecializationInfo { map_entry_count: count as u32, p_map_entries: entries.as_ptr(), data_size: count * 4, p_data: data.as_ptr().cast() };
    let stage = |stage, module, p_specialization_info| VkPipelineShaderStageCreateInfo { s_type: 18, stage, module, p_name: c"main".as_ptr(), p_specialization_info, ..Zero::ZERO };
    let stages = [stage(0x1, modules[0], null()), stage(0x10, modules[1], if count > 0 { ptr::from_ref(&spec).cast() } else { null() })];
    let vi = VkPipelineVertexInputStateCreateInfo { s_type: 19, ..Zero::ZERO };
    let ia = VkPipelineInputAssemblyStateCreateInfo { s_type: 20, topology: 3, ..Zero::ZERO };
    let vp = VkPipelineViewportStateCreateInfo { s_type: 22, viewport_count: 1, scissor_count: 1, ..Zero::ZERO };
    let rs = VkPipelineRasterizationStateCreateInfo { s_type: 23, line_width: 1.0, ..Zero::ZERO };
    let ms = VkPipelineMultisampleStateCreateInfo { s_type: 24, rasterization_samples: 1, ..Zero::ZERO };
    let cb = VkPipelineColorBlendStateCreateInfo { s_type: 26, attachment_count: 1, p_attachments: &att, ..Zero::ZERO };
    let dyn_states = [0u32, 1];
    let ds = VkPipelineDynamicStateCreateInfo { s_type: 27, dynamic_state_count: 2, p_dynamic_states: dyn_states.as_ptr(), ..Zero::ZERO };
    let gci = VkGraphicsPipelineCreateInfo { s_type: 28, p_next: null(), stage_count: 2, p_stages: stages.as_ptr(), p_vertex_input_state: &vi, p_input_assembly_state: &ia,
        p_viewport_state: &vp, p_rasterization_state: &rs, p_multisample_state: &ms, p_color_blend_state: &cb, p_dynamic_state: &ds, layout, render_pass, subpass: 0, base_pipeline_index: -1, ..Zero::ZERO };
    let mut pipe = 0;
    // SAFETY: every pointed-to state struct lives on this stack frame for the call; `render_pass` is live on `device`.
    vk("vkCreateGraphicsPipelines", unsafe { (f.create_graphics_pipelines)(device, cache, 1, &gci, null(), &mut pipe) })?;
    Ok(pipe)
}

impl VulkanDevice {
    /// Loads Vulkan, picks the adapter `filter` selects among Vulkan 1.1+ devices, and builds the queue,
    /// command buffer, fence, and pipelines. WSI extensions are enabled when offered. Errors (and partial
    /// resources) are torn down.
    pub fn new(filter: &AdapterFilter) -> Result<Self, FfiError> {
        let loader = VulkanLoader::load().map_err(|_| FfiError::Backend("Vulkan loader unavailable"))?;
        let offered = loader.instance_extensions();
        let has = |list: &[Vec<u8>], name: &CStr| list.iter().any(|e| e.as_slice() == name.to_bytes());
        let wsi_exts = [c"VK_KHR_surface", c"VK_KHR_xlib_surface", c"VK_KHR_xcb_surface", c"VK_KHR_wayland_surface"];
        let enabled: Vec<&CStr> = if has(&offered, wsi_exts[0]) { wsi_exts.into_iter().filter(|e| has(&offered, e)).collect() } else { Vec::new() };
        let instance = loader.create_instance(c"MORF", &enabled).map_err(|e| match e { VulkanLoadError::VkFailure(result) => FfiError::Vulkan { call: "vkCreateInstance", result }, _ => FfiError::Backend("vkCreateInstance missing") })?;
        let mut dev = Self {
            loader, instance, ifns: None, device: null_mut(), fns: None, queue: null_mut(), mem: Zero::ZERO, pool: 0, cmd: null_mut(), fence: 0, slots: [Slot { cmd: null_mut(), fence: 0, set: 0, post: [0; 7], post_generation: 0, frame: 0 }; FRAMES_IN_FLIGHT], frames: 0, ages: PresentAges::default(),
            done: 0, graveyard: Vec::new(), fresh_target: false, recycled: MemoryPool::default(),
            staging: VulkanStaging { buffer: 0, ptr: null_mut(), ring_capacity: 0, atlas_offset: 0, capacity: 0 }, staging_memory: 0, atlas_slot_bytes: ATLAS_STAGING_BYTES,
            device_ring: VulkanBuffer::default(), records_buf: VulkanBuffer::default(), records_used: 0,
            atlases: Vec::new(), target: None, target_cap: [0; 2], grown_from: None,
            target_format: TARGET_FORMAT, quad_pipes: Vec::new(), opaque: false, hdr_until: 0, direct: false,
            modules: [0; 6], layout: 0, pipeline_cache: 0, pipeline_cache_path: None, pipeline_cache_loaded_bytes: 0, pipeline_cache_dirty: core::cell::Cell::new(false), stroke_pipes: Vec::new(), stroke_cov_pipe: 0, glyph_atlas: VulkanImage::default(), glyph_bake_pipe: 0, glyph_bake: None, frame_spec: 0, damage_tiles: [[0; 4]; 16], damage_tiles_len: 0, sampler: 0, set_layout: 0, pool_desc: 0, dummies: [VulkanImage::default(); 2], rp_cache: core::cell::RefCell::new(RenderPassCache::default()), adapter: AdapterInfo { name: String::new(), vendor_id: 0, device_id: 0, device_type: DeviceType::Other, driver_name: String::new(), vram_bytes: 0 },
            post_layouts: [0; 2], post_pipes: [0; 3], post: PostChain::default(), config: None, blur: ([0; 2], VulkanImage::default()), fx_pools: core::array::from_fn(|_| fx::FxPool::default()), effect_shaders: Vec::new(), frame_effect_pipes: Vec::new(), shader_modules: Vec::new(), blended_pipes: Vec::new(), frame_blend_pipes: Vec::new(), frame_pipes: Vec::new(), phys: null_mut(), family: 0, wsi: None, xlib: None, xcb: None, wayland: None, sc: None, swapchain: None, timer: (0, 0.0, 0, None), compute_cap: crate::ComputeCapability::unsupported(), compute: None, pending_compute: Vec::new(), shared_mem_bytes: 0,
        };
        let iget = |n: &CStr| {
            // SAFETY: `instance` is live and was created by `dev.loader`.
            unsafe { dev.loader.get_instance_proc_addr(instance, n) }
        };
        // SAFETY: `iget` returns null or the named instance command.
        let ifns = unsafe { VkInstanceFns::load(iget) }.ok_or(FfiError::Backend("Vulkan instance entry points missing"))?;
        if !enabled.is_empty() {
            // SAFETY: as above; the surface extensions were enabled at instance creation.
            (dev.wsi, dev.xlib, dev.xcb, dev.wayland) = unsafe { (VkSurfaceFns::load(iget), VkXlibFns::load(iget), VkXcbFns::load(iget), VkWaylandFns::load(iget)) };
        }
        dev.ifns = Some(ifns);
        let mut n = 0u32;
        // SAFETY: live instance; count query with a null array.
        vk("vkEnumeratePhysicalDevices", unsafe { (ifns.enumerate_physical_devices)(instance, &mut n, null_mut()) })?;
        let mut phys = vec![null_mut(); n as usize];
        // SAFETY: `phys` holds `n` writable slots.
        let r = unsafe { (ifns.enumerate_physical_devices)(instance, &mut n, phys.as_mut_ptr()) };
        if r != VK_SUCCESS && r != VK_INCOMPLETE { return Err(FfiError::Vulkan { call: "vkEnumeratePhysicalDevices", result: r }); }
        phys.truncate(n as usize);
        let (mut infos, mut metas) = (Vec::new(), Vec::new());
        for pd in phys {
            let (mut props, mut mem) = (VkPhysicalDeviceProperties::ZERO, VkPhysicalDeviceMemoryProperties::ZERO);
            // SAFETY: `pd` came from vkEnumeratePhysicalDevices; both out-structs are at least their C size.
            unsafe { (ifns.get_properties)(pd, &mut props); (ifns.get_memory_properties)(pd, &mut mem); }
            if props.api_version < VK_API_VERSION_1_1 { continue; }
            let name: Vec<u8> = props.device_name.iter().map(|&c| c as u8).take_while(|&b| b != 0).collect();
            let heaps = mem.memory_heaps.get(..mem.memory_heap_count as usize).unwrap_or(&[]);
            let device_type = match props.device_type { 1 => DeviceType::IntegratedGpu, 2 => DeviceType::DiscreteGpu, 3 => DeviceType::VirtualGpu, 4 => DeviceType::Cpu, _ => DeviceType::Other };
            let vram_bytes = heaps.iter().filter(|h| h.flags & 1 != 0).map(|h| h.size).max().unwrap_or(0);
            let shared_bytes = heaps.iter().filter(|h| h.flags & 1 == 0).map(|h| h.size).max().unwrap_or(0);
            infos.push(AdapterInfo { name: String::from_utf8_lossy(&name).into_owned(), vendor_id: props.vendor_id, device_id: props.device_id, device_type, driver_name: format_vk_driver_version(props.vendor_id, props.driver_version),
                vram_bytes });
            metas.push((pd, mem, timestamp_period(&props), pipeline_cache_path(&props), props, shared_bytes));
        }
        let allow_sw = std::env::var_os("MORF_ALLOW_SOFTWARE_GPU")
            .is_some_and(|v| !v.is_empty() && v != "0");
        let chosen = match filter.select_hardware(&infos) {
            HardwareSelection::Hardware(a) => infos.iter().position(|i| ptr::eq(i, a)),
            HardwareSelection::FallbackToCpu { reason: crate::FallbackReason::OnlySoftwareAdapters, .. }
                if allow_sw && filter.min_vram_bytes < u64::MAX =>
            {
                infos
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| a.vram_bytes >= filter.min_vram_bytes)
                    .max_by_key(|(_, a)| a.vram_bytes)
                    .or_else(|| {
                        (filter.min_vram_bytes <= AdapterFilter::default().min_vram_bytes)
                            .then(|| infos.iter().enumerate().max_by_key(|(_, a)| a.vram_bytes))
                            .flatten()
                    })
                    .map(|(i, _)| i)
            }
            HardwareSelection::FallbackToCpu { reason, .. } => return Err(FfiError::NoHardwareAdapter(reason)),
        };
        let Some(((pd, mem, period, cache_path, chosen_props, shared_bytes), adapter)) = chosen.map(|i| (metas.swap_remove(i), infos.swap_remove(i))) else { return Err(FfiError::Backend("adapter selection")) };
        (dev.mem, dev.adapter, dev.phys, dev.pipeline_cache_path, dev.shared_mem_bytes) = (mem, adapter, pd, cache_path, shared_bytes);

        let mut fam_n = 0u32;
        // SAFETY: valid physical device; count query then fill exactly `fam_n` slots.
        unsafe { (ifns.get_queue_families)(pd, &mut fam_n, null_mut()) };
        let mut fams = vec![VkQueueFamilyProperties::ZERO; fam_n as usize];
        // SAFETY: as above.
        unsafe { (ifns.get_queue_families)(pd, &mut fam_n, fams.as_mut_ptr()) };
        dev.family = fams.iter().take(fam_n as usize).position(|f| f.queue_flags & 1 != 0).ok_or(FfiError::Backend("no graphics queue family"))? as u32;
        let qflags = fams.get(dev.family as usize).map_or(0, |q| q.queue_flags);
        let mut rgba8_fmt = VkFormatProperties::ZERO;
        // SAFETY: `pd` is a valid physical device handle and `rgba8_fmt` is a stack out-struct.
        unsafe { (ifns.get_format_properties)(pd, vk_format(AtlasFormat::Rgba8Unorm), &mut rgba8_fmt) };
        dev.compute_cap = compute::query_compute_capability(&chosen_props.limits, qflags, rgba8_fmt.optimal_tiling_features);
        // SAFETY: count query, then a fill of exactly `n` slots (`query_vec` contract).
        let dev_exts = extension_names(&query_vec(|n, p| unsafe { (ifns.enumerate_device_extensions)(pd, null(), n, p) }));
        let swap_ext = dev.wsi.is_some() && has(&dev_exts, c"VK_KHR_swapchain");
        let prio = 1.0f32;
        let qci = VkDeviceQueueCreateInfo { s_type: 2, queue_family_index: dev.family, queue_count: 1, p_queue_priorities: &prio, ..Zero::ZERO };
        let ext_names = [c"VK_KHR_swapchain".as_ptr()];
        let dci = VkDeviceCreateInfo { s_type: 3, p_next: null(), queue_create_info_count: 1, p_queue_create_infos: &qci,
            enabled_extension_count: u32::from(swap_ext), pp_enabled_extension_names: ext_names.as_ptr(), ..Zero::ZERO };
        // SAFETY: create-info chain lives on the stack for the call.
        vk("vkCreateDevice", unsafe { (ifns.create_device)(pd, &dci, null(), &mut dev.device) })?;
        let (gdpa, d) = (ifns.get_device_proc_addr, dev.device);
        // SAFETY: `d` is the live device and the name is NUL-terminated.
        let get = |n: &CStr| unsafe { gdpa(d, n.as_ptr()) };
        // SAFETY: vkGetDeviceProcAddr returns null or the named device command.
        let (f, c) = unsafe { (VkDeviceFns::load(get), VkCmdFns::load_v11(get)) };
        let (f, c) = f.zip(c).ok_or(FfiError::Backend("Vulkan device entry points missing"))?;
        // SAFETY: as above; VK_KHR_swapchain was enabled when `swap_ext`.
        if swap_ext { dev.sc = unsafe { VkSwapchainFns::load(get) }; }
        dev.fns = Some((f, c));
        // SAFETY: queue 0 of `family` was requested at device creation.
        unsafe { (f.get_device_queue)(d, dev.family, 0, &mut dev.queue) };
        let pci = VkCommandPoolCreateInfo { s_type: 39, flags: 2, queue_family_index: dev.family, ..Zero::ZERO };
        // SAFETY: stack create-info, valid out-pointer.
        vk("vkCreateCommandPool", unsafe { (f.create_command_pool)(d, &pci, null(), &mut dev.pool) })?;
        let mut cmds = [null_mut(); 1 + FRAMES_IN_FLIGHT];
        let cai = VkCommandBufferAllocateInfo { s_type: 40, command_pool: dev.pool, level: 0, command_buffer_count: cmds.len() as u32, ..Zero::ZERO };
        // SAFETY: `cmds` has one slot per requested command buffer from the live pool.
        vk("vkAllocateCommandBuffers", unsafe { (f.allocate_command_buffers)(d, &cai, cmds.as_mut_ptr()) })?;
        dev.cmd = cmds[0];
        for (slot, cmd) in dev.slots.iter_mut().zip(&cmds[1..]) { slot.cmd = *cmd; }
        for fence in [&mut dev.fence].into_iter().chain(dev.slots.iter_mut().map(|s| &mut s.fence)) {
            // SAFETY: unsignalled fence create-info on the stack.
            vk("vkCreateFence", unsafe { (f.create_fence)(d, &VkFenceCreateInfo { s_type: 8, ..Zero::ZERO }, null(), fence) })?;
        }
        dev.create_pipelines(&f)?;
        let bits = fams.get(dev.family as usize).map_or(0, |q| q.timestamp_valid_bits);
        if bits > 0 && period > 0.0 {
            let qci = VkQueryPoolCreateInfo { s_type: 11, query_type: 2, query_count: 2 * FRAMES_IN_FLIGHT as u32, ..Zero::ZERO };
            // SAFETY: stack create-info (two timestamp queries per slot), valid out-pointer.
            vk("vkCreateQueryPool", unsafe { (f.create_query_pool)(d, &qci, null(), &mut dev.timer.0) })?;
            dev.timer = (dev.timer.0, f64::from(period), if bits >= 64 { u64::MAX } else { (1 << bits) - 1 }, None);
        }
        // 1x1 zero stand-ins bound while GLYPH_CURVES / COLOR_RAMP (or the bloom) are absent; R16F GPU glyph atlas.
        // Batch all three layout transitions and clears into a single queue submit at startup.
        let gside = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
        dev.dummies[0] = dev.create_image(&f, 1, 1, vk_format(AtlasFormat::Rgba32Float), 0x2 | 0x4)?;
        dev.dummies[1] = dev.create_image(&f, 1, 1, TARGET_FORMAT, 0x2 | 0x4)?;
        dev.glyph_atlas = dev.create_image(&f, gside, gside, 76, 0x2 | 0x4 | 0x10)?;
        let init_imgs = [dev.dummies[0].image, dev.dummies[1].image, dev.glyph_atlas.image];
        dev.submit([0; 2], |_, f, c, cmd| {
            for img in init_imgs {
                image_barrier(c, cmd, img, [L_UNDEFINED, L_TRANSFER_DST], [0, A_TRANSFER_WRITE], [S_TOP, S_TRANSFER]);
                // SAFETY: recording buffer; image in TRANSFER_DST layout; stack colour and range.
                unsafe { (f.cmd_clear_color_image)(cmd, img, L_TRANSFER_DST, &[0.0; 4], 1, &COLOR_RANGE) };
                image_barrier(c, cmd, img, [L_TRANSFER_DST, L_SHADER_READ], [A_TRANSFER_WRITE, A_SHADER_READ], [S_TRANSFER, S_FRAGMENT]);
            }
            Ok(())
        })?;
        Ok(dev)
    }

    fn fns(&self) -> Result<(VkDeviceFns, VkCmdFns), FfiError> { self.fns.ok_or(FfiError::Backend("Vulkan device not initialised")) }
    #[must_use] pub const fn adapter(&self) -> &AdapterInfo { &self.adapter }
    #[must_use] pub fn adapter_name(&self) -> &str { &self.adapter.name }
    #[must_use] pub fn adapter_driver_version(&self) -> &str { &self.adapter.driver_name }
    #[must_use] pub fn adapter_memory_mb(&self) -> (u64, u64) {
        (self.adapter.vram_bytes / (1024 * 1024), self.shared_mem_bytes / (1024 * 1024))
    }
    #[must_use] pub fn adapter_pci_ids(&self) -> (u32, u32) { (self.adapter.vendor_id, self.adapter.device_id) }
    #[must_use] pub fn swapchain_mode_name(&self) -> &'static str {
        match self.swapchain.as_ref() {
            Some(s) if s.handle != 0 => match s.present_mode {
                0 => "Vulkan/Immediate",
                1 => "Vulkan/Mailbox",
                2 => "Vulkan/Fifo",
                3 => "Vulkan/FifoRelaxed",
                _ => "Vulkan/Swapchain",
            },
            Some(_) => "Vulkan/Minimized",
            None => "Vulkan/Offscreen",
        }
    }
    #[must_use] pub fn tier_label(&self) -> &'static str {
        match self.adapter.device_type { DeviceType::DiscreteGpu => "Vulkan Discrete GPU", DeviceType::IntegratedGpu => "Vulkan Integrated GPU", DeviceType::VirtualGpu => "Vulkan Virtual GPU", DeviceType::Cpu => "Vulkan Software GPU", _ => "Vulkan Hardware GPU" }
    }
    #[must_use] pub fn target_extent(&self) -> Option<[u32; 2]> { self.target.map(|(e, _)| e) }
    /// GPU time (first command to last) of the newest [`Self::execute`] frame the device has finished, from
    /// timestamp queries; `None` when the queue has no timestamps. [`Self::finish`] makes it the last frame.
    #[must_use] pub fn last_gpu_ns(&self) -> Option<u64> { self.timer.3.map(|(_, ns)| ns) }
    /// Waits until every frame in flight has finished.
    pub fn finish(&mut self) -> Result<(), FfiError> { (0..FRAMES_IN_FLIGHT).try_for_each(|k| self.wait_slot(k)) }

    fn fence_timeout_ns(&self) -> u64 {
        if self.adapter.device_type == DeviceType::Cpu { SOFTWARE_FENCE_TIMEOUT_NS } else { FENCE_TIMEOUT_NS }
    }

    /// Waits for frame slot `k` (if it was submitted), resets its fence, and reads its timestamps.
    fn wait_slot(&mut self, k: usize) -> Result<(), FfiError> {
        let (f, _) = self.fns()?;
        let Some(&Slot { fence, frame, .. }) = self.slots.get(k) else { return Ok(()) };
        if frame == 0 { return Ok(()); }
        // SAFETY: the slot's fence was submitted with its frame.
        vk("vkWaitForFences", unsafe { (f.wait_for_fences)(self.device, 1, &fence, 1, self.fence_timeout_ns()) })?;
        // SAFETY: the fence is signalled and no longer in use.
        vk("vkResetFences", unsafe { (f.reset_fences)(self.device, 1, &fence) })?;
        self.slots[k].frame = 0;
        // One queue: frames finish in submission order, so every frame up to `frame` is done.
        self.done = self.done.max(frame);
        while let Some(i) = self.graveyard.iter().position(|&(last, _)| last <= self.done) { let (_, img) = self.graveyard.swap_remove(i); self.release(&f, img); }
        let (pool, period, mask, last) = self.timer;
        let mut ticks = [0u64; 2];
        // SAFETY: the finished submit wrote the slot's two queries; `ticks` holds two 64-bit results (flag 0x1).
        let r = if pool == 0 { 1 } else { unsafe { (f.get_query_results)(self.device, pool, 2 * k as u32, 2, 16, ticks.as_mut_ptr().cast(), 8, 0x1) } };
        let span = (ticks[1] & mask).wrapping_sub(ticks[0] & mask) & mask;
        if r == VK_SUCCESS && last.is_none_or(|(n, _)| n < frame) { self.timer.3 = Some((frame, (span as f64 * period).round() as u64)); }
        Ok(())
    }
    /// Registered atlas images (for descriptor binding by the caller).
    #[must_use] pub fn atlases(&self) -> &[(AtlasTextureDesc, VulkanImage)] { &self.atlases }
    /// Whether `VK_KHR_surface` + `VK_KHR_swapchain` are enabled (surfaces can be attached).
    #[must_use] pub const fn supports_presentation(&self) -> bool { self.wsi.is_some() && self.sc.is_some() }
    /// Whether `VK_KHR_xcb_surface` + `VK_KHR_swapchain` are enabled.
    #[must_use] pub const fn supports_xcb_surface(&self) -> bool { self.wsi.is_some() && self.sc.is_some() && self.xcb.is_some() }
    /// Number of cached Vulkan 1.1 `VkRenderPass` handles on this device.
    #[must_use] pub fn cached_render_pass_count(&self) -> usize { self.rp_cache.borrow().pass_count() }
    /// Number of cached Vulkan 1.1 `VkFramebuffer` handles on this device.
    #[must_use] pub fn cached_framebuffer_count(&self) -> usize { self.rp_cache.borrow().framebuffer_count() }
    /// Queues a GPU glyph-atlas bake pass `(first_prim, count, clear_atlas)` for the next [`Self::execute`].
    pub fn set_glyph_bake(&mut self, bake: Option<(u32, u32, bool)>) { self.glyph_bake = bake; }

    /// Tells the next [`Self::execute`] whether any primitive carries a clip chain (bit 1) or gradient stroke (bit 2).
    pub fn set_frame_spec(&mut self, has_clip: bool, has_stroke_grad: bool) {
        self.frame_spec = (u32::from(has_clip) << 1) | (u32::from(has_stroke_grad) << 2);
    }

    /// Supplies individual partial-damage tiles for multi-rect direct present copies (e.g. L-shaped resize edges).
    pub fn set_damage_tiles(&mut self, tiles: &[[u32; 4]]) {
        let n = tiles.len().min(self.damage_tiles.len());
        self.damage_tiles[..n].copy_from_slice(&tiles[..n]);
        self.damage_tiles_len = n;
    }
    /// Enables (or with `None` disables) the offscreen post chain; an attached surface always presents.
    pub fn set_present_config(&mut self, config: Option<PresentConfig>) { if self.config != config { self.ages.invalidate(); } self.config = config; }

    fn builtin_spv(idx: usize) -> Result<&'static [u32], FfiError> {
        static BUILTIN_SPV: [std::sync::OnceLock<Result<Vec<u32>, FfiError>>; 6] = [const { std::sync::OnceLock::new() }; 6];
        BUILTIN_SPV[idx]
            .get_or_init(|| assemble_spirv(SPIRV_SHADERS[idx].1))
            .as_deref()
            .map_err(Clone::clone)
    }

    /// Lazily assembles (once per process) and creates the built-in `VkShaderModule` for `SPIRV_SHADERS[idx]`.
    fn builtin_module(&mut self, idx: usize) -> Result<VkHandle, FfiError> {
        if self.modules[idx] != 0 { return Ok(self.modules[idx]); }
        let spv = Self::builtin_spv(idx)?;
        let (f, _) = self.fns()?;
        let ci = VkShaderModuleCreateInfo { s_type: 16, code_size: spv.len() * 4, p_code: spv.as_ptr(), ..Zero::ZERO };
        let mut module = 0;
        // SAFETY: `spv` is a static word-aligned SPIR-V module that outlives the call.
        vk("vkCreateShaderModule", unsafe { (f.create_shader_module)(self.device, &ci, null(), &mut module) })?;
        self.modules[idx] = module;
        Ok(module)
    }

    /// Creates descriptor layouts, descriptor sets, pipeline layouts, and loads the on-disk `VkPipelineCache`.
    /// Built-in shader modules and graphics pipelines are compiled lazily on first use (ported from zgui's
    /// `Pipelines::new`, `crates/zgui-render-wgpu/src/pipeline/mod.rs:24-27`), so cold first-open only pays
    /// for the exact `(format, spec)` pipelines the first frame actually binds.
    fn create_pipelines(&mut self, f: &VkDeviceFns) -> Result<(), FfiError> {
        let d = self.device;
        let sci = VkSamplerCreateInfo { s_type: 31, mag_filter: 1, min_filter: 1, address_modes: [2; 3], ..Zero::ZERO };
        // SAFETY: stack create-info (linear, clamp-to-edge, single mip), valid out-pointer.
        vk("vkCreateSampler", unsafe { (f.create_sampler)(d, &sci, null(), &mut self.sampler) })?;
        let binding = |binding, descriptor_type, stage_flags| VkDescriptorSetLayoutBinding { binding, descriptor_type, descriptor_count: 1, stage_flags, p_immutable_samplers: null() };
        let quad = [binding(0, D_STORAGE, 0x11), binding(1, D_STORAGE, 0x11), binding(2, D_IMAGE, 0x10), binding(3, D_IMAGE, 0x10), binding(4, D_IMAGE, 0x10), binding(5, D_IMAGE, 0x10), binding(6, D_STORAGE, 0x11), binding(7, D_IMAGE, 0x10), binding(8, D_IMAGE, 0x10)];
        let post = [binding(0, D_IMAGE, 0x10), binding(1, D_IMAGE, 0x10), binding(2, D_STORAGE, 0x10), binding(3, D_IMAGE, 0x10)];
        for (bindings, out) in [(&quad[..], &mut self.set_layout), (&post[..], &mut self.post_layouts[0])] {
            let lci = VkDescriptorSetLayoutCreateInfo { s_type: 32, binding_count: bindings.len() as u32, p_bindings: bindings.as_ptr(), ..Zero::ZERO };
            // SAFETY: the binding array outlives the call; valid out-pointer.
            vk("vkCreateDescriptorSetLayout", unsafe { (f.create_set_layout)(d, &lci, null(), out) })?;
        }
        const F: u32 = FRAMES_IN_FLIGHT as u32;
        let sizes = [VkDescriptorPoolSize { descriptor_type: D_STORAGE, descriptor_count: (3 + 7) * F }, VkDescriptorPoolSize { descriptor_type: D_IMAGE, descriptor_count: (6 + 3 * 7) * F }];
        let pci = VkDescriptorPoolCreateInfo { s_type: 33, max_sets: 8 * F, pool_size_count: 2, p_pool_sizes: sizes.as_ptr(), ..Zero::ZERO };
        // SAFETY: the size array outlives the call; valid out-pointer.
        vk("vkCreateDescriptorPool", unsafe { (f.create_descriptor_pool)(d, &pci, null(), &mut self.pool_desc) })?;
        let (post_set_layouts, quad_layouts) = ([self.post_layouts[0]; 7 * FRAMES_IN_FLIGHT], [self.set_layout; FRAMES_IN_FLIGHT]);
        let (mut quad_sets, mut post_sets) = ([0; FRAMES_IN_FLIGHT], [0; 7 * FRAMES_IN_FLIGHT]);
        for (layouts, out) in [(&quad_layouts[..], &mut quad_sets[..]), (&post_set_layouts[..], &mut post_sets[..])] {
            let ai = VkDescriptorSetAllocateInfo { s_type: 34, p_next: null(), descriptor_pool: self.pool_desc, descriptor_set_count: layouts.len() as u32, p_set_layouts: layouts.as_ptr() };
            // SAFETY: `out` has one slot per layout; the pool is sized for exactly these sets.
            vk("vkAllocateDescriptorSets", unsafe { (f.allocate_descriptor_sets)(d, &ai, out.as_mut_ptr()) })?;
        }
        for ((slot, set), post) in self.slots.iter_mut().zip(quad_sets).zip(post_sets.as_chunks::<7>().0) { (slot.set, slot.post) = (set, *post); }
        for (set_layout, push, out) in [(self.set_layout, VkPushConstantRange { stage_flags: PUSH_STAGES, offset: 0, size: 16 }, &mut self.layout),
            (self.post_layouts[0], VkPushConstantRange { stage_flags: 0x10, offset: 0, size: 32 }, &mut self.post_layouts[1])] {
            let plci = VkPipelineLayoutCreateInfo { s_type: 30, set_layout_count: 1, p_set_layouts: ptr::from_ref(&set_layout).cast(), push_constant_range_count: 1, p_push_constant_ranges: ptr::from_ref(&push).cast(), ..Zero::ZERO };
            // SAFETY: set layout and push range live for the call; valid out-pointer.
            vk("vkCreatePipelineLayout", unsafe { (f.create_pipeline_layout)(d, &plci, null(), out) })?;
        }
        let initial = self.pipeline_cache_path.as_ref().and_then(|p| std::fs::read(p).ok()).filter(|b| b.len() <= (64 << 20)).unwrap_or_default();
        let pcci = VkPipelineCacheCreateInfo { s_type: 17, p_next: null(), flags: 0, initial_data_size: initial.len(), p_initial_data: if initial.is_empty() { null() } else { initial.as_ptr().cast() } };
        // SAFETY: stack create-info; `initial` outlives the call and the driver validates its own header/UUID.
        vk("vkCreatePipelineCache", unsafe { (f.create_pipeline_cache)(d, &pcci, null(), &mut self.pipeline_cache) })?;
        self.pipeline_cache_loaded_bytes = initial.len();
        Ok(())
    }

    /// Number of graphics pipelines compiled on this device so far.
    #[must_use]
    pub fn compiled_pipeline_count(&self) -> usize {
        self.quad_pipes.len()
            + self.stroke_pipes.len()
            + usize::from(self.stroke_cov_pipe != 0)
            + self.post_pipes.iter().filter(|&&p| p != 0).count()
            + usize::from(self.glyph_bake_pipe != 0)
            + self.post.present_pipes.len()
            + self.blended_pipes.len()
            + self.effect_shaders.len()
    }

    /// Bytes loaded from the on-disk `VkPipelineCache` at device startup (`0` on a cold cache).
    #[inline] #[must_use] pub const fn pipeline_cache_loaded_bytes(&self) -> usize { self.pipeline_cache_loaded_bytes }

    /// Current serialized size (bytes) of the live `VkPipelineCache`.
    #[must_use]
    pub fn pipeline_cache_bytes(&self) -> usize {
        if self.pipeline_cache == 0 { return 0; }
        let Ok((f, _)) = self.fns() else { return 0; };
        let mut size = 0usize;
        // SAFETY: live device & pipeline cache; null data queries serialized byte length.
        if unsafe { (f.get_pipeline_cache_data)(self.device, self.pipeline_cache, &mut size, null_mut()) } == VK_SUCCESS { size } else { 0 }
    }

    /// Pre-compiles custom fragment shaders into the `VkPipelineCache` and persists it to disk so the
    /// first frame using those shaders does not stall on PSO compilation.
    pub fn warm_shaders(&mut self, shaders: &[(u64, &[u32])]) -> Result<(), FfiError> {
        for &(id, words) in shaders {
            self.blend_pipe(Some((id, words)), TARGET_FORMAT, crate::BlendMode::SrcOver, false, false, false)?;
        }
        if let Ok((f, _)) = self.fns() { self.save_pipeline_cache(&f); }
        Ok(())
    }

    fn save_pipeline_cache(&self, f: &VkDeviceFns) {
        if self.pipeline_cache == 0 || !self.pipeline_cache_dirty.get() { return; }
        let Some(path) = self.pipeline_cache_path.as_ref() else { return; };
        let mut size = 0usize;
        // SAFETY: live device & pipeline cache; null pointer queries size.
        if unsafe { (f.get_pipeline_cache_data)(self.device, self.pipeline_cache, &mut size, null_mut()) } != VK_SUCCESS || size == 0 { return; }
        if self.pipeline_cache_loaded_bytes > 0 && size == self.pipeline_cache_loaded_bytes {
            self.pipeline_cache_dirty.set(false);
            return;
        }
        let mut data = vec![0u8; size];
        // SAFETY: `data` has `size` writable bytes; driver writes up to `size` bytes and updates `size`.
        let r = unsafe { (f.get_pipeline_cache_data)(self.device, self.pipeline_cache, &mut size, data.as_mut_ptr()) };
        if r != VK_SUCCESS && r != VK_INCOMPLETE { return; }
        data.truncate(size);
        if data.is_empty() { return; }
        if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
        let tmp = unique_cache_tmp_path(path);
        if std::fs::write(&tmp, &data).is_ok() {
            if std::fs::rename(&tmp, path).is_err() { let _ = std::fs::remove_file(&tmp); }
            else { self.pipeline_cache_dirty.set(false); }
        }
    }

    /// Custom effect pipelines (`post.vert` + user effect SPIR-V, `post_layouts[1]`, opaque), cached by shader id.
    fn effect_pipes(&mut self, shaders: &[GpuShader<'_>], out: &mut Vec<VkPipeline>) -> Result<(), FfiError> {
        out.clear();
        for sh in shaders {
            let (id, words) = (sh.id, sh.spirv);
            if let Some(&(_, _, pipe)) = self.effect_shaders.iter().find(|s| s.0 == id) { out.push(pipe); continue; }
            let (f, _) = self.fns()?;
            let ci = VkShaderModuleCreateInfo { s_type: 16, code_size: words.len() * 4, p_code: words.as_ptr(), ..Zero::ZERO };
            let mut module = 0;
            let bad = |_| FfiError::Backend("custom effect shader rejected by the driver");
            // SAFETY: `words` is a word-aligned SPIR-V module that outlives the call.
            vk("vkCreateShaderModule", unsafe { (f.create_shader_module)(self.device, &ci, null(), &mut module) }).map_err(bad)?;
            let post_vert = self.builtin_module(2)?;
            let pipe = match self.graphics_pipeline(&f, [post_vert, module], self.post_layouts[1], TARGET_FORMAT, None, 0) {
                Ok(p) => p,
                Err(e) => {
                    // SAFETY: live unused module on this device.
                    unsafe { (f.destroy_shader_module)(self.device, module, null()) };
                    return Err(bad(e));
                }
            };
            self.effect_shaders.push((id, module, pipe));
            out.push(pipe);
        }
        Ok(())
    }

    fn shader_module(&mut self, id: u64, words: &[u32]) -> Result<VkHandle, FfiError> {
        if let Some(&(_, m)) = self.shader_modules.iter().find(|s| s.0 == id) { return Ok(m); }
        let (f, _) = self.fns()?;
        let ci = VkShaderModuleCreateInfo { s_type: 16, code_size: words.len() * 4, p_code: words.as_ptr(), ..Zero::ZERO };
        let mut module = 0;
        let bad = |_| FfiError::Backend("custom shader rejected by the driver");
        // SAFETY: `words` is a word-aligned SPIR-V module (morf-shade output) that outlives the call.
        vk("vkCreateShaderModule", unsafe { (f.create_shader_module)(self.device, &ci, null(), &mut module) }).map_err(bad)?;
        self.shader_modules.push((id, module));
        Ok(module)
    }

    /// Pipeline cached by `(shader_id, format, BlendMode, uncovered_pass, clip)` (`shader == None` = built-in `quad.frag`).
    fn blend_pipe(&mut self, shader: Option<(u64, &[u32])>, format: u32, blend: crate::BlendMode, uncovered: bool, ldr: bool, has_clip: bool) -> Result<VkPipeline, FfiError> {
        let shader_id = shader.map_or(0, |(id, _)| id);
        let clip = has_clip && shader.is_none();
        if shader.is_none() && blend == crate::BlendMode::SrcOver && !uncovered {
            return self.quad_pipe(format, u32::from(ldr) | (u32::from(clip) << 1));
        }
        if let Some(&(_, _, _, _, _, pipe)) = self.blended_pipes.iter().find(|p| p.0 == shader_id && p.1 == format && p.2 == blend && p.3 == uncovered && p.4 == clip) { return Ok(pipe); }
        let vert = self.builtin_module(0)?;
        let frag = match shader { Some((id, w)) => self.shader_module(id, w)?, None => self.builtin_module(1)? };
        let (f, _) = self.fns()?;
        let bad = |_| FfiError::Backend("custom shader rejected by the driver");
        let spec = if shader.is_none() { u32::from(ldr) | (u32::from(clip) << 1) } else { 0 };
        let pipe = self.graphics_pipeline_att(&f, [vert, frag], self.layout, format, blend_attachment(blend, uncovered), spec).map_err(bad)?;
        self.blended_pipes.push((shader_id, format, blend, uncovered, clip, pipe));
        Ok(pipe)
    }

    /// Prepares the default quad pipeline and every `(slot, BlendMode)` pipeline `stream` binds, keyed by
    /// `(shader_id, format, BlendMode)` (plus Visage's `kMultiplyUncovered` pass-2 pipeline for `Multiply`).
    fn prepare_frame_pipes(&mut self, first: VkPipeline, (format, ldr, has_clip): (u32, bool, bool), stream: &crate::CommandStream<'_>, shaders: &[GpuShader<'_>], out: &mut Vec<VkPipeline>, out_blends: &mut Vec<(Option<u32>, crate::BlendMode, VkPipeline, VkPipeline)>) -> Result<(), FfiError> {
        out.clear();
        out.push(first);
        out_blends.clear();
        for &cmd in stream.commands() {
            let crate::GpuCommand::BindShader(slot, blend) = cmd else { continue };
            if out_blends.iter().any(|e| e.0 == slot && e.1 == blend) { continue; }
            let shader = match slot {
                None => None,
                Some(s) => {
                    let &GpuShader { id, spirv: w, .. } = shaders.get(s as usize).ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?;
                    Some((id, w))
                }
            };
            let p1 = self.blend_pipe(shader, format, blend, false, ldr, has_clip)?;
            let p2 = if blend == crate::BlendMode::Multiply { self.blend_pipe(shader, format, blend, true, ldr, has_clip)? } else { 0 };
            out_blends.push((slot, blend, p1, p2));
        }
        Ok(())
    }

    /// Pipeline over the vertex and fragment `modules` rendering to `format`; `blend` is `(src, dst, op)` for
    /// colour and alpha (`op` = 0 ADD, 4 MAX; `None` disables blending).
    /// `spec_flags` sets fragment specialization constants: bit 0 = `LDR` (dither), bit 1 = `CLIP` (clip chain + discard).
    fn graphics_pipeline(&self, f: &VkDeviceFns, modules: [VkHandle; 2], layout: VkHandle, format: u32, blend: Option<(u32, u32, u32)>, spec_flags: u32) -> Result<VkPipeline, FfiError> {
        let (src, dst, op) = blend.unwrap_or((1, 0, 0));
        let att = VkPipelineColorBlendAttachmentState { blend_enable: u32::from(blend.is_some()), src_color_blend_factor: src, dst_color_blend_factor: dst, color_blend_op: op, src_alpha_blend_factor: src, dst_alpha_blend_factor: dst, alpha_blend_op: op, color_write_mask: 0xf };
        self.graphics_pipeline_att(f, modules, layout, format, att, spec_flags)
    }

    fn graphics_pipeline_att(&self, f: &VkDeviceFns, modules: [VkHandle; 2], layout: VkHandle, format: u32, att: VkPipelineColorBlendAttachmentState, spec_flags: u32) -> Result<VkPipeline, FfiError> {
        let render_pass = self.rp_cache.borrow_mut().get_or_create_pass(self.device, f, format, 0)?;
        let pipe = create_graphics_pipeline_raw(self.device, f, self.pipeline_cache, modules, layout, render_pass, att, spec_flags)?;
        self.pipeline_cache_dirty.set(true);
        Ok(pipe)
    }

    /// Lazily ensures only the built-in pipelines this frame will actually bind, assembling missing SPIR-V
    /// modules and compiling ≥2 missing pipelines in parallel via `std::thread::scope` (fast path: 0 threads).
    #[allow(clippy::too_many_arguments)]
    fn ensure_frame_pipes(
        &mut self, format: u32, quad_spec: u32, stroke_spec: u32,
        need_stroke: bool, need_stroke_cov: bool, need_glyph: bool, need_bloom: bool, need_fx: bool,
    ) -> Result<(VkPipeline, VkPipeline, VkPipeline), FfiError> {
        let mut first = self.quad_pipes.iter().find(|&&(f, s, _)| f == format && s == quad_spec).map_or(0, |&(_, _, p)| p);
        let mut stroke_direct = if need_stroke { self.stroke_pipes.iter().find(|&&(f, s, _)| f == format && s == stroke_spec).map_or(0, |&(_, _, p)| p) } else { 0 };
        let mut stroke_cov = if need_stroke_cov { self.stroke_cov_pipe } else { 0 };

        #[derive(Clone, Copy)]
        enum SlotKind { Quad, Stroke, StrokeCov, GlyphBake, Post(usize) }
        #[derive(Clone, Copy)]
        struct Job { kind: SlotKind, mods: [usize; 2], layout: VkHandle, format: u32, render_pass: VkHandle, blend: Option<(u32, u32, u32)>, spec: u32 }

        let mut jobs = [None; 7];
        let mut n = 0usize;
        let mut push = |job: Job| { jobs[n] = Some(job); n += 1; };
        if first == 0 { push(Job { kind: SlotKind::Quad, mods: [0, 1], layout: self.layout, format, render_pass: 0, blend: Some((1, 7, 0)), spec: quad_spec }); }
        if need_stroke && stroke_direct == 0 { push(Job { kind: SlotKind::Stroke, mods: [4, 5], layout: self.layout, format, render_pass: 0, blend: Some((1, 7, 0)), spec: stroke_spec }); }
        if need_stroke_cov && stroke_cov == 0 { push(Job { kind: SlotKind::StrokeCov, mods: [4, 5], layout: self.layout, format: TARGET_FORMAT, render_pass: 0, blend: Some((1, 1, 4)), spec: 0 }); }
        if need_glyph && self.glyph_bake_pipe == 0 { push(Job { kind: SlotKind::GlyphBake, mods: [0, 1], layout: self.layout, format: 76, render_pass: 0, blend: None, spec: 0 }); }
        if (need_bloom || need_fx) && self.post_pipes[0] == 0 { push(Job { kind: SlotKind::Post(0), mods: [2, 3], layout: self.post_layouts[1], format: TARGET_FORMAT, render_pass: 0, blend: None, spec: 0 }); }
        if (need_bloom || need_fx) && self.post_pipes[1] == 0 { push(Job { kind: SlotKind::Post(1), mods: [2, 3], layout: self.post_layouts[1], format: TARGET_FORMAT, render_pass: 0, blend: Some((1, 1, 0)), spec: 0 }); }
        if need_fx && self.post_pipes[2] == 0 { push(Job { kind: SlotKind::Post(2), mods: [2, 3], layout: self.post_layouts[1], format: TARGET_FORMAT, render_pass: 0, blend: Some((1, 7, 0)), spec: 0 }); }
        if n == 0 { return Ok((first, stroke_direct, stroke_cov)); }

        // Assemble any missing built-in SPIR-V modules in parallel, then create their VkShaderModules.
        let mut mod_mask = 0u8;
        for j in jobs[..n].iter().flatten() { mod_mask |= (1 << j.mods[0]) | (1 << j.mods[1]); }
        let mut missing_mods = [0usize; 6];
        let mut mn = 0usize;
        for (idx, &module) in self.modules.iter().enumerate() {
            if (mod_mask & (1 << idx)) != 0 && module == 0 { missing_mods[mn] = idx; mn += 1; }
        }
        if mn >= 2 {
            let mut spv_res: [Option<Result<&'static [u32], FfiError>>; 6] = [const { None }; 6];
            std::thread::scope(|s| {
                for (&idx, out) in missing_mods[..mn].iter().zip(&mut spv_res[..mn]) {
                    s.spawn(move || { *out = Some(Self::builtin_spv(idx)); });
                }
            });
            for res in spv_res[..mn].iter().flatten() { let _ = res.as_ref().map_err(Clone::clone)?; }
        }
        for &idx in &missing_mods[..mn] { self.builtin_module(idx)?; }

        let (f, _) = self.fns()?;
        // Resolve every compatible Vulkan 1.1 `VkRenderPass` on the calling thread before spawning workers.
        for job in jobs[..n].iter_mut().flatten() {
            job.render_pass = self.rp_cache.borrow_mut().get_or_create_pass(self.device, &f, job.format, 0)?;
        }
        let dev_addr = self.device as usize;
        let cache = self.pipeline_cache;
        let mods = self.modules;
        let mut results: [Option<Result<VkPipeline, FfiError>>; 7] = [const { None }; 7];
        let compile = |j: Job| -> Result<VkPipeline, FfiError> {
            let (src, dst, op) = j.blend.unwrap_or((1, 0, 0));
            let att = VkPipelineColorBlendAttachmentState { blend_enable: u32::from(j.blend.is_some()), src_color_blend_factor: src, dst_color_blend_factor: dst, color_blend_op: op, src_alpha_blend_factor: src, dst_alpha_blend_factor: dst, alpha_blend_op: op, color_write_mask: 0xf };
            create_graphics_pipeline_raw(dev_addr as VkDevice, &f, cache, [mods[j.mods[0]], mods[j.mods[1]]], j.layout, j.render_pass, att, j.spec)
        };
        if n == 1 {
            if let Some(job) = jobs[0] { results[0] = Some(compile(job)); }
        } else {
            // Vulkan 1.1 §10.6: `vkCreateGraphicsPipelines` is thread-safe on `VkDevice` and on a
            // `VkPipelineCache` created with `flags == 0` (internally synchronized).
            std::thread::scope(|s| {
                for (&j, out) in jobs[..n].iter().zip(&mut results[..n]) {
                    if let Some(job) = j { s.spawn(move || { *out = Some(compile(job)); }); }
                }
            });
        }
        let mut first_err = None;
        for res in results[..n].iter().flatten() {
            if let Err(e) = res && first_err.is_none() { first_err = Some(*e); }
        }
        if let Some(err) = first_err {
            for res in results[..n].iter().flatten() {
                if let Ok(p) = *res && p != 0 {
                    // SAFETY: newly created pipeline on this device that is never exposed.
                    unsafe { (f.destroy_pipeline)(self.device, p, null()) };
                }
            }
            return Err(err);
        }
        self.pipeline_cache_dirty.set(true);
        for (&j, &res) in jobs[..n].iter().zip(&results[..n]) {
            let (Some(job), Some(Ok(pipe))) = (j, res) else { continue; };
            match job.kind {
                SlotKind::Quad => { self.quad_pipes.push((format, quad_spec, pipe)); first = pipe; }
                SlotKind::Stroke => { self.stroke_pipes.push((format, stroke_spec, pipe)); stroke_direct = pipe; }
                SlotKind::StrokeCov => { self.stroke_cov_pipe = pipe; stroke_cov = pipe; }
                SlotKind::GlyphBake => { self.glyph_bake_pipe = pipe; }
                SlotKind::Post(i) => { self.post_pipes[i] = pipe; }
            }
        }
        Ok((first, stroke_direct, stroke_cov))
    }

    fn memory_type(&self, bits: u32, flags: u32) -> Result<u32, FfiError> {
        (0..self.mem.memory_type_count.min(32)).find(|&i| bits & (1 << i) != 0 && self.mem.memory_types[i as usize].property_flags & flags == flags).ok_or(FfiError::Backend("no compatible Vulkan memory type"))
    }

    fn allocate(&self, f: &VkDeviceFns, req: VkMemoryRequirements, flags: u32) -> Result<VkHandle, FfiError> {
        let info = VkMemoryAllocateInfo { s_type: 5, p_next: null(), allocation_size: req.size, memory_type_index: self.memory_type(req.memory_type_bits, flags)? };
        let mut m = 0;
        // SAFETY: stack allocate-info, valid out-pointer.
        vk("vkAllocateMemory", unsafe { (f.allocate_memory)(self.device, &info, null(), &mut m) })?;
        Ok(m)
    }

    fn destroy_image(&self, f: &VkDeviceFns, img: VulkanImage) {
        if img.view != 0 {
            self.rp_cache.borrow_mut().destroy_view_fbs(self.device, f, img.view);
        }
        // SAFETY: each non-zero handle belongs to this device, is idle (callers drain the frames in flight
        // first), and is destroyed once.
        unsafe {
            if img.view != 0 { (f.destroy_image_view)(self.device, img.view, null()); }
            if img.image != 0 { (f.destroy_image)(self.device, img.image, null()); }
            if img.memory != 0 { (f.free_memory)(self.device, img.memory, null()); }
        }
    }

    fn image_view(&self, f: &VkDeviceFns, image: VkImage, format: u32) -> Result<VkHandle, FfiError> {
        let vci = VkImageViewCreateInfo { s_type: 15, image, view_type: 1, format, subresource_range: COLOR_RANGE, ..Zero::ZERO };
        let mut view = 0;
        // SAFETY: stack create-info for a live image of this device; valid out-pointer.
        vk("vkCreateImageView", unsafe { (f.create_image_view)(self.device, &vci, null(), &mut view) })?;
        Ok(view)
    }

    fn create_image(&self, f: &VkDeviceFns, width: u32, height: u32, format: u32, usage: u32) -> Result<VulkanImage, FfiError> { self.create_image_in(f, width, height, format, usage, None) }

    /// [`Self::create_image`] with memory from the recycled blocks (see [`MemoryPool`]).
    fn create_pooled(&mut self, f: &VkDeviceFns, width: u32, height: u32, format: u32, usage: u32) -> Result<VulkanImage, FfiError> {
        let mut pool = core::mem::take(&mut self.recycled);
        let img = self.create_image_in(f, width, height, format, usage, Some(&mut pool));
        self.recycled = pool;
        img
    }

    /// Destroys `img`; memory from the pool goes back to it (the oldest spare beyond [`SPARE_BLOCKS`] is freed).
    fn release(&mut self, f: &VkDeviceFns, img: VulkanImage) {
        if !self.recycled.blocks.iter().any(|b| b.0 == img.memory) { return self.destroy_image(f, img); }
        self.destroy_image(f, VulkanImage { memory: 0, ..img });
        self.recycled.spare.push(img.memory);
        while self.recycled.spare.len() > SPARE_BLOCKS {
            let m = self.recycled.spare.remove(0);
            self.recycled.blocks.retain(|b| b.0 != m);
            // SAFETY: a spare block backs no image and no pending frame; it is freed once.
            unsafe { (f.free_memory)(self.device, m, null()) };
        }
    }

    fn create_image_in(&self, f: &VkDeviceFns, width: u32, height: u32, format: u32, usage: u32, mut pool: Option<&mut MemoryPool>) -> Result<VulkanImage, FfiError> {
        let mut img = VulkanImage::default();
        let mut build = || -> Result<(), FfiError> {
            let ci = VkImageCreateInfo { s_type: 14, image_type: 1, format, extent: VkExtent3D { width, height, depth: 1 }, mip_levels: 1, array_layers: 1, samples: 1, usage, ..Zero::ZERO };
            // SAFETY: stack create-info, valid out-pointer.
            vk("vkCreateImage", unsafe { (f.create_image)(self.device, &ci, null(), &mut img.image) })?;
            let mut req = VkMemoryRequirements::ZERO;
            // SAFETY: live image, valid out-pointer.
            unsafe { (f.image_requirements)(self.device, img.image, &mut req) };
            img.memory = match pool.as_deref_mut() {
                None => self.allocate(f, req, 1)?,
                Some(p) => {
                    // A spare block that fits without wasting more than half of itself, else a new one with headroom
                    // so a growing drag-resize keeps fitting.
                    let fits = |&&(m, size, ty): &&(VkHandle, u64, u32)| p.spare.contains(&m) && size >= req.size && size / 2 <= req.size && req.memory_type_bits & (1 << ty) != 0;
                    match p.blocks.iter().find(fits).map(|b| b.0) {
                        Some(m) => { p.spare.retain(|&s| s != m); m }
                        None => {
                            let ty = self.memory_type(req.memory_type_bits, 1)?;
                            let size = req.size + req.size / 4;
                            let m = self.allocate(f, VkMemoryRequirements { size, memory_type_bits: 1 << ty, ..req }, 1)?;
                            p.blocks.push((m, size, ty));
                            m
                        }
                    }
                }
            };
            // SAFETY: fresh image; the memory holds at least its required size at offset 0 and backs no other image.
            vk("vkBindImageMemory", unsafe { (f.bind_image_memory)(self.device, img.image, img.memory, 0) })?;
            img.view = self.image_view(f, img.image, format)?;
            Ok(())
        };
        match build() {
            Ok(()) => Ok(img),
            Err(e) => {
                if let Some(p) = pool && p.blocks.iter().any(|b| b.0 == img.memory) { p.spare.push(core::mem::take(&mut img.memory)); }
                self.destroy_image(f, img);
                Err(e)
            }
        }
    }

    fn create_device_buffer(&self, f: &VkDeviceFns, capacity: usize, usage: u32) -> Result<VulkanBuffer, FfiError> {
        let mut buffer = 0;
        let ci = VkBufferCreateInfo { s_type: 12, size: capacity as u64, usage, ..Zero::ZERO };
        // SAFETY: stack create-info, valid out-pointer.
        vk("vkCreateBuffer", unsafe { (f.create_buffer)(self.device, &ci, null(), &mut buffer) })?;
        let mut req = VkMemoryRequirements::ZERO;
        // SAFETY: live buffer, valid out-pointer.
        unsafe { (f.buffer_requirements)(self.device, buffer, &mut req) };
        let memory = match self.allocate(f, req, 0x1) {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: fresh buffer created above; freed on error before returning.
                unsafe { (f.destroy_buffer)(self.device, buffer, null()) };
                return Err(e);
            }
        };
        // SAFETY: fresh buffer and DEVICE_LOCAL memory sized by its requirements.
        if let Err(e) = vk("vkBindBufferMemory", unsafe { (f.bind_buffer_memory)(self.device, buffer, memory, 0) }) {
            // SAFETY: fresh handles created above; destroyed once on bind failure.
            unsafe { (f.destroy_buffer)(self.device, buffer, null()); (f.free_memory)(self.device, memory, null()); }
            return Err(e);
        }
        Ok(VulkanBuffer { buffer, memory, capacity })
    }

    fn destroy_buffer(&self, f: &VkDeviceFns, buf: VulkanBuffer) {
        // SAFETY: buffer and memory belong to this device, are idle, and are destroyed once.
        unsafe {
            if buf.buffer != 0 { (f.destroy_buffer)(self.device, buf.buffer, null()); }
            if buf.memory != 0 { (f.free_memory)(self.device, buf.memory, null()); }
        }
    }

    fn destroy_staging(&mut self, f: &VkDeviceFns) {
        // SAFETY: buffer and memory belong to this device, are idle, and are destroyed once; freeing unmaps.
        unsafe {
            if self.staging.buffer != 0 { (f.destroy_buffer)(self.device, self.staging.buffer, null()); }
            if self.staging_memory != 0 { (f.free_memory)(self.device, self.staging_memory, null()); }
        }
        (self.staging, self.staging_memory) = (VulkanStaging { buffer: 0, ptr: null_mut(), ring_capacity: 0, atlas_offset: 0, capacity: 0 }, 0);
        let ring = core::mem::take(&mut self.device_ring);
        self.destroy_buffer(f, ring);
    }

    /// Ensures a mapped staging buffer whose ring region holds `ring_len` bytes plus
    /// `FRAMES_IN_FLIGHT * atlas_slot_bytes` (one disjoint atlas staging slice per in-flight slot, at least
    /// `ATLAS_STAGING_BYTES` and grown dynamically in 4 MiB steps when larger atlas uploads arrive),
    /// and a matching `DEVICE_LOCAL` ring buffer (`device_ring`) that shaders read at bindings 0 and 1.
    fn ensure_staging(&mut self, ring_len: usize, atlas_slot_len: usize) -> Result<(), FfiError> {
        let want_atlas = if atlas_slot_len > self.atlas_slot_bytes {
            atlas_slot_len.next_multiple_of(4 << 20)
        } else {
            self.atlas_slot_bytes.max(ATLAS_STAGING_BYTES)
        };
        if self.staging.buffer != 0 && self.staging.ring_capacity >= ring_len && self.atlas_slot_bytes >= want_atlas {
            return Ok(());
        }
        self.finish()?;
        let (f, _) = self.fns()?;
        let ring_capacity = ring_len.max(self.staging.ring_capacity).next_multiple_of(256);
        self.destroy_staging(&f);
        let atlas_total = want_atlas.checked_mul(FRAMES_IN_FLIGHT).ok_or(FfiError::AtlasStagingFull { required: usize::MAX, capacity: 0 })?;
        let capacity = ring_capacity.checked_add(atlas_total).ok_or(FfiError::AtlasStagingFull { required: usize::MAX, capacity: 0 })?;
        let ci = VkBufferCreateInfo { s_type: 12, size: capacity as u64, usage: 0x1 | 0x2 | 0x20, ..Zero::ZERO };
        // SAFETY: stack create-info, valid out-pointer.
        vk("vkCreateBuffer", unsafe { (f.create_buffer)(self.device, &ci, null(), &mut self.staging.buffer) })?;
        let mut req = VkMemoryRequirements::ZERO;
        // SAFETY: live buffer, valid out-pointer.
        unsafe { (f.buffer_requirements)(self.device, self.staging.buffer, &mut req) };
        self.staging_memory = self.allocate(&f, req, 0x2 | 0x4)?;
        // SAFETY: fresh buffer and host-visible memory sized by its requirements.
        vk("vkBindBufferMemory", unsafe { (f.bind_buffer_memory)(self.device, self.staging.buffer, self.staging_memory, 0) })?;
        let mut mapped: *mut c_void = null_mut();
        // SAFETY: host-visible allocation of at least `capacity` bytes, mapped once for its lifetime.
        vk("vkMapMemory", unsafe { (f.map_memory)(self.device, self.staging_memory, 0, capacity as u64, 0, &mut mapped) })?;
        if mapped.is_null() { return Err(FfiError::Backend("vkMapMemory returned null")); }
        self.atlas_slot_bytes = want_atlas;
        self.staging = VulkanStaging { buffer: self.staging.buffer, ptr: mapped.cast(), ring_capacity, atlas_offset: ring_capacity, capacity };
        // +256 bytes keeps empty-slice descriptor ranges (`range = 16`) in bounds even at `offset == ring_capacity`.
        self.device_ring = self.create_device_buffer(&f, ring_capacity + 256, 0x2 | 0x20)?;
        if self.records_buf.buffer == 0 { self.records_buf = self.create_device_buffer(&f, 256, 0x1 | 0x2 | 0x20)?; }
        Ok(())
    }

    /// Returns a staging view whose `[atlas_offset, capacity)` slice belongs exclusively to `slot`.
    #[inline]
    fn slot_staging(&self, slot: usize) -> VulkanStaging {
        debug_assert!(slot < FRAMES_IN_FLIGHT);
        let base = self.staging.atlas_offset + slot * self.atlas_slot_bytes;
        VulkanStaging { atlas_offset: base, capacity: base + self.atlas_slot_bytes, ..self.staging }
    }

    /// Byte range `[start, end)` of `slot`'s disjoint atlas staging slice inside the staging buffer.
    #[must_use]
    pub fn atlas_staging_slice(&self, slot: usize) -> (usize, usize) {
        let s = self.slot_staging(slot);
        (s.atlas_offset, s.capacity)
    }

    /// Number of frame slots currently submitted and not yet waited on.
    #[must_use]
    pub fn in_flight_slots(&self) -> usize {
        self.slots.iter().filter(|s| s.frame != 0).count()
    }

    /// Ensures the persistent `DEVICE_LOCAL` record arena (binding 6) holds at least `needed_bytes`, copying live
    /// resident bytes on the GPU when growing.
    fn ensure_records(&mut self, needed_bytes: usize) -> Result<(), FfiError> {
        if self.records_buf.buffer != 0 && self.records_buf.capacity >= needed_bytes { return Ok(()); }
        self.finish()?;
        let (f, _) = self.fns()?;
        let new_cap = needed_bytes.max(192 * 1024).next_power_of_two();
        let new_buf = self.create_device_buffer(&f, new_cap, 0x1 | 0x2 | 0x20)?;
        let old = self.records_buf;
        if old.buffer != 0 && self.records_used > 0 {
            let used = self.records_used as u64;
            if let Err(e) = self.submit([0; 2], |_, _, c, cmd| {
                let region = VkBufferCopy { src_offset: 0, dst_offset: 0, size: used };
                // SAFETY: recording buffer; both buffers are live DEVICE_LOCAL buffers of at least `used` bytes.
                unsafe { (c.cmd_copy_buffer)(cmd, old.buffer, new_buf.buffer, 1, &region) };
                Ok(())
            }) {
                self.destroy_buffer(&f, new_buf);
                return Err(e);
            }
        }
        self.records_buf = new_buf;
        self.destroy_buffer(&f, old);
        Ok(())
    }

    /// Drains the frames in flight, then records with `record`, submits, and blocks until it finishes.
    fn submit<R>(&mut self, sems: [VkHandle; 2], record: impl FnOnce(&Self, &VkDeviceFns, &VkCmdFns, VkCommandBuffer) -> Result<R, FfiError>) -> Result<R, FfiError> {
        self.finish()?;
        let (f, _) = self.fns()?;
        let out = self.record_submit(self.cmd, self.fence, sems, S_COLOR_OUT, record)?;
        // SAFETY: the fence was just submitted.
        vk("vkWaitForFences", unsafe { (f.wait_for_fences)(self.device, 1, &self.fence, 1, self.fence_timeout_ns()) })?;
        // SAFETY: the fence is signalled and no longer in use.
        vk("vkResetFences", unsafe { (f.reset_fences)(self.device, 1, &self.fence) })?;
        Ok(out)
    }

    /// Records `cmd` with `record` and submits it with `fence` (waiting on `sems[0]` at `wait_stage` and
    /// signalling `sems[1]`, each when non-zero). `cmd` must be idle; it always leaves the recording state.
    fn record_submit<R>(&self, cmd: VkCommandBuffer, fence: VkHandle, sems: [VkHandle; 2], wait_stage: u32, record: impl FnOnce(&Self, &VkDeviceFns, &VkCmdFns, VkCommandBuffer) -> Result<R, FfiError>) -> Result<R, FfiError> {
        let (f, c) = self.fns()?;
        // SAFETY: the buffer is not pending (its fence was waited on).
        vk("vkResetCommandBuffer", unsafe { (f.reset_command_buffer)(cmd, 0) })?;
        // SAFETY: stack begin-info; ONE_TIME_SUBMIT.
        vk("vkBeginCommandBuffer", unsafe { (f.begin_command_buffer)(cmd, &VkCommandBufferBeginInfo { s_type: 42, flags: 1, ..Zero::ZERO }) })?;
        let out = record(self, &f, &c, cmd);
        // SAFETY: the buffer is in the recording state.
        vk("vkEndCommandBuffer", unsafe { (f.end_command_buffer)(cmd) })?;
        let out = out?;
        let si = VkSubmitInfo { s_type: 4, wait_semaphore_count: u32::from(sems[0] != 0), p_wait_semaphores: &sems[0], p_wait_dst_stage_mask: &wait_stage, command_buffer_count: 1,
            p_command_buffers: &cmd, signal_semaphore_count: u32::from(sems[1] != 0), p_signal_semaphores: &sems[1], ..Zero::ZERO };
        // SAFETY: executable command buffer, unsignalled fence, stack submit-info; semaphores are live.
        vk("vkQueueSubmit", unsafe { (f.queue_submit)(self.queue, 1, &si, fence) })?;
        Ok(out)
    }

    /// Creates a zero-cleared sampled image (plus `usage` bits) resting in `SHADER_READ_ONLY_OPTIMAL`.
    fn cleared_image(&mut self, width: u32, height: u32, format: u32, usage: u32) -> Result<VulkanImage, FfiError> {
        let (f, _) = self.fns()?;
        let img = self.create_image(&f, width, height, format, 0x2 | 0x4 | usage)?;
        let cleared = self.submit([0; 2], |_, f, c, cmd| {
            image_barrier(c, cmd, img.image, [L_UNDEFINED, L_TRANSFER_DST], [0, A_TRANSFER_WRITE], [S_TOP, S_TRANSFER]);
            // SAFETY: recording buffer; image in TRANSFER_DST layout; stack colour and range.
            unsafe { (f.cmd_clear_color_image)(cmd, img.image, L_TRANSFER_DST, &[0.0; 4], 1, &COLOR_RANGE) };
            image_barrier(c, cmd, img.image, [L_TRANSFER_DST, L_SHADER_READ], [A_TRANSFER_WRITE, A_SHADER_READ], [S_TRANSFER, S_FRAGMENT]);
            Ok(())
        });
        match cleared { Ok(()) => Ok(img), Err(e) => { self.destroy_image(&f, img); Err(e) } }
    }

    /// Creates (or replaces, by id) a zero-cleared sampled atlas image in `SHADER_READ_ONLY_OPTIMAL`.
    /// Only compute-designated atlases (`desc.storage == true`) add `VK_IMAGE_USAGE_STORAGE_BIT |
    /// VK_IMAGE_USAGE_TRANSFER_SRC_BIT`, preserving lossless GPU DCC/AFBC on regular UI atlases.
    pub fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
        let extra = if desc.storage && desc.format.supports_storage_image() { 0x1 | 0x8 } else { 0 };
        let img = self.cleared_image(desc.width, desc.height, vk_format(desc.format), extra)?;
        let (f, _) = self.fns()?;
        if let Some(i) = self.atlases.iter().position(|(d, _)| d.id == desc.id) { let (_, old) = self.atlases.swap_remove(i); self.destroy_image(&f, old); }
        self.atlases.push((desc, img));
        Ok(())
    }

    /// Grows the backdrop scratch to hold a `need` window (a colour attachment the quad shader samples).
    fn ensure_blur(&mut self, need: [u32; 2]) -> Result<(), FfiError> {
        let have = self.blur.0;
        if need[0] <= have[0] && need[1] <= have[1] && self.blur.1.image != 0 { return Ok(()); }
        let extent = [need[0].max(have[0]).max(1), need[1].max(have[1]).max(1)];
        let img = self.cleared_image(extent[0], extent[1], TARGET_FORMAT, 0x10)?;
        let old = core::mem::replace(&mut self.blur, (extent, img)).1;
        if old.image != 0 { self.retire(old); }
        Ok(())
    }

    /// Destroys `img` once no frame in flight can use it (now, if none can).
    fn retire(&mut self, img: VulkanImage) {
        if self.frames <= self.done { if let Ok((f, _)) = self.fns() { self.release(&f, img); } } else { self.graveyard.push((self.frames, img)); }
    }

    /// Whether a `viewport` frame draws over the last frame's pixels: once a target exists it keeps them
    /// across any resize ([`Self::ensure_target`]), so only the first frame owes every pixel.
    #[must_use] pub const fn keeps_target(&self, _viewport: [u32; 2]) -> bool { self.target.is_some() }

    /// Sizes the RGBA16F target for `extent`. A viewport that fits the target and covers at least a quarter of
    /// it, without bloom (which samples the whole target), only moves the target's edge. Otherwise a new target
    /// is made (whole 256 px steps past the viewport, or exactly it with bloom) and the next frame copies the old
    /// picture into it, or clears it when there is none; the old one is retired after that frame.
    fn ensure_target(&mut self, extent: [u32; 2], format: u32, bloom: bool) -> Result<(), FfiError> {
        let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), extent.map(u64::from));
        let same = format == self.target_format;
        // Ported from zgui (Apache-2.0, crates/zgui-render-wgpu/src/target/scene_texture.rs `size_class`):
        // round capacity to 256 px steps so interactive resizes reuse the target in place unless bloom is active.
        let fits = same && vw <= cw && vh <= ch && 4 * vw * vh >= cw * ch && (!bloom || self.target_cap == extent);
        if let Some((e, _)) = self.target.as_mut() && fits { *e = extent; return Ok(()); }
        let (f, _) = self.fns()?;
        let cap = if bloom { extent } else { extent.map(|v| v.div_ceil(256).saturating_mul(256)) };
        let img = self.create_pooled(&f, cap[0], cap[1], format, 0x1 | 0x2 | 0x4 | 0x10)?;
        // A target of the other format (or one that was never rendered yet) holds no pixel to preserve.
        match self.target.replace((extent, img)) {
            Some(old) if same && !self.fresh_target => if let Some((_, stale)) = self.grown_from.replace(old) { self.retire(stale); },
            Some((_, old)) => self.retire(old),
            None => {}
        }
        (self.target_cap, self.target_format, self.fresh_target, self.post.generation) = (cap, format, true, self.post.generation + 1);
        Ok(())
    }

    /// Points bindings 0/1 at the `(offset, len)` `DEVICE_LOCAL` primitive/style ring slices, 2/3 at `GLYPH_CURVES` /
    /// `COLOR_RAMP`, 4 at the backdrop scratch, 5 at `IMAGES`, and 6 at the persistent `DEVICE_LOCAL` record arena.
    fn update_descriptors(&self, set: VkHandle, ssbo: [(usize, usize); 2]) -> Result<VulkanBindings, FfiError> {
        let (f, _) = self.fns()?;
        let ring_end = |(o, l): (usize, usize)| o.checked_add(l).is_some_and(|e| e <= self.staging.ring_capacity);
        if let Some(&(offset, len)) = ssbo.iter().find(|&&s| s.0 % SSBO_OFFSET_ALIGN != 0 || !ring_end(s)) { return Err(FfiError::UploadOutOfBounds { offset, len, capacity: self.staging.ring_capacity }); }
        // Empty slices still need a non-zero range; `device_ring` carries +256 bytes of slack past `ring_capacity`.
        let bufs = ssbo.map(|(offset, len)| VkDescriptorBufferInfo { buffer: self.device_ring.buffer, offset: offset as u64, range: len.max(16) as u64 });
        let rec_buf = VkDescriptorBufferInfo { buffer: self.records_buf.buffer, offset: 0, range: self.records_buf.capacity as u64 };
        let atlas = |id: AtlasTextureId, dummy: VulkanImage| self.atlases.iter().find(|(d, _)| d.id == id).map_or(dummy.view, |(_, img)| img.view);
        let (curves, ramp) = (atlas(AtlasTextureId::GLYPH_CURVES, self.dummies[0]), atlas(AtlasTextureId::COLOR_RAMP, self.dummies[1]));
        let scratch = if self.blur.1.view == 0 { self.dummies[1].view } else { self.blur.1.view };
        let gview = if self.glyph_atlas.view == 0 { self.dummies[1].view } else { self.glyph_atlas.view };
        let images = [curves, ramp, scratch, atlas(AtlasTextureId::IMAGES, self.dummies[1]), gview, atlas(AtlasTextureId::SHADER_DATA, self.dummies[0])].map(|image_view| VkDescriptorImageInfo { sampler: self.sampler, image_view, image_layout: L_SHADER_READ });
        let write = |dst_binding, descriptor_type, p_buffer_info, p_image_info| VkWriteDescriptorSet { s_type: 35, dst_set: set, dst_binding, descriptor_count: 1, descriptor_type, p_buffer_info, p_image_info, ..Zero::ZERO };
        let writes = [write(0, D_STORAGE, &bufs[0], null()), write(1, D_STORAGE, &bufs[1], null()), write(2, D_IMAGE, null(), &images[0]), write(3, D_IMAGE, null(), &images[1]), write(4, D_IMAGE, null(), &images[2]), write(5, D_IMAGE, null(), &images[3]), write(6, D_STORAGE, &rec_buf, null()), write(7, D_IMAGE, null(), &images[4]), write(8, D_IMAGE, null(), &images[5])];
        // SAFETY: the set's frame slot is idle (its fence was waited on); buffer/views/sampler are live; infos outlive the call.
        unsafe { (f.update_descriptor_sets)(self.device, writes.len() as u32, writes.as_ptr(), 0, null()) };
        Ok(VulkanBindings { layout: self.layout, set })
    }

    /// The persistently mapped ring region, at least `len` bytes (grown after the frames in flight drain).
    /// The GPU reads what is written here in place; [`Self::execute`] copies nothing for it.
    pub fn ring_mut(&mut self, len: usize) -> Result<&mut [u8], FfiError> {
        self.ring_mut_with_atlas(len, self.atlas_slot_bytes)
    }

    /// Like [`Self::ring_mut`], also ensuring each in-flight slot's atlas staging slice holds at least
    /// `atlas_slot_len` bytes before the caller writes SSBO data into the ring region.
    pub fn ring_mut_with_atlas(&mut self, len: usize, atlas_slot_len: usize) -> Result<&mut [u8], FfiError> {
        self.ensure_staging(len, atlas_slot_len)?;
        // SAFETY: `ptr` maps `ring_capacity >= len` host-coherent bytes until the staging buffer is destroyed,
        // which needs `&mut self`; the borrow of `self` keeps any other view of the region out.
        Ok(unsafe { core::slice::from_raw_parts_mut(self.staging.ptr, len) })
    }

    /// Records `stream` through a [`VulkanFfiExecutor`], then (with a present config or an attached
    /// surface) the post chain, submits, and presents without waiting for the GPU: up to
    /// [`FRAMES_IN_FLIGHT`] frames run while later ones record. `ssbo` holds the `(offset, len)` ring byte
    /// ranges of the `GpuPrimitive[]` / `GpuStyle[]` slices (256-aligned), already written through
    /// [`Self::ring_mut`]; bloom runs only when `hdr_peak`
    /// (the brightest style channel) exceeds the bloom threshold. `damage` is the changed `[x, y, w, h]` px
    /// (`None` = everything): a frame that changed nothing presents nothing, and the present pass redraws
    /// only the part of its image that is stale.
    #[allow(clippy::too_many_arguments)]
    pub fn execute(&mut self, stream: &crate::CommandStream<'_>, ssbo: [(usize, usize); 2], record_copies: &[(usize, usize, usize)], atlas: &[AtlasUploadDesc<'_>], clear_color: Option<[f32; 4]>, viewport: [u32; 2], hdr_peak: f32, damage: Option<[u32; 4]>, shaders: &[GpuShader<'_>]) -> Result<DispatchStats, FfiError> {
        self.execute_effects(stream, ssbo, record_copies, atlas, clear_color, viewport, hdr_peak, damage, shaders, &crate::GpuFrameEffects::EMPTY)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute_effects(&mut self, stream: &crate::CommandStream<'_>, ssbo: [(usize, usize); 2], record_copies: &[(usize, usize, usize)], atlas: &[AtlasUploadDesc<'_>], clear_color: Option<[f32; 4]>, viewport: [u32; 2], hdr_peak: f32, damage: Option<[u32; 4]>, shaders: &[GpuShader<'_>], fx_desc: &crate::GpuFrameEffects<'_>) -> Result<DispatchStats, FfiError> {
        let max_ring = ssbo.iter().map(|&(o, l)| o + l).chain(record_copies.iter().map(|&(s, _, l)| s + l)).max().unwrap_or(0);
        let atlas_bytes = atlas_uploads_bytes(atlas);
        if self.staging.buffer != 0 && max_ring > 0 && max_ring <= self.staging.ring_capacity && atlas_bytes > self.atlas_slot_bytes {
            // Preserve SSBO bytes already written via `ring_mut` if a direct caller did not pre-size atlas staging.
            // SAFETY: `self.staging.ptr` is mapped for at least `self.staging.ring_capacity >= max_ring` bytes.
            let saved = unsafe { core::slice::from_raw_parts(self.staging.ptr, max_ring) }.to_vec();
            self.ensure_staging(max_ring, atlas_bytes)?;
            // SAFETY: new staging buffer maps at least `max_ring` host-coherent bytes.
            unsafe { core::ptr::copy_nonoverlapping(saved.as_ptr(), self.staging.ptr, max_ring) };
        } else {
            self.ensure_staging(max_ring, atlas_bytes)?;
        }
        let max_records = record_copies.iter().map(|&(_, d, l)| d + l).max().unwrap_or(0);
        self.ensure_records(max_records.max(256))?;
        let config = self.config.or_else(|| self.swapchain.is_some().then(PresentConfig::default));
        let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
        // Layers, backdrops, custom shaders, and non-SrcOver blend modes draw on the linear RGBA16F target.
        let has_fx = !fx_desc.is_empty() || stream.commands().iter().any(|c| matches!(c, crate::GpuCommand::BackdropBlur(_) | crate::GpuCommand::PushLayer(_)));
        let effects = !shaders.is_empty() || has_fx || stream.commands().iter().any(|c| matches!(c, crate::GpuCommand::BindShader(_, _)));
        if damage.is_none() || clear_color.is_some() { self.opaque = clear_color.is_some_and(|c| c[3] >= 1.0); }
        let hdr = self.needs_hdr(hdr_peak, effects);
        if hdr && changed { self.hdr_until = self.frames + HDR_HOLD; }
        let format = self.frame_format(hdr, changed);
        let bloom = config.is_some_and(|c| c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold);
        if self.switches_target(hdr_peak, effects, damage) { return Err(FfiError::NeedsFullFrame); }
        self.ensure_target(viewport, format, bloom)?;
        let ldr = format != TARGET_FORMAT;
        let k = (self.frames % FRAMES_IN_FLIGHT as u64) as usize;
        self.wait_slot(k)?;
        let queued_compute = self.prepare_slot_compute(k)?;
        let Slot { cmd, fence, set, post, .. } = self.slots[k];
        // Scan strokes once: direct-stroke draws need `stroke_direct`; union strokes also need `stroke_cov` and scratch.
        let mut has_stroke = false;
        let mut blur_need: Option<[u32; 2]> = None;
        for c in stream.commands() {
            if let crate::GpuCommand::DrawStroke(s) = c {
                has_stroke = true;
                if s.union {
                    let e = [s.window[2] - s.window[0], s.window[3] - s.window[1]];
                    blur_need = Some(match blur_need { Some(a) => [a[0].max(e[0]), a[1].max(e[1])], None => e });
                }
            }
        }
        if let Some(need) = blur_need { self.ensure_blur(need)?; }
        if has_fx {
            let (f_dev, _) = self.fns()?;
            self.fx_pools[k].reset_frame(self.device, &f_dev)?;
        }
        let mut pipelines = core::mem::take(&mut self.frame_pipes);
        let mut blend_pipes = core::mem::take(&mut self.frame_blend_pipes);
        let mut eff_pipes = core::mem::take(&mut self.frame_effect_pipes);
        let frame_spec = core::mem::take(&mut self.frame_spec);
        let has_clip = (frame_spec & 2) != 0;
        let quad_spec = u32::from(ldr) | (frame_spec & 2);
        let stroke_spec = u32::from(ldr) | (frame_spec & 6);
        let (first, stroke_direct, stroke_cov) = self.ensure_frame_pipes(
            format, quad_spec, stroke_spec, has_stroke, blur_need.is_some(), self.glyph_bake.is_some(), bloom, has_fx,
        )?;
        self.prepare_frame_pipes(first, (format, ldr, has_clip), stream, shaders, &mut pipelines, &mut blend_pipes)?;
        self.effect_pipes(fx_desc.effect_shaders, &mut eff_pipes)?;
        let bindings = self.update_descriptors(set, ssbo)?;
        let styles_info = VkDescriptorBufferInfo { buffer: self.device_ring.buffer, offset: ssbo[1].0 as u64, range: ssbo[1].1.max(16) as u64 };
        let ramp_view = self.atlases.iter().find(|(d, _)| d.id == AtlasTextureId::COLOR_RAMP).map_or(self.dummies[1].view, |(_, img)| img.view);
        let mut out = match config { Some(_) if changed => Some(self.begin_present(viewport, k, bloom, ldr)?), _ => None };
        // The present passes read the target through the post sets.
        if out.is_some() && self.slots[k].post_generation != self.post.generation { self.write_post_sets(&post)?; self.slots[k].post_generation = self.post.generation; }
        let mut copy_tiles: &[[u32; 4]] = &[];
        let mut copy_tiles_buf = [[0u32; 4]; 16];
        let damage_tiles_len = core::mem::take(&mut self.damage_tiles_len);
        let mut clear_tiles_buf = [[0u32; 4]; 16];
        let mut clear_tiles_len = 0usize;
        if !self.opaque && clear_color.is_none() && let Some(bbox) = damage {
            if has_fx && damage_tiles_len > 1 {
                if bbox[2] > 0 && bbox[3] > 0 {
                    clear_tiles_buf[0] = bbox;
                    clear_tiles_len = 1;
                }
            } else if damage_tiles_len > 0 {
                clear_tiles_buf[..damage_tiles_len].copy_from_slice(&self.damage_tiles[..damage_tiles_len]);
                clear_tiles_len = damage_tiles_len;
            } else if bbox[2] > 0 && bbox[3] > 0 {
                clear_tiles_buf[0] = bbox;
                clear_tiles_len = 1;
            }
        }
        let clear_tiles = &clear_tiles_buf[..clear_tiles_len];
        if let Some(o) = out.as_mut() {
            // Bloom spreads light past the damage, and a scaled present maps no rect 1:1: redraw everything.
            if bloom || o.extent != viewport { self.ages.invalidate(); }
            let image = o.swap.map_or(self.ages.len().saturating_sub(1), |i| i as usize);
            o.area = if o.extent == viewport { self.ages.present(image, damage) } else { [0, 0, o.extent[0], o.extent[1]] };
            if o.swap.is_none() && ldr && self.post.presented && !bloom && o.extent == viewport && damage == Some(o.area) && damage_tiles_len > 0 {
                copy_tiles_buf[..damage_tiles_len].copy_from_slice(&self.damage_tiles[..damage_tiles_len]);
                copy_tiles = &copy_tiles_buf[..damage_tiles_len];
            }
        }
        let glyph_bake = self.glyph_bake.take();
        let (pool, q) = (self.timer.0, 2 * k as u32);
        let mut fx_pool = core::mem::take(&mut self.fx_pools[k]);
        let wait_stage = swapchain_wait_stage_mask(ldr);
        let stats = self.record_submit(cmd, fence, out.map_or([0; 2], |o| o.sems), wait_stage, |dev, f, c, cmd| {
            let Some((extent, img)) = dev.target else { return Err(FfiError::Backend("missing render target")) };
            let rp_ctx = RenderPassCtx { device: dev.device, f, cache: &dev.rp_cache };
            // A full frame with a clear colour clears the new target in its render pass already.
            if dev.fresh_target && damage.is_none() && clear_color.is_some() {
                image_barrier(c, cmd, img.image, [L_UNDEFINED, L_COLOR], [0, A_COLOR_READ | A_COLOR_WRITE], [S_TOP, S_COLOR_OUT]);
            } else if dev.fresh_target && let Some(([ow, oh], old)) = dev.grown_from {
                // Ported from zgui (Apache-2.0, crates/zgui-render-wgpu/src/renderer/draw.rs `composed_survives_configure`):
                // a target that outgrew its allocation keeps its picture; this frame's damage covers what is new.
                image_barrier(c, cmd, img.image, [L_UNDEFINED, L_TRANSFER_DST], [0, A_TRANSFER_WRITE], [S_TOP, S_TRANSFER]);
                image_barrier(c, cmd, old.image, [L_COLOR, L_TRANSFER_SRC], [A_COLOR_WRITE, A_TRANSFER_READ], [S_COLOR_OUT, S_TRANSFER]);
                let extent = VkExtent3D { width: ow.min(extent[0]), height: oh.min(extent[1]), depth: 1 };
                let region = VkImageCopy { src_subresource: COLOR_LAYERS, dst_subresource: COLOR_LAYERS, extent, ..Zero::ZERO };
                // SAFETY: recording buffer; `old` (TRANSFER_SRC) and the new target (TRANSFER_DST) are live and both at
                // least `extent` in size; the old target is retired only after this frame.
                unsafe { (f.cmd_copy_image)(cmd, old.image, L_TRANSFER_SRC, img.image, L_TRANSFER_DST, 1, &region) };
                image_barrier(c, cmd, img.image, [L_TRANSFER_DST, L_COLOR], [A_TRANSFER_WRITE, A_COLOR_READ | A_COLOR_WRITE], [S_TRANSFER, S_COLOR_OUT]);
                image_barrier(c, cmd, old.image, [L_TRANSFER_SRC, L_COLOR], [A_TRANSFER_READ, 0], [S_TRANSFER, S_BOTTOM]);
            } else if dev.fresh_target {
                image_barrier(c, cmd, img.image, [L_UNDEFINED, L_TRANSFER_DST], [0, A_TRANSFER_WRITE], [S_TOP, S_TRANSFER]);
                // SAFETY: recording buffer; the new target is in TRANSFER_DST layout.
                unsafe { (f.cmd_clear_color_image)(cmd, img.image, L_TRANSFER_DST, &[0.0; 4], 1, &COLOR_RANGE) };
                image_barrier(c, cmd, img.image, [L_TRANSFER_DST, L_COLOR], [A_TRANSFER_WRITE, A_COLOR_READ | A_COLOR_WRITE], [S_TRANSFER, S_COLOR_OUT]);
            }
            // SAFETY: recording buffer; `pool` holds this slot's two timestamp queries at `q`.
            if pool != 0 { unsafe { (f.cmd_reset_query_pool)(cmd, pool, q, 2); (f.cmd_write_timestamp)(cmd, S_TOP, pool, q); } }
            if let Some(batch) = queued_compute.as_ref() {
                batch.record(f, c, cmd);
            }
            // SAFETY: `cmd` is recording; slot `k`'s atlas staging slice, atlases, target, and pipelines are live
            // resources of this device (`wait_slot(k)` guaranteed slot `k`'s previous GPU copy finished, while
            // other slots use disjoint atlas staging slices and same-queue barriers order atlas image writes).
            let mut exec = unsafe { VulkanFfiExecutor::new(cmd, c, &pipelines, bindings, dev.slot_staging(k), &dev.atlases, VulkanTarget { image: img.image, view: img.view, extent }) };
            exec.set_render_pass(rp_ctx, dev.target_format, dev.target_cap, dev.blur.0);
            if !clear_tiles.is_empty() { exec.set_clear_tiles(clear_tiles); }
            // SAFETY: stroke pipelines and scratch (if allocated) belong to this device and outlive the submit.
            unsafe { exec.set_stroke(VulkanStroke { direct: stroke_direct, cov: stroke_cov, scratch: dev.blur.1 }) };
            exec.set_blend_pipes(&blend_pipes);
            if let Some((first, count, clear)) = glyph_bake {
                // SAFETY: `glyph_atlas` rests in SHADER_READ_ONLY_OPTIMAL and `glyph_bake_pipe` outlives the submit.
                unsafe { exec.set_glyph_bake((dev.glyph_atlas, dev.glyph_bake_pipe, first, count, clear)) };
            }
            if has_fx {
                exec.set_fx(fx::VulkanFx {
                    device: dev.device,
                    f,
                    rp: rp_ctx,
                    pool: &mut fx_pool,
                    mem_props: &dev.mem,
                    post_pipes: dev.post_pipes,
                    post_set_layout: dev.post_layouts[0],
                    post_layout: dev.post_layouts[1],
                    effect_pipes: &eff_pipes,
                    sampler: dev.sampler,
                    styles_info,
                    ramp_view,
                    dummy_view: dev.dummies[1].view,
                    fx: *fx_desc,
                });
            }
            // Copy only the active SSBO slices and changed persistent record ranges from staging into DEVICE_LOCAL VRAM.
            let mut ring_copies = [VkBufferCopy::ZERO; 2];
            let mut ring_n = 0u32;
            for (offset, len) in ssbo {
                if len > 0 { ring_copies[ring_n as usize] = VkBufferCopy { src_offset: offset as u64, dst_offset: offset as u64, size: len as u64 }; ring_n += 1; }
            }
            let has_record_copies = record_copies.iter().any(|&(_, _, len)| len > 0);
            if ring_n > 0 || has_record_copies {
                // Order any prior in-flight frame's vertex/fragment SSBO reads (WAR) and prior copies (WAW)
                // before overwriting `device_ring` or `records_buf`.
                let pre = VkMemoryBarrier { s_type: 46, p_next: null(), src_access_mask: A_TRANSFER_WRITE, dst_access_mask: A_TRANSFER_WRITE };
                // SAFETY: recording buffer outside any render pass; stack memory barrier.
                unsafe { (c.cmd_pipeline_barrier)(cmd, S_VERTEX | S_FRAGMENT | S_TRANSFER, S_TRANSFER, 0, 1, &pre, 0, null(), 0, null()) };
            }
            if ring_n > 0 {
                // SAFETY: recording buffer outside any render pass; ranges were checked against `ring_capacity` and `device_ring`.
                unsafe { (c.cmd_copy_buffer)(cmd, dev.staging.buffer, dev.device_ring.buffer, ring_n, ring_copies.as_ptr()) };
            }
            let mut copied_records = false;
            for chunk in record_copies.chunks(8) {
                let mut regs = [VkBufferCopy::ZERO; 8];
                let mut n = 0u32;
                for &(src, dst, len) in chunk {
                    if len > 0 { regs[n as usize] = VkBufferCopy { src_offset: src as u64, dst_offset: dst as u64, size: len as u64 }; n += 1; }
                }
                if n > 0 {
                    copied_records = true;
                    // SAFETY: recording buffer outside any render pass; `src+len <= ring_capacity` and `dst+len <= records_buf.capacity`.
                    unsafe { (c.cmd_copy_buffer)(cmd, dev.staging.buffer, dev.records_buf.buffer, n, regs.as_ptr()) };
                }
            }
            if ring_n > 0 || copied_records {
                let mb = VkMemoryBarrier { s_type: 46, p_next: null(), src_access_mask: A_TRANSFER_WRITE, dst_access_mask: A_SHADER_READ };
                // SAFETY: recording buffer outside any render pass; stack memory barrier.
                unsafe { (c.cmd_pipeline_barrier)(cmd, S_TRANSFER, S_VERTEX | S_FRAGMENT, 0, 1, &mb, 0, null(), 0, null()) };
            }
            // SAFETY: the mapped ring holds `ring_capacity` bytes for the device's life; nothing writes it during the record.
            let ring = unsafe { core::slice::from_raw_parts(dev.staging.ptr, dev.staging.ring_capacity) };
            let stats = dispatch_stream(&mut exec, stream, ring, atlas, clear_color, SurfaceId(0))?;
            match (config, out) {
                (Some(_), Some(out)) if ldr => dev.record_copy(f, c, cmd, viewport, out, copy_tiles),
                (Some(cfg), Some(out)) => dev.record_post(f, c, cmd, cfg, bloom, out, &post)?,
                _ => {}
            }
            // SAFETY: as above.
            if pool != 0 { unsafe { (f.cmd_write_timestamp)(cmd, S_BOTTOM, pool, q + 1) }; }
            Ok(stats)
        });
        self.fx_pools[k] = fx_pool;
        self.frame_pipes = pipelines;
        self.frame_blend_pipes = blend_pipes;
        self.frame_effect_pipes = eff_pipes;
        match stats { Ok(_) => { self.frames += 1; self.records_used = self.records_used.max(max_records); (self.slots[k].frame, self.fresh_target, self.direct) = (self.frames, false, ldr); } Err(_) => self.ages.invalidate() }
        if !self.fresh_target && let Some((_, old)) = self.grown_from.take() { self.retire(old); }
        match (out, &stats) {
            // An acquired image that was never submitted: rebuild (fresh semaphores) before the next frame.
            (Some(PresentOut { swap: Some(_), .. }), Err(_)) => { if let Some(s) = self.swapchain.as_mut() { s.dirty = true; } }
            (Some(PresentOut { swap: Some(index), sems, .. }), Ok(_)) => self.queue_present(index, sems[1])?,
            (Some(_), Ok(_)) => self.post.presented = true,
            _ => {}
        }
        stats
    }

    /// (Re)creates the offscreen output for `extent` (using 256 px size-class capacity when `!bloom` so
    /// resizes keep existing pixels without reallocating), and the bloom levels when `bloom` needs them.
    fn ensure_post(&mut self, extent: [u32; 2], bloom: bool) -> Result<(), FfiError> {
        let ([cw, ch], [vw, vh]) = (self.post.cap.map(u64::from), extent.map(u64::from));
        let fits = self.post.output.image != 0 && vw <= cw && vh <= ch && 4 * vw * vh >= cw * ch && (!bloom || self.post.cap == extent);
        if fits && (!bloom || (self.post.extent == extent && self.post.bloom[0].image != 0)) {
            if self.post.extent != extent {
                self.post.extent = extent;
                self.ages.set_extent(extent);
            }
            return Ok(());
        }
        let (f, _) = self.fns()?;
        if !fits {
            for img in core::mem::take(&mut self.post.bloom).into_iter().chain([core::mem::take(&mut self.post.output)]) { if img.image != 0 { self.retire(img); } }
            let cap = if bloom { extent } else { extent.map(|v| v.div_ceil(256).saturating_mul(256)) };
            self.post.output = self.create_pooled(&f, cap[0], cap[1], OUTPUT_FORMAT, 0x1 | 0x2 | 0x10)?;
            (self.post.extent, self.post.cap, self.post.presented) = (extent, cap, false);
            self.post.output_recreates += 1;
            self.ages.reset(self.swapchain.as_ref().map_or(0, |s| s.images.len()) + 1, extent);
        } else {
            for img in core::mem::take(&mut self.post.bloom) { if img.image != 0 { self.retire(img); } }
            self.post.extent = extent;
            self.ages.set_extent(extent);
        }
        if bloom {
            for level in 0..3 {
                let [w, h] = bloom_extent(extent, level);
                self.post.bloom[level] = self.create_pooled(&f, w, h, TARGET_FORMAT, 0x4 | 0x10)?;
            }
        }
        self.post.generation += 1;
        Ok(())
    }

    /// Points a slot's seven post sets at the current target and bloom levels (1x1 stand-ins until bloom runs).
    fn write_post_sets(&self, sets: &[VkHandle; 7]) -> Result<(), FfiError> {
        let (f, _) = self.fns()?;
        let Some((_, target)) = self.target else { return Err(FfiError::Backend("missing render target")) };
        let none = self.dummies[1].view;
        let [b0, b1, b2] = self.post.bloom.map(|i| if i.view == 0 { none } else { i.view });
        let pairs = [[target.view, none], [b0, none], [b1, none], [b2, none], [b1, none], [target.view, b0], [target.view, none]];
        let infos = pairs.map(|p| p.map(|image_view| VkDescriptorImageInfo { sampler: self.sampler, image_view, image_layout: L_SHADER_READ }));
        let buf = VkDescriptorBufferInfo { buffer: self.device_ring.buffer, offset: 0, range: 16 };
        let dummy = VkDescriptorImageInfo { sampler: self.sampler, image_view: none, image_layout: L_SHADER_READ };
        let mut writes = Vec::with_capacity(21);
        for i in 0..7 {
            writes.push(VkWriteDescriptorSet { s_type: 35, dst_set: sets[i], dst_binding: 0, descriptor_count: 2, descriptor_type: D_IMAGE, p_image_info: infos[i].as_ptr(), ..Zero::ZERO });
            writes.push(VkWriteDescriptorSet { s_type: 35, dst_set: sets[i], dst_binding: 2, descriptor_count: 1, descriptor_type: D_STORAGE, p_buffer_info: &buf, ..Zero::ZERO });
            writes.push(VkWriteDescriptorSet { s_type: 35, dst_set: sets[i], dst_binding: 3, descriptor_count: 1, descriptor_type: D_IMAGE, p_image_info: &dummy, ..Zero::ZERO });
        }
        // SAFETY: the slot is idle (its fence was waited on); views, buffer, and sampler are live; infos outlive the call.
        unsafe { (f.update_descriptor_sets)(self.device, writes.len() as u32, writes.as_ptr(), 0, null()) };
        Ok(())
    }

    fn present_pipe(&mut self, format: u32) -> Result<VkPipeline, FfiError> {
        if let Some(&(_, p)) = self.post.present_pipes.iter().find(|(f, _)| *f == format) { return Ok(p); }
        let (v, fg) = (self.builtin_module(2)?, self.builtin_module(3)?);
        let (f, _) = self.fns()?;
        let pipe = self.graphics_pipeline(&f, [v, fg], self.post_layouts[1], format, None, 0)?;
        self.post.present_pipes.push((format, pipe));
        Ok(pipe)
    }

    /// The quad pipeline for `(format, spec)`, created on first use (`LDR` / `CLIP` spec constants).
    fn quad_pipe(&mut self, format: u32, spec: u32) -> Result<VkPipeline, FfiError> {
        if let Some(&(_, _, p)) = self.quad_pipes.iter().find(|&&(f, s, _)| f == format && s == spec) { return Ok(p); }
        let (v, fg) = (self.builtin_module(0)?, self.builtin_module(1)?);
        let (f, _) = self.fns()?;
        let pipe = self.graphics_pipeline(&f, [v, fg], self.layout, format, Some((1, 7, 0)), spec)?;
        self.quad_pipes.push((format, spec, pipe));
        Ok(pipe)
    }

    /// The 8-bit sRGB target format whose bytes copy unchanged into this frame's image (the swapchain's channel
    /// order, else the offscreen output's), or `None` when the swapchain images cannot be copy destinations.
    fn ldr_format(&self) -> Option<u32> {
        match &self.swapchain {
            Some(s) if s.handle != 0 => s.copy_dst.then_some(if matches!(s.format, 44 | 50) { 50 } else { 43 }),
            _ => Some(43),
        }
    }

    /// Whether a frame needs the HDR target and the present pass: colours above 1, `effects` (a backdrop blur or a
    /// custom shader fill), or a present config that is not direct or that tone-maps (exposure) or blooms what this
    /// frame paints.
    fn needs_hdr(&self, hdr_peak: f32, effects: bool) -> bool {
        let config = self.config.or_else(|| self.swapchain.is_some().then(PresentConfig::default));
        hdr_peak > 1.0 || effects || config.is_none_or(|c| !c.direct || c.exposure != 1.0 || (c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold))
    }

    /// The target format of a frame: direct (8-bit, copied) unless it needs the HDR path, the last full frame was
    /// not opaque, or HDR content was drawn in the last `HDR_HOLD` frames (content that flickers across the
    /// threshold must not switch targets, a full frame each way, every frame). A frame that changes nothing
    /// keeps the target it has.
    fn frame_format(&self, hdr: bool, changed: bool) -> u32 {
        if !changed && self.target.is_some() { return self.target_format; }
        match self.ldr_format() { Some(f) if !hdr && self.opaque && self.frames >= self.hdr_until => f, _ => TARGET_FORMAT }
    }

    /// Whether a frame with `damage` (`None` = full) would switch between the 8-bit and HDR targets. The two share
    /// no pixels, so such a frame must be drawn in full: [`Self::execute`] refuses it with
    /// [`FfiError::NeedsFullFrame`].
    #[must_use] pub fn switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool {
        let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
        damage.is_some() && self.target.is_some() && self.frame_format(self.needs_hdr(hdr_peak, effects), changed) != self.target_format
    }

    /// Whether the last frame drew into the 8-bit target and was copied instead of running the present pass.
    #[must_use] pub const fn direct(&self) -> bool { self.direct }

    /// Copies the stale rect of `out` from the 8-bit target: the present pass of a direct frame. The target holds
    /// sRGB-encoded bytes in the image's channel order, so the copy is the presented pixel.
    fn record_copy(&self, f: &VkDeviceFns, c: &VkCmdFns, cmd: VkCommandBuffer, viewport: [u32; 2], out: PresentOut, tiles: &[[u32; 4]]) {
        let Some((_, target)) = self.target else { return };
        let full = out.area == [0, 0, out.extent[0], out.extent[1]];
        let rest = if out.swap.is_some() { L_PRESENT } else { L_COLOR };
        let mut regions = [VkImageCopy::ZERO; 16];
        let mut n = 0usize;
        let rects: &[[u32; 4]] = if !tiles.is_empty() { tiles } else { core::slice::from_ref(&out.area) };
        for &[x, y, rw, rh] in rects {
            let (w, h) = (rw.min(viewport[0].saturating_sub(x)), rh.min(viewport[1].saturating_sub(y)));
            if w == 0 || h == 0 { continue; }
            let offset = VkOffset3D { x: x as i32, y: y as i32, z: 0 };
            regions[n] = VkImageCopy { src_subresource: COLOR_LAYERS, src_offset: offset, dst_subresource: COLOR_LAYERS, dst_offset: offset, extent: VkExtent3D { width: w, height: h, depth: 1 } };
            n += 1;
            if n == regions.len() { break; }
        }
        if n == 0 {
            if out.swap.is_some() {
                if full { image_barrier(c, cmd, out.image, [L_UNDEFINED, L_PRESENT], [0, 0], [S_COLOR_OUT | S_TRANSFER, S_BOTTOM]); }
            } else if !self.post.presented {
                image_barrier(c, cmd, out.image, [L_UNDEFINED, L_COLOR], [0, 0], [S_COLOR_OUT | S_TRANSFER, S_BOTTOM]);
            }
            return;
        }
        let old = if out.swap.is_none() { if self.post.presented { L_COLOR } else { L_UNDEFINED } } else if full { L_UNDEFINED } else { rest };
        let dst_src_access = if old == L_UNDEFINED || out.swap.is_some() { 0 } else { A_COLOR_WRITE | A_TRANSFER_WRITE };
        image_barrier(c, cmd, target.image, [L_COLOR, L_TRANSFER_SRC], [A_COLOR_WRITE, A_TRANSFER_READ], [S_COLOR_OUT, S_TRANSFER]);
        image_barrier(c, cmd, out.image, [old, L_TRANSFER_DST], [dst_src_access, A_TRANSFER_WRITE], [S_COLOR_OUT | S_TRANSFER, S_TRANSFER]);
        // SAFETY: recording buffer; the target (TRANSFER_SRC) and `out` (TRANSFER_DST) are live, same-size-class
        // formats, and every region lies inside both (both allocations are at least the viewport).
        unsafe { (f.cmd_copy_image)(cmd, target.image, L_TRANSFER_SRC, out.image, L_TRANSFER_DST, n as u32, regions.as_ptr()) };
        image_barrier(c, cmd, out.image, [L_TRANSFER_DST, rest], [A_TRANSFER_WRITE, 0], [S_TRANSFER, S_BOTTOM]);
        image_barrier(c, cmd, target.image, [L_TRANSFER_SRC, L_COLOR], [A_TRANSFER_READ, A_COLOR_READ | A_COLOR_WRITE], [S_TRANSFER, S_COLOR_OUT]);
    }

    /// Picks this frame's present destination: an acquired swapchain image, else the offscreen output.
    /// Direct LDR frames present via `vkCmdCopyImage` (`record_copy`) and never compile a present pipeline.
    /// Recoverable WSI errors (`VK_ERROR_SURFACE_LOST_KHR`, `VK_ERROR_OUT_OF_DATE_KHR`) recreate `VkSurfaceKHR`
    /// and the swapchain (or render offscreen for this frame) without killing [`VulkanDevice`].
    fn begin_present(&mut self, viewport: [u32; 2], slot: usize, bloom: bool, ldr: bool) -> Result<PresentOut, FfiError> {
        self.ensure_post(viewport, bloom)?;
        // A new viewport or a suboptimal present asks the surface first: while the window system has not applied a
        // resize yet, the surface keeps its old extent and a rebuild would recreate the same swapchain.
        if let (Some(wsi), Some(s)) = (self.wsi, self.swapchain.as_mut()) && (s.surface_lost || s.dirty || s.recheck || s.requested != viewport) {
            (s.requested, s.recheck) = (viewport, false);
            let immediate = s.surface_lost || s.dirty || s.surface == 0;
            let need_rebuild = if immediate {
                true
            } else {
                let s_ref = self.swapchain.as_ref().ok_or(FfiError::Backend("swapchain"))?;
                match self.surface_extent(&wsi, s_ref) {
                    Ok((_, ext)) => ext != s_ref.extent,
                    Err(FfiError::Vulkan { result: VK_ERROR_SURFACE_LOST_KHR, .. }) => {
                        if let Some(s) = self.swapchain.as_mut() { s.surface_lost = true; s.dirty = true; }
                        true
                    }
                    Err(e) if !is_fatal_vulkan_error(&e) => {
                        if let Some(s) = self.swapchain.as_mut() { s.dirty = true; }
                        true
                    }
                    Err(e) => return Err(e),
                }
            };
            if need_rebuild && let Err(e) = self.rebuild_swapchain() {
                if is_fatal_vulkan_error(&e) { return Err(e); }
                if let Some(s) = self.swapchain.as_mut() { s.dirty = true; }
            }
        }
        for attempt in 0..2 {
            let timeout = self.fence_timeout_ns();
            let (Some(sc), Some(s)) = (self.sc, self.swapchain.as_mut()) else { break };
            if s.handle == 0 { break; }
            let mut index = 0;
            // SAFETY: live swapchain and unsignalled acquire semaphore of this device; valid out-pointer.
            let r = unsafe { (sc.acquire_image)(self.device, s.handle, timeout, s.acquire[slot], 0, &mut index) };
            match r {
                VK_SUCCESS | VK_SUBOPTIMAL_KHR => {
                    s.recheck |= r == VK_SUBOPTIMAL_KHR;
                    let &(image, view, done) = s.images.get(index as usize).ok_or(FfiError::Backend("swapchain image index"))?;
                    let (format, extent, srgb_hw, acquire) = (s.format, s.extent, s.srgb_hw, s.acquire[slot]);
                    let premul = s.transparent && matches!(s.composite_alpha, 2 | 8);
                    let pipe = if ldr { 0 } else { self.present_pipe(format)? };
                    return Ok(PresentOut { image, view, format, extent, fb_extent: extent, pipe, srgb_hw, premul, swap: Some(index), sems: [acquire, done], area: [0, 0, extent[0], extent[1]] });
                }
                VK_ERROR_SURFACE_LOST_KHR if attempt == 0 => {
                    s.surface_lost = true;
                    s.dirty = true;
                    if let Err(e) = self.rebuild_swapchain() {
                        if is_fatal_vulkan_error(&e) { return Err(e); }
                        break;
                    }
                }
                VK_ERROR_OUT_OF_DATE_KHR if attempt == 0 => {
                    s.dirty = true;
                    if let Err(e) = self.rebuild_swapchain() {
                        if is_fatal_vulkan_error(&e) { return Err(e); }
                        break;
                    }
                }
                VK_ERROR_SURFACE_LOST_KHR => { s.surface_lost = true; s.dirty = true; break; }
                VK_ERROR_OUT_OF_DATE_KHR | 1 | 2 => { s.dirty = true; break; }
                r => return Err(FfiError::Vulkan { call: "vkAcquireNextImageKHR", result: r }),
            }
        }
        let o = self.post.output;
        let pipe = if ldr { 0 } else { self.present_pipe(OUTPUT_FORMAT)? };
        Ok(PresentOut { image: o.image, view: o.view, format: OUTPUT_FORMAT, extent: viewport, fb_extent: self.post.cap, pipe, srgb_hw: false, premul: false, swap: None, sems: [0; 2], area: [0, 0, viewport[0], viewport[1]] })
    }

    /// Bloom (optional) and present passes; the present redraws only `out.area` and keeps the rest of the
    /// image (an offscreen output rests in `COLOR_ATTACHMENT_OPTIMAL`, a swapchain image in `PRESENT_SRC`).
    /// The target returns to `COLOR_ATTACHMENT_OPTIMAL`.
    #[allow(clippy::too_many_arguments)]
    fn record_post(&self, f: &VkDeviceFns, c: &VkCmdFns, cmd: VkCommandBuffer, cfg: PresentConfig, bloom: bool, out: PresentOut, sets: &[VkHandle; 7]) -> Result<(), FfiError> {
        let Some((extent, target)) = self.target else { return Ok(()) };
        let to_read = |image, from| image_barrier(c, cmd, image, [from, L_SHADER_READ], [A_COLOR_WRITE, A_SHADER_READ], [S_COLOR_OUT, S_FRAGMENT]);
        let to_write = |image, from, src_access, src_stage| image_barrier(c, cmd, image, [from, L_COLOR], [src_access, A_COLOR_READ | A_COLOR_WRITE], [src_stage, S_COLOR_OUT]);
        let push = |[w, h]: [u32; 2], mode: f32| [1.0 / w as f32, 1.0 / h as f32, mode, cfg.bloom_threshold, cfg.bloom_intensity, cfg.exposure, if cfg.dither { 1.0 / 255.0 } else { 0.0 }, if out.srgb_hw { 0.0 } else { 1.0 }];
        to_read(target.image, L_COLOR);
        if bloom {
            for (level, img) in self.post.bloom.iter().enumerate() {
                let e = bloom_extent(extent, level);
                to_write(img.image, L_UNDEFINED, 0, S_FRAGMENT | S_COLOR_OUT);
                self.post_pass(f, c, cmd, (img.view, TARGET_FORMAT, e, e), [self.post_pipes[0], sets[level]], push(e, if level == 0 { 0.0 } else { 1.0 }), None)?;
                to_read(img.image, L_COLOR);
            }
            for (level, set) in [(1, 3), (0, 4)] {
                let (img, e) = (self.post.bloom[level], bloom_extent(extent, level));
                to_write(img.image, L_SHADER_READ, 0, S_FRAGMENT | S_COLOR_OUT);
                self.post_pass(f, c, cmd, (img.view, TARGET_FORMAT, e, e), [self.post_pipes[1], sets[set]], push(e, 2.0), Some([0, 0, e[0], e[1]]))?;
                to_read(img.image, L_COLOR);
            }
        }
        let full = out.area == [0, 0, out.extent[0], out.extent[1]];
        let out_old = if full || (out.swap.is_none() && !self.post.presented) { L_UNDEFINED } else if out.swap.is_some() { L_PRESENT } else { L_COLOR };
        let out_src_acc = if out_old == L_UNDEFINED || out.swap.is_some() { 0 } else { A_COLOR_WRITE | A_TRANSFER_WRITE };
        to_write(out.image, out_old, out_src_acc, S_FRAGMENT | S_COLOR_OUT | S_TRANSFER);
        // The present samples the target at `frag * a.xy`: map the output onto the target's viewport, not its whole capacity.
        let mut present = push(out.extent, 3.0);
        for i in 0..2 { present[i] *= extent[i] as f32 / self.target_cap[i].max(1) as f32; }
        present[3] = if out.premul { 1.0 } else { 0.0 };
        self.post_pass(f, c, cmd, (out.view, out.format, out.extent, out.fb_extent), [out.pipe, sets[if bloom { 5 } else { 6 }]], present, (!full).then_some(out.area))?;
        if out.swap.is_some() { image_barrier(c, cmd, out.image, [L_COLOR, L_PRESENT], [A_COLOR_WRITE, 0], [S_COLOR_OUT, S_BOTTOM]); }
        image_barrier(c, cmd, target.image, [L_SHADER_READ, L_COLOR], [0, A_COLOR_READ | A_COLOR_WRITE], [S_FRAGMENT, S_COLOR_OUT]);
        Ok(())
    }

    /// One fullscreen-triangle Vulkan 1.1 render pass into `view` (resting in `COLOR_ATTACHMENT_OPTIMAL`):
    /// `None` discards and redraws all of it; `Some([x, y, w, h])` loads it and redraws only that rect.
    #[allow(clippy::too_many_arguments)]
    fn post_pass(&self, f: &VkDeviceFns, c: &VkCmdFns, cmd: VkCommandBuffer, (view, format, [w, h], fb_extent): (VkHandle, u32, [u32; 2], [u32; 2]), [pipe, set]: [VkHandle; 2], push: [f32; 8], load: Option<[u32; 4]>) -> Result<(), FfiError> {
        let [x, y, aw, ah] = load.unwrap_or([0, 0, w, h]);
        if aw == 0 || ah == 0 { return Ok(()); }
        // The rect lies inside the image (`PresentAges` clamps it), far below i32::MAX.
        let area = VkRect2D { offset: VkOffset2D { x: x as i32, y: y as i32 }, extent: VkExtent2D { width: aw, height: ah } };
        let vp = VkViewport { x: 0.0, y: 0.0, width: w as f32, height: h as f32, min_depth: 0.0, max_depth: 1.0 };
        let rp = RenderPassCtx { device: self.device, f, cache: &self.rp_cache };
        rp.begin(cmd, view, format, fb_extent, area, if load.is_some() { 0 } else { 2 }, [0.0; 4])?;
        // SAFETY: recording buffer of this device inside the live render pass; pipeline, post layout and set are live;
        // the 32-byte push matches the post layout's fragment range; stack structs outlive the calls.
        unsafe {
            (c.cmd_set_viewport)(cmd, 0, 1, &vp);
            (c.cmd_set_scissor)(cmd, 0, 1, &area);
            (c.cmd_bind_pipeline)(cmd, 0, pipe);
            (c.cmd_bind_descriptor_sets)(cmd, 0, self.post_layouts[1], 0, 1, &set, 0, null());
            (c.cmd_push_constants)(cmd, self.post_layouts[1], 0x10, 0, 32, push.as_ptr().cast());
            (c.cmd_draw)(cmd, 3, 1, 0, 0);
        }
        rp.end(cmd);
        Ok(())
    }

    fn create_vk_surface(&self, source: VulkanSurfaceSource) -> Result<VkHandle, FfiError> {
        let mut handle = 0;
        let created = match source {
            VulkanSurfaceSource::Native(NativeSurface::Xlib { display, window }) if display != 0 && window != 0 => {
                if let Some(x) = self.xlib {
                    let ci = VkXlibSurfaceCreateInfoKHR { s_type: 1_000_004_000, dpy: ptr::with_exposed_provenance_mut(display), window, ..Zero::ZERO };
                    // SAFETY: caller-owned live Display* and Window (NativeSurface contract); stack create-info.
                    Some(unsafe { (x.create)(self.instance, &ci, null(), &mut handle) })
                } else if let Some(xcb) = self.xcb {
                    // Fallback when a driver exposes `VK_KHR_xcb_surface` without `VK_KHR_xlib_surface`.
                    #[cfg(target_os = "linux")]
                    {
                        let conn = xlib_display_to_xcb_connection(display)?;
                        let win = u32::try_from(window).map_err(|_| FfiError::Backend("X11 window id exceeds xcb_window_t"))?;
                        let ci = VkXcbSurfaceCreateInfoKHR { s_type: 1_000_005_000, connection: conn, window: win, ..Zero::ZERO };
                        // SAFETY: caller-owned Display* owns `conn` (`XGetXCBConnection`); stack create-info.
                        Some(unsafe { (xcb.create)(self.instance, &ci, null(), &mut handle) })
                    }
                    #[cfg(not(target_os = "linux"))]
                    { let _ = xcb; None }
                } else {
                    None
                }
            }
            VulkanSurfaceSource::Xcb { connection, window } if connection != 0 && window != 0 => {
                self.xcb.map(|xcb| {
                    let ci = VkXcbSurfaceCreateInfoKHR { s_type: 1_000_005_000, connection: ptr::with_exposed_provenance_mut(connection), window, ..Zero::ZERO };
                    // SAFETY: caller-owned live `xcb_connection_t*` and `xcb_window_t`; stack create-info.
                    unsafe { (xcb.create)(self.instance, &ci, null(), &mut handle) }
                })
            }
            VulkanSurfaceSource::Native(NativeSurface::Wayland { display, surface }) if display != 0 && surface != 0 => {
                self.wayland.map(|wl| {
                    let ci = VkWaylandSurfaceCreateInfoKHR { s_type: 1_000_006_000, display: ptr::with_exposed_provenance_mut(display), surface: ptr::with_exposed_provenance_mut(surface), ..Zero::ZERO };
                    // SAFETY: caller-owned live wl_display* and wl_surface* (NativeSurface contract); stack create-info.
                    unsafe { (wl.create)(self.instance, &ci, null(), &mut handle) }
                })
            }
            _ => None,
        };
        vk("vkCreate*SurfaceKHR", created.ok_or(FfiError::Backend("null or unsupported native surface"))?)?;
        Ok(handle)
    }

    fn attach_surface_source(&mut self, source: VulkanSurfaceSource, width: u32, height: u32, transparent: bool) -> Result<(), FfiError> {
        self.detach_surface();
        let (Some(wsi), true) = (self.wsi, self.sc.is_some()) else { return Err(FfiError::Backend("VK_KHR_surface / VK_KHR_swapchain unavailable")) };
        let handle = self.create_vk_surface(source)?;
        self.swapchain = Some(Swapchain { source: Some(source), surface: handle, requested: [width, height], transparent, ..Swapchain::default() });
        let mut supported = 0u32;
        // SAFETY: live physical device, queue family index and surface; valid out-pointer.
        let r = unsafe { (wsi.surface_support)(self.phys, self.family, handle, &mut supported) };
        let built = if r != VK_SUCCESS || supported == 0 { Err(FfiError::Backend("queue family cannot present to this surface")) } else { self.rebuild_swapchain() };
        if built.is_err() { self.detach_surface(); }
        built
    }

    /// Creates a surface for `surface` and a swapchain sized `width` x `height` (or the window's extent).
    /// Null handles, platforms without a loaded `VK_KHR_*_surface`, and queues that cannot present are errors.
    pub fn attach_surface(&mut self, surface: NativeSurface, width: u32, height: u32) -> Result<(), FfiError> {
        self.attach_surface_with_alpha(surface, width, height, false)
    }

    /// Like [`Self::attach_surface`], selecting transparent `composite_alpha` when `transparent` is `true`.
    pub fn attach_surface_with_alpha(&mut self, surface: NativeSurface, width: u32, height: u32, transparent: bool) -> Result<(), FfiError> {
        self.attach_surface_source(VulkanSurfaceSource::Native(surface), width, height, transparent)
    }

    /// Attaches a `VK_KHR_xcb_surface` from a caller-owned `xcb_connection_t*` and `xcb_window_t`.
    pub fn attach_xcb_surface(&mut self, connection: usize, window: u32, width: u32, height: u32) -> Result<(), FfiError> {
        self.attach_xcb_surface_with_alpha(connection, window, width, height, false)
    }

    /// Like [`Self::attach_xcb_surface`], selecting transparent `composite_alpha` when `transparent` is `true`.
    pub fn attach_xcb_surface_with_alpha(&mut self, connection: usize, window: u32, width: u32, height: u32, transparent: bool) -> Result<(), FfiError> {
        if width == 0 || height == 0 { return Err(FfiError::InvalidDimensions { width, height }); }
        self.attach_surface_source(VulkanSurfaceSource::Xcb { connection, window }, width, height, transparent)
    }

    /// Toggles transparent swapchain compositing on an attached surface (rebuilds on next frame).
    pub fn set_surface_transparent(&mut self, transparent: bool) {
        if let Some(s) = self.swapchain.as_mut() && s.transparent != transparent {
            s.transparent = transparent;
            s.dirty = true;
            self.ages.invalidate();
        }
    }

    /// Destroys the swapchain and surface; later frames render offscreen.
    pub fn detach_surface(&mut self) {
        let (Some(mut s), Some(sc), Some(wsi), Ok((f, _))) = (self.swapchain.take(), self.sc, self.wsi, self.fns()) else { return };
        // SAFETY: drains all queue work, including presentation, before destroying WSI objects.
        unsafe { let _ = (f.device_wait_idle)(self.device); }
        self.release_swapchain_images(&f, &sc, &mut s);
        self.ages.reset(1, self.post.extent);
        // SAFETY: both handles belong to this device / instance, are idle, and are destroyed once (swapchain first).
        unsafe {
            if s.handle != 0 { (sc.destroy_swapchain)(self.device, s.handle, null()); }
            if s.surface != 0 { (wsi.destroy_surface)(self.instance, s.surface, null()); }
        }
    }

    /// Whether a frame has bloomed (bloom levels are created on the first blooming frame).
    #[must_use] pub const fn bloom_allocated(&self) -> bool { self.post.bloom[0].image != 0 }
    /// How many times the offscreen output image was created, its size-classed capacity, and the post-set generation.
    #[must_use] pub const fn post_output_recreates(&self) -> u64 { self.post.output_recreates }
    #[must_use] pub const fn post_output_cap(&self) -> [u32; 2] { self.post.cap }
    #[must_use] pub const fn post_generation(&self) -> u64 { self.post.generation }

    #[must_use] pub fn swapchain_status(&self) -> Option<SwapchainStatus> {
        self.swapchain.as_ref().map(|s| SwapchainStatus { extent: s.extent, format: s.format, image_count: s.images.len(), presents: s.presents, rebuilds: s.rebuilds })
    }

    fn release_swapchain_images(&self, f: &VkDeviceFns, sc: &VkSwapchainFns, s: &mut Swapchain) {
        let mut cache = self.rp_cache.borrow_mut();
        // SAFETY: views and semaphores belong to this device, are idle (callers wait idle), and are destroyed once.
        unsafe {
            for (_, view, sem) in s.images.drain(..) {
                cache.destroy_view_fbs(self.device, f, view);
                (f.destroy_image_view)(self.device, view, null());
                if sem != 0 { (sc.destroy_semaphore)(self.device, sem, null()); }
            }
            for a in s.acquire { if a != 0 { (sc.destroy_semaphore)(self.device, a, null()); } }
        }
        s.acquire = [0; FRAMES_IN_FLIGHT];
    }

    fn semaphore(&self, sc: &VkSwapchainFns) -> Result<VkHandle, FfiError> {
        let mut sem = 0;
        // SAFETY: stack create-info (VkSemaphoreCreateInfo has the fence create-info layout); valid out-pointer.
        vk("vkCreateSemaphore", unsafe { (sc.create_semaphore)(self.device, &VkFenceCreateInfo { s_type: 9, ..Zero::ZERO }, null(), &mut sem) })?;
        Ok(sem)
    }

    /// Destroys the lost swapchain and `VkSurfaceKHR` (in Vulkan spec order) and recreates a fresh
    /// `VkSurfaceKHR` from the retained native window handle without tearing down [`VulkanDevice`].
    fn recreate_surface(&self, f: &VkDeviceFns, wsi: &VkSurfaceFns, sc: &VkSwapchainFns, s: &mut Swapchain) -> Result<(), FfiError> {
        // SAFETY: live device; drains presentation before destroying swapchain and surface.
        vk("vkDeviceWaitIdle", unsafe { (f.device_wait_idle)(self.device) })?;
        self.release_swapchain_images(f, sc, s);
        let old_sc = core::mem::take(&mut s.handle);
        let old_surf = core::mem::take(&mut s.surface);
        // SAFETY: swapchain is destroyed before its surface (VUID-vkDestroySurfaceKHR-surface-01266).
        unsafe {
            if old_sc != 0 { (sc.destroy_swapchain)(self.device, old_sc, null()); }
            if old_surf != 0 { (wsi.destroy_surface)(self.instance, old_surf, null()); }
        }
        let source = s.source.ok_or(FfiError::Backend("missing native surface handle for recovery"))?;
        let new_surface = self.create_vk_surface(source)?;
        let mut supported = 0u32;
        // SAFETY: live physical device, queue family, and newly created surface; valid out-pointer.
        let r = unsafe { (wsi.surface_support)(self.phys, self.family, new_surface, &mut supported) };
        if r != VK_SUCCESS || supported == 0 {
            // SAFETY: fresh surface has no child swapchain; destroy on validation failure.
            unsafe { (wsi.destroy_surface)(self.instance, new_surface, null()) };
            return Err(if r != VK_SUCCESS { FfiError::Vulkan { call: "vkGetPhysicalDeviceSurfaceSupportKHR", result: r } } else { FfiError::Backend("queue family cannot present to recreated surface") });
        }
        s.surface = new_surface;
        s.surface_lost = false;
        Ok(())
    }

    fn rebuild_swapchain(&mut self) -> Result<(), FfiError> {
        let (Some(wsi), Some(sc), Some(mut s)) = (self.wsi, self.sc, self.swapchain.take()) else { return Ok(()) };
        let built = self.build_swapchain(&wsi, &sc, &mut s);
        self.ages.reset(s.images.len() + 1, self.post.extent);
        self.swapchain = Some(s);
        built
    }

    /// The surface's capabilities and the extent a swapchain built now gets: the window's, or `requested` clamped
    /// when the surface leaves it to the swapchain.
    fn surface_extent(&self, wsi: &VkSurfaceFns, s: &Swapchain) -> Result<(VkSurfaceCapabilitiesKHR, [u32; 2]), FfiError> {
        let mut caps = VkSurfaceCapabilitiesKHR::ZERO;
        // SAFETY: live physical device and surface; valid out-pointer.
        vk("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", unsafe { (wsi.surface_caps)(self.phys, s.surface, &mut caps) })?;
        let (cur, lo, hi) = (caps.current_extent, caps.min_image_extent, caps.max_image_extent);
        let extent = if cur.width == u32::MAX { [s.requested[0].clamp(lo.width, hi.width.max(lo.width)), s.requested[1].clamp(lo.height, hi.height.max(lo.height))] } else { [cur.width, cur.height] };
        Ok((caps, extent))
    }

    /// Recreates the swapchain from the surface capabilities: UNORM BGRA/RGBA when offered, MAILBOX else
    /// FIFO, the window's extent (or `requested`). A zero extent (minimised) leaves no swapchain. Images are
    /// not clipped: a partial present keeps every pixel it does not redraw, covered or not.
    /// Automatically recovers once from `VK_ERROR_SURFACE_LOST_KHR` by recreating `VkSurfaceKHR`.
    fn build_swapchain(&self, wsi: &VkSurfaceFns, sc: &VkSwapchainFns, s: &mut Swapchain) -> Result<(), FfiError> {
        let (f, _) = self.fns()?;
        for attempt in 0..2 {
            if s.surface_lost || s.surface == 0 {
                self.recreate_surface(&f, wsi, sc, s)?;
            } else {
                // SAFETY: live device; drains presentation before the views and semaphores are destroyed.
                vk("vkDeviceWaitIdle", unsafe { (f.device_wait_idle)(self.device) })?;
                self.release_swapchain_images(&f, sc, s);
            }
            let (caps, extent) = match self.surface_extent(wsi, s) {
                Ok(v) => v,
                Err(FfiError::Vulkan { result: VK_ERROR_SURFACE_LOST_KHR, .. }) if attempt == 0 => {
                    s.surface_lost = true;
                    continue;
                }
                Err(e) => return Err(e),
            };
            // SAFETY: count query, then a fill of exactly `n` slots (`query_vec` contract), on the live surface.
            let (formats, modes) = unsafe { (query_vec(|n, p| (wsi.surface_formats)(self.phys, s.surface, n, p)), query_vec(|n, p| (wsi.present_modes)(self.phys, s.surface, n, p))) };
            let fmt = formats.iter().find(|f| matches!(f.format, 44 | 37) && f.color_space == 0).or(formats.first()).copied().ok_or(FfiError::Backend("surface reports no formats"))?;
            let old = core::mem::take(&mut s.handle);
            (s.dirty, s.extent) = (false, extent);
            let mut handle = 0;
            let composite_alpha = pick_composite_alpha(caps.supported_composite_alpha, s.transparent);
            let present_mode = if modes.contains(&1) { 1 } else { 2 };
            let r = if extent.contains(&0) { VK_SUCCESS } else {
                let ci = VkSwapchainCreateInfoKHR { s_type: 1_000_001_000, surface: s.surface, min_image_count: (caps.min_image_count + 1).min(if caps.max_image_count == 0 { u32::MAX } else { caps.max_image_count }),
                    image_format: fmt.format, image_color_space: fmt.color_space, image_extent: VkExtent2D { width: extent[0], height: extent[1] }, image_array_layers: 1, image_usage: 0x10 | (caps.supported_usage_flags & 0x2),
                    pre_transform: caps.current_transform, composite_alpha,
                    present_mode, clipped: 0, old_swapchain: old, ..Zero::ZERO };
                // SAFETY: stack create-info naming the live surface and the retired swapchain; valid out-pointer.
                unsafe { (sc.create_swapchain)(self.device, &ci, null(), &mut handle) }
            };
            // SAFETY: the retired swapchain is idle (device waited) and destroyed once.
            if old != 0 { unsafe { (sc.destroy_swapchain)(self.device, old, null()) }; }
            if r == VK_ERROR_SURFACE_LOST_KHR && attempt == 0 {
                s.surface_lost = true;
                continue;
            }
            vk("vkCreateSwapchainKHR", r)?;
            if handle == 0 { return Ok(()); }
            (s.handle, s.format, s.srgb_hw, s.copy_dst, s.composite_alpha, s.present_mode, s.rebuilds) = (handle, fmt.format, matches!(fmt.format, 43 | 50), caps.supported_usage_flags & 0x2 != 0, composite_alpha, present_mode, s.rebuilds + 1);
            for a in &mut s.acquire { *a = self.semaphore(sc)?; }
            // SAFETY: count query, then a fill of exactly `n` slots (`query_vec` contract), on the new swapchain.
            for image in query_vec(|n, p| unsafe { (sc.swapchain_images)(self.device, handle, n, p) }) {
                let view = self.image_view(&f, image, fmt.format)?;
                s.images.push((image, view, 0));
                let done = self.semaphore(sc)?;
                if let Some(last) = s.images.last_mut() { last.2 = done; }
            }
            return Ok(());
        }
        Err(FfiError::Vulkan { call: "vkCreateSwapchainKHR", result: VK_ERROR_SURFACE_LOST_KHR })
    }

    fn queue_present(&mut self, index: u32, wait: VkHandle) -> Result<(), FfiError> {
        let (Some(sc), Some(s)) = (self.sc, self.swapchain.as_mut()) else { return Ok(()) };
        let info = VkPresentInfoKHR { s_type: 1_000_001_001, wait_semaphore_count: 1, p_wait_semaphores: &wait, swapchain_count: 1, p_swapchains: &s.handle, p_image_indices: &index, ..Zero::ZERO };
        // SAFETY: `index` was acquired this frame and `wait` is signalled by the completed submit; stack info.
        let r = unsafe { (sc.queue_present)(self.queue, &info) };
        match r {
            VK_SUCCESS | VK_SUBOPTIMAL_KHR => { s.presents += 1; s.recheck |= r == VK_SUBOPTIMAL_KHR; Ok(()) }
            VK_ERROR_SURFACE_LOST_KHR => { s.surface_lost = true; s.dirty = true; Ok(()) }
            VK_ERROR_OUT_OF_DATE_KHR => { s.dirty = true; Ok(()) }
            r => Err(FfiError::Vulkan { call: "vkQueuePresentKHR", result: r }),
        }
    }

    /// Copies `image` (resting in `COLOR_ATTACHMENT_OPTIMAL`) back as `bpp`-byte texels, row-major.
    fn read_image(&mut self, image: VkImage, [w, h]: [u32; 2], bpp: usize) -> Result<Vec<u8>, FfiError> {
        self.finish()?;
        let len = (w as usize).saturating_mul(h as usize).saturating_mul(bpp);
        self.ensure_staging(0, len.div_ceil(FRAMES_IN_FLIGHT))?;
        let st = self.staging;
        if len > st.capacity - st.atlas_offset { return Err(FfiError::AtlasStagingFull { required: len, capacity: st.capacity - st.atlas_offset }); }
        self.submit([0; 2], |_, f, c, cmd| {
            image_barrier(c, cmd, image, [L_COLOR, L_TRANSFER_SRC], [A_COLOR_WRITE, A_TRANSFER_READ], [S_COLOR_OUT, S_TRANSFER]);
            let region = VkBufferImageCopy { buffer_offset: st.atlas_offset as u64, image_subresource: COLOR_LAYERS, image_extent: VkExtent3D { width: w, height: h, depth: 1 }, ..Zero::ZERO };
            // SAFETY: recording buffer; image in TRANSFER_SRC layout; `len` bytes fit after `atlas_offset` (checked).
            unsafe { (f.cmd_copy_image_to_buffer)(cmd, image, L_TRANSFER_SRC, st.buffer, 1, &region) };
            let host = VkMemoryBarrier { s_type: 46, p_next: null(), src_access_mask: A_TRANSFER_WRITE, dst_access_mask: A_HOST_READ };
            // SAFETY: recording buffer; one stack memory barrier making the copy host-visible.
            unsafe { (c.cmd_pipeline_barrier)(cmd, S_TRANSFER, S_HOST, 0, 1, &host, 0, null(), 0, null()) };
            image_barrier(c, cmd, image, [L_TRANSFER_SRC, L_COLOR], [A_TRANSFER_READ, A_COLOR_READ | A_COLOR_WRITE], [S_TRANSFER, S_COLOR_OUT]);
            Ok(())
        })?;
        // SAFETY: the mapping spans `capacity` bytes, `atlas_offset + len <= capacity` was checked, and the
        // fence wait plus host barrier made the copy visible; no GPU work is pending on this range.
        Ok(unsafe { core::slice::from_raw_parts(st.ptr.add(st.atlas_offset), len) }.to_vec())
    }

    /// Copies back the scene target the last frame drew into, as linear premultiplied RGBA (row-major): the
    /// RGBA16F target of an HDR frame as stored, or the 8-bit sRGB target of a direct frame decoded to linear
    /// (BGRA reordered), so a caller compares the same thing on both paths.
    pub fn read_target_linear(&mut self) -> Result<Vec<[f32; 4]>, FfiError> {
        let Some((extent, img)) = self.target else { return Err(FfiError::Backend("no render target yet")) };
        if self.fresh_target { return Err(FfiError::Backend("render target has not been rendered yet")); }
        if self.target_format == TARGET_FORMAT {
            return Ok(self.read_image(img.image, extent, 8)?.as_chunks::<8>().0.iter().map(|t| [0, 1, 2, 3].map(|i| f16_to_f32(u16::from_le_bytes([t[2 * i], t[2 * i + 1]])))).collect());
        }
        // The sRGB format stores the encoded linear premultiplied colour; alpha is stored linearly.
        let lut: [f32; 256] = core::array::from_fn(|b| { let c = b as f32 / 255.0; if c <= 0.040_45 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) } });
        let order = if self.target_format == 50 { [2, 1, 0] } else { [0, 1, 2] };
        Ok(self.read_image(img.image, extent, 4)?.as_chunks::<4>().0.iter().map(|t| { let [r, g, b] = order.map(|i| lut[usize::from(t[i])]); [r, g, b, f32::from(t[3]) / 255.0] }).collect())
    }

    /// Copies the last offscreen present output back as RGBA8 (sRGB-encoded, straight alpha).
    pub fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
        if !self.post.presented { return Err(FfiError::Backend("no offscreen present since the last resize")); }
        self.read_image(self.post.output.image, self.post.extent, 4)
    }
}

impl Drop for VulkanDevice {
    fn drop(&mut self) {
        self.detach_surface();
        if let Ok((f, _)) = self.fns() {
            let d = self.device;
            let pipes = [self.glyph_bake_pipe, self.stroke_cov_pipe, self.post_pipes[0], self.post_pipes[1], self.post_pipes[2]].into_iter().chain(self.post.present_pipes.iter().map(|&(_, p)| p)).chain(self.quad_pipes.iter().chain(&self.stroke_pipes).map(|&(_, _, p)| p)).chain(self.blended_pipes.iter().map(|s| s.5)).chain(self.effect_shaders.iter().map(|s| s.2));
            self.save_pipeline_cache(&f);
            // SAFETY: every handle below was created on `d`, is destroyed exactly once, and the device is idle.
            unsafe {
                let _ = (f.device_wait_idle)(d);
            }
            if let Some(mut comp) = self.compute.take() { comp.destroy(self, &f); }
            // SAFETY: every handle below was created on `d`, is destroyed exactly once, and the device is idle.
            unsafe {
                for p in pipes { if p != 0 { (f.destroy_pipeline)(d, p, null()); } }
                if self.pipeline_cache != 0 { (f.destroy_pipeline_cache)(d, self.pipeline_cache, null()); }
                for l in [self.layout, self.post_layouts[1]] { if l != 0 { (f.destroy_pipeline_layout)(d, l, null()); } }
                for m in self.modules.into_iter().chain(self.shader_modules.iter().map(|s| s.1)).chain(self.effect_shaders.iter().map(|s| s.1)) { if m != 0 { (f.destroy_shader_module)(d, m, null()); } }
                if self.pool_desc != 0 { (f.destroy_descriptor_pool)(d, self.pool_desc, null()); }
                for l in [self.set_layout, self.post_layouts[0]] { if l != 0 { (f.destroy_set_layout)(d, l, null()); } }
                if self.sampler != 0 { (f.destroy_sampler)(d, self.sampler, null()); }
            }
            let mut fx_pools = core::mem::take(&mut self.fx_pools);
            for pool in &mut fx_pools { pool.destroy(d, &f, |img| self.destroy_image(&f, img)); }
            let post = self.post.bloom.into_iter().chain([self.post.output, self.blur.1, self.glyph_atlas]);
            for img in self.dummies.into_iter().chain(post) { self.destroy_image(&f, img); }
            for img in core::mem::take(&mut self.atlases).into_iter().map(|a| a.1).chain(core::mem::take(&mut self.graveyard).into_iter().map(|g| g.1)) { self.destroy_image(&f, img); }
            if let Some((_, img)) = self.target.take() { self.destroy_image(&f, img); }
            if let Some((_, img)) = self.grown_from.take() { self.destroy_image(&f, img); }
            self.rp_cache.borrow_mut().destroy_all(d, &f);
            // SAFETY: spare blocks back no image (in-use pooled images freed theirs above); each is freed once.
            for m in core::mem::take(&mut self.recycled.spare) { unsafe { (f.free_memory)(d, m, null()) }; }
            self.destroy_staging(&f);
            let recs = core::mem::take(&mut self.records_buf);
            self.destroy_buffer(&f, recs);
            // SAFETY: as above; destroying the pool frees its command buffer.
            unsafe {
                for fence in [self.fence].into_iter().chain(self.slots.iter().map(|s| s.fence)) { if fence != 0 { (f.destroy_fence)(d, fence, null()); } }
                if self.timer.0 != 0 { (f.destroy_query_pool)(d, self.timer.0, null()); }
                if self.pool != 0 { (f.destroy_command_pool)(d, self.pool, null()); }
            }
        }
        // SAFETY: the device has no live children left; the instance outlives it and is destroyed last.
        if let Some(i) = self.ifns && !self.device.is_null() { unsafe { (i.destroy_device)(self.device, null()) }; }
        // SAFETY: the instance was created by `self.loader` and all its children are gone.
        if !self.instance.is_null() { unsafe { self.loader.destroy_instance(self.instance) }; }
    }
}

#[cfg(target_os = "linux")]
fn xlib_display_to_xcb_connection(display: usize) -> Result<*mut c_void, FfiError> {
    // SAFETY: loads system libX11-xcb with RTLD_NOW | RTLD_LOCAL to query `XGetXCBConnection` for a live `Display*`.
    let lib = unsafe { dlopen(c"libX11-xcb.so.1".as_ptr(), DLOPEN_RTLD_NOW_LOCAL) };
    if lib.is_null() { return Err(FfiError::Backend("libX11-xcb.so.1 unavailable for VK_KHR_xcb_surface fallback")); }
    // SAFETY: `lib` is a live dlopen handle; constant symbol name.
    let sym = unsafe { dlsym(lib, c"XGetXCBConnection".as_ptr()) };
    if sym.is_null() {
        // SAFETY: `lib` came from dlopen above and is closed once.
        unsafe { let _ = dlclose(lib); }
        return Err(FfiError::Backend("XGetXCBConnection missing"));
    }
    // SAFETY: `XGetXCBConnection` takes `Display*` and returns its owned `xcb_connection_t*`.
    let conn = unsafe {
        let f: unsafe extern "C" fn(*mut c_void) -> *mut c_void = core::mem::transmute(sym);
        f(ptr::with_exposed_provenance_mut(display))
    };
    // SAFETY: `lib` refcount balances the `dlopen` above; `conn` is owned by the caller's live `Display*`.
    unsafe { let _ = dlclose(lib); }
    if conn.is_null() { Err(FfiError::Backend("XGetXCBConnection returned null")) } else { Ok(conn) }
}

/// Records MORF commands into a Vulkan command buffer: Vulkan 1.1 `VkRenderPass` into the target,
/// ring uploads into the mapped staging buffer, and atlas rects via `vkCmdCopyBufferToImage`.
#[derive(Debug)]
pub struct VulkanFfiExecutor<'a> {
    cmd: VkCommandBuffer, fns: &'a VkCmdFns, rp: Option<RenderPassCtx<'a>>,
    pipelines: &'a [VkPipeline], blend_pipes: &'a [(Option<u32>, crate::BlendMode, VkPipeline, VkPipeline)], bindings: VulkanBindings, staging: VulkanStaging,
    atlases: &'a [(AtlasTextureDesc, VulkanImage)], target: VulkanTarget, target_format: u32, target_fb_extent: [u32; 2], blur_extent: [u32; 2],
    atlas_cursor: usize, pass_extent: [u32; 2], in_pass: bool, bound: bool,
    /// Currently bound pipeline in `cmd`, active quad/shader pipeline, optional 2nd-pass Multiply pipeline, and whether `bindings.set` is bound.
    cur_pipe: VkPipeline, active_pipe: VkPipeline, multiply_pass2: VkPipeline, set_bound: bool,
    /// Active target origin in viewport pixels (`[0, 0]` on main target, `[lx, ly]` inside a nested layer).
    origin: [u32; 2],
    /// The last scissor set (layers, backdrops, and union strokes restore it after their passes); scratch resources.
    scissor: VkRect2D, stroke: Option<VulkanStroke>, glyph_bake: Option<(VulkanImage, VkPipeline, u32, u32, bool)>,
    /// Active pooled layer stack: `(pool_idx, descriptor, saved_parent)`.
    layers: Vec<(usize, crate::GpuLayer, fx::SavedTarget)>,
    /// Borrowed per-frame pooled layer & effect runner.
    vfx: Option<fx::VulkanFx<'a>>,
    /// Dirty tile rects to clear to transparent `[0, 0, 0, 0]` via `vkCmdClearAttachments` on `LOAD_OP_LOAD` passes.
    clear_tiles: &'a [[u32; 4]],
}

impl<'a> VulkanFfiExecutor<'a> {
    /// # Safety
    /// `cmd` must be recording on the device owning every handle passed; `staging.ptr` must map
    /// `staging.capacity` writable bytes; `bindings` must hold the pipelines' layout and a set updated
    /// for this frame; atlas images must rest in `SHADER_READ_ONLY_OPTIMAL` and the target in
    /// `COLOR_ATTACHMENT_OPTIMAL`.
    #[must_use] pub unsafe fn new(cmd: VkCommandBuffer, fns: &'a VkCmdFns, pipelines: &'a [VkPipeline], bindings: VulkanBindings, staging: VulkanStaging, atlases: &'a [(AtlasTextureDesc, VulkanImage)], target: VulkanTarget) -> Self {
        Self { cmd, fns, rp: None, pipelines, blend_pipes: &[], bindings, staging, atlases, target, target_format: TARGET_FORMAT, target_fb_extent: target.extent, blur_extent: [0; 2], atlas_cursor: staging.atlas_offset, pass_extent: [0; 2], in_pass: false, bound: false, cur_pipe: 0, active_pipe: 0, multiply_pass2: 0, set_bound: false, origin: [0; 2], scissor: Zero::ZERO, stroke: None, glyph_bake: None, layers: Vec::new(), vfx: None, clear_tiles: &[] }
    }
    fn set_render_pass(&mut self, rp: RenderPassCtx<'a>, target_format: u32, target_fb_extent: [u32; 2], blur_extent: [u32; 2]) {
        (self.rp, self.target_format, self.target_fb_extent, self.blur_extent) = (Some(rp), target_format, target_fb_extent, blur_extent);
    }
    pub fn set_blend_pipes(&mut self, blend_pipes: &'a [(Option<u32>, crate::BlendMode, VkPipeline, VkPipeline)]) { self.blend_pipes = blend_pipes; }
    pub fn set_clear_tiles(&mut self, tiles: &'a [[u32; 4]]) { self.clear_tiles = tiles; }

    /// Queues a pre-pass GPU glyph-atlas bake `(atlas, pipe, first_prim, count, clear)` before the main pass.
    /// # Safety
    /// `atlas` must rest in `SHADER_READ_ONLY_OPTIMAL` and `pipe` must outlive `cmd`'s submit.
    pub unsafe fn set_glyph_bake(&mut self, bake: (VulkanImage, VkPipeline, u32, u32, bool)) { self.glyph_bake = Some(bake); }

    fn set_fx(&mut self, vfx: fx::VulkanFx<'a>) { self.vfx = Some(vfx); }

    /// Enables [`FfiExecutor::draw_stroke`].
    ///
    /// # Safety
    /// Every handle in `stroke` must be live on the device recording `cmd`; for union strokes, `scratch`
    /// must rest in `SHADER_READ_ONLY_OPTIMAL`, cover the stroke window, and be bound at quad binding 4.
    pub unsafe fn set_stroke(&mut self, stroke: VulkanStroke) { self.stroke = Some(stroke); }

    #[allow(clippy::too_many_arguments)]
    fn begin_pass_raw(&self, view: VkHandle, format: u32, fb_extent: [u32; 2], area: VkRect2D, load_op: u32, clear_color: [f32; 4]) -> Result<(), FfiError> {
        if let Some(rp) = self.rp {
            rp.begin(self.cmd, view, format, fb_extent, area, load_op, clear_color)
        } else {
            let att = VkRenderingAttachmentInfo { s_type: 1_000_044_001, image_view: view, image_layout: L_COLOR, load_op, store_op: 0, clear_value: clear_color, ..Zero::ZERO };
            let info = VkRenderingInfo { s_type: 1_000_044_000, render_area: area, layer_count: 1, color_attachment_count: 1, p_color_attachments: &att, ..Zero::ZERO };
            // SAFETY: mock/external `VkCmdFns` table without `RenderPassCtx`; stack structs outlive the call.
            unsafe { (self.fns.cmd_begin_rendering)(self.cmd, &info) };
            Ok(())
        }
    }

    fn end_pass_raw(&self) {
        if let Some(rp) = self.rp {
            rp.end(self.cmd);
        } else {
            // SAFETY: mock/external `VkCmdFns` table without `RenderPassCtx`.
            unsafe { (self.fns.cmd_end_rendering)(self.cmd) };
        }
    }

    /// Binds `pipe` with the frame's descriptor set (once per layout switch) and 16-byte push constants.
    fn bind_raw(&mut self, pipe: VkPipeline, push: [u32; 4]) {
        let b = self.bindings;
        // SAFETY: recording buffer inside an active render pass; pipeline and set use the quad layout; the push
        // range matches the layout's 16-byte vertex+fragment range.
        unsafe {
            if self.cur_pipe != pipe { (self.fns.cmd_bind_pipeline)(self.cmd, 0, pipe); self.cur_pipe = pipe; }
            if !self.set_bound { (self.fns.cmd_bind_descriptor_sets)(self.cmd, 0, b.layout, 0, 1, &b.set, 0, null()); self.set_bound = true; }
            (self.fns.cmd_push_constants)(self.cmd, b.layout, PUSH_STAGES, 0, 16, push.as_ptr().cast());
        }
    }

    /// Binds quad pipeline `pipe` with push constants `[w, h, origin_x, origin_y]`.
    fn bind_quad(&mut self, pipe: VkPipeline) {
        let ([w, h], [ox, oy]) = (self.pass_extent, self.origin);
        self.bind_raw(pipe, [(w as f32).to_bits(), (h as f32).to_bits(), (ox as f32).to_bits(), (oy as f32).to_bits()]);
    }

    fn reopen_parent_pass(&mut self, parent: fx::SavedTarget) -> Result<(), FfiError> {
        let full = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: parent.pass_extent[0], height: parent.pass_extent[1] } };
        let vp = VkViewport { x: 0.0, y: 0.0, width: parent.pass_extent[0] as f32, height: parent.pass_extent[1] as f32, min_depth: 0.0, max_depth: 1.0 };
        self.begin_pass_raw(parent.target.view, parent.format, parent.fb_extent, full, 0, [0.0; 4])?;
        // SAFETY: recording buffer inside the reopened render pass; parent target is in COLOR_ATTACHMENT_OPTIMAL.
        unsafe {
            (self.fns.cmd_set_viewport)(self.cmd, 0, 1, &vp);
            (self.fns.cmd_set_scissor)(self.cmd, 0, 1, &parent.scissor);
        }
        self.target = parent.target;
        self.target_format = parent.format;
        self.target_fb_extent = parent.fb_extent;
        self.pass_extent = parent.pass_extent;
        self.origin = parent.origin;
        self.scissor = parent.scissor;
        (self.cur_pipe, self.set_bound, self.multiply_pass2) = (0, false, 0);
        let first = *self.pipelines.first().ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
        self.active_pipe = first;
        self.bind_quad(first);
        self.bound = true;
        Ok(())
    }
}

impl FfiExecutor for VulkanFfiExecutor<'_> {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        validate_pass_dims(desc)?;
        if self.in_pass { return Err(FfiError::NestedRenderPass); }
        if desc.width > self.target.extent[0] || desc.height > self.target.extent[1] { return Err(FfiError::InvalidDimensions { width: desc.width, height: desc.height }); }
        if let Some((atlas, pipe, first, count, clear)) = self.glyph_bake.take() {
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            image_barrier(self.fns, self.cmd, atlas.image, [L_SHADER_READ, L_COLOR], [A_SHADER_READ, A_COLOR_WRITE], [S_FRAGMENT, S_COLOR_OUT]);
            let area = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: side, height: side } };
            let vp = VkViewport { x: 0.0, y: 0.0, width: side as f32, height: side as f32, min_depth: 0.0, max_depth: 1.0 };
            self.begin_pass_raw(atlas.view, 76, [side, side], area, u32::from(clear), [0.0; 4])?;
            // SAFETY: recording buffer inside the glyph-atlas render pass.
            unsafe { (self.fns.cmd_set_viewport)(self.cmd, 0, 1, &vp); (self.fns.cmd_set_scissor)(self.cmd, 0, 1, &area); }
            self.bind_raw(pipe, [(side as f32).to_bits(), (side as f32).to_bits(), (-1.0f32).to_bits(), 0]);
            // SAFETY: recording buffer inside glyph-atlas render pass with `pipe` and quad set bound.
            unsafe { (self.fns.cmd_draw)(self.cmd, 6, count, 0, first); }
            self.end_pass_raw();
            image_barrier(self.fns, self.cmd, atlas.image, [L_COLOR, L_SHADER_READ], [A_COLOR_WRITE, A_SHADER_READ], [S_COLOR_OUT, S_FRAGMENT]);
            self.cur_pipe = 0;
        }
        image_barrier(self.fns, self.cmd, self.target.image, [L_COLOR, L_COLOR], [A_COLOR_WRITE, A_COLOR_READ | A_COLOR_WRITE], [S_COLOR_OUT, S_COLOR_OUT]);
        let render_area = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: desc.width, height: desc.height } };
        let vp = VkViewport { x: 0.0, y: 0.0, width: desc.width as f32, height: desc.height as f32, min_depth: 0.0, max_depth: 1.0 };
        self.begin_pass_raw(self.target.view, self.target_format, self.target_fb_extent, render_area, u32::from(desc.clear_color.is_some()), desc.clear_color.unwrap_or([0.0; 4]))?;
        // SAFETY: recording buffer (constructor contract) inside active render pass; stack viewport.
        unsafe { (self.fns.cmd_set_viewport)(self.cmd, 0, 1, &vp); }
        if desc.clear_color.is_none() && !self.clear_tiles.is_empty() {
            let clear_att = VkClearAttachment { aspect_mask: 1, color_attachment: 0, clear_value: [0.0; 4] };
            let mut rects = [VkClearRect::ZERO; 16];
            let mut n = 0usize;
            for &[x, y, w, h] in self.clear_tiles {
                if n >= rects.len() { break; }
                let (x0, y0) = (x.min(desc.width), y.min(desc.height));
                let (x1, y1) = (x.saturating_add(w).min(desc.width), y.saturating_add(h).min(desc.height));
                if x1 > x0 && y1 > y0 {
                    rects[n] = VkClearRect {
                        rect: VkRect2D { offset: VkOffset2D { x: x0 as i32, y: y0 as i32 }, extent: VkExtent2D { width: x1 - x0, height: y1 - y0 } },
                        base_array_layer: 0,
                        layer_count: 1,
                    };
                    n += 1;
                }
            }
            if n > 0 {
                // SAFETY: recording buffer inside render pass with 1 color attachment; every rect is clamped
                // inside `[0..desc.width, 0..desc.height]` with `base_array_layer = 0, layer_count = 1`.
                unsafe { (self.fns.cmd_clear_attachments)(self.cmd, 1, &clear_att, n as u32, rects.as_ptr()) };
            }
        }
        (self.pass_extent, self.in_pass, self.bound, self.cur_pipe, self.active_pipe, self.set_bound) = ([desc.width, desc.height], true, false, 0, 0, false);
        Ok(())
    }
    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
        let vk_pipe = *self.pipelines.get(pipeline.0 as usize).ok_or(FfiError::UnknownPipeline(pipeline))?;
        self.active_pipe = vk_pipe;
        self.bind_quad(vk_pipe);
        (self.multiply_pass2, self.bound) = (0, true);
        Ok(())
    }
    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
        let (x, y, right, bottom) = validate_scissor_i32(rect)?;
        let [pw, ph] = self.pass_extent;
        if !self.in_pass || right as u32 > pw || bottom as u32 > ph { return Err(FfiError::ScissorOutOfBounds { rect, pass_w: pw, pass_h: ph }); }
        let vk_rect = VkRect2D { offset: VkOffset2D { x, y }, extent: VkExtent2D { width: rect.width, height: rect.height } };
        // SAFETY: recording buffer; stack rect inside the render area.
        unsafe { (self.fns.cmd_set_scissor)(self.cmd, 0, 1, &vk_rect) };
        self.scissor = vk_rect;
        Ok(())
    }
    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
        // Bytes written in place through `VulkanDevice::ring_mut` are already where the GPU reads them.
        if self.staging.ptr.wrapping_add(offset).cast_const() == bytes.as_ptr() && offset + bytes.len() <= self.staging.ring_capacity { return Ok(0); }
        copy_staging(self.staging.ptr, self.staging.ring_capacity, offset, bytes).map(|()| bytes.len())
    }
    fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
        if self.in_pass { return Err(FfiError::UploadInsideRenderPass); }
        let &(desc, img) = self.atlases.iter().find(|(d, _)| d.id == up.texture).ok_or(FfiError::UnknownAtlas(up.texture))?;
        let row_bytes = up.validate(&desc)?;
        let offset = self.atlas_cursor.next_multiple_of(16);
        self.atlas_cursor = offset + stage_atlas_rows(self.staging.ptr, self.staging.capacity, offset, row_bytes, &up, &desc)?;
        image_barrier(self.fns, self.cmd, img.image, [L_SHADER_READ, L_TRANSFER_DST], [A_SHADER_READ, A_TRANSFER_WRITE], [S_FRAGMENT, S_TRANSFER]);
        // Rect origin < texture extent, which Vulkan caps far below i32::MAX.
        let region = VkBufferImageCopy { buffer_offset: offset as u64, image_subresource: COLOR_LAYERS, image_offset: VkOffset3D { x: up.rect.x as i32, y: up.rect.y as i32, z: 0 },
            image_extent: VkExtent3D { width: up.rect.width, height: up.rect.height, depth: 1 }, ..Zero::ZERO };
        // SAFETY: recording buffer; image in TRANSFER_DST layout; the staged rows lie inside the buffer (checked).
        unsafe { (self.fns.cmd_copy_buffer_to_image)(self.cmd, self.staging.buffer, img.image, L_TRANSFER_DST, 1, &region) };
        image_barrier(self.fns, self.cmd, img.image, [L_TRANSFER_DST, L_SHADER_READ], [A_TRANSFER_WRITE, A_SHADER_READ], [S_TRANSFER, S_FRAGMENT]);
        Ok(())
    }
    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("DrawInstanced")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        if self.cur_pipe != self.active_pipe { self.bind_quad(self.active_pipe); }
        if self.multiply_pass2 != 0 {
            // Visage 2-pass premultiplied Multiply: per instance, draw Multiply then kMultiplyUncovered so
            // overlapping translucent primitives each complete their exact uncovered-destination term.
            for k in 0..draw.instance_count {
                let first = draw.first_instance + k;
                // SAFETY: recording buffer inside dynamic rendering; both pipelines share `self.bindings.layout`.
                unsafe {
                    (self.fns.cmd_draw)(self.cmd, draw.vertex_count, 1, draw.first_vertex, first);
                    (self.fns.cmd_bind_pipeline)(self.cmd, 0, self.multiply_pass2);
                    (self.fns.cmd_draw)(self.cmd, draw.vertex_count, 1, draw.first_vertex, first);
                    (self.fns.cmd_bind_pipeline)(self.cmd, 0, self.active_pipe);
                }
            }
            return Ok(());
        }
        // SAFETY: recording buffer inside dynamic rendering with a bound pipeline.
        unsafe { (self.fns.cmd_draw)(self.cmd, draw.vertex_count, draw.instance_count, draw.first_vertex, draw.first_instance) };
        Ok(())
    }
    fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("DrawStroke")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let st = self.stroke.ok_or(FfiError::Backend("stroke draw without stroke pipelines"))?;
        let [pw, ph] = self.pass_extent;
        if !stroke.union {
            self.bind_raw(st.direct, [(pw as f32).to_bits(), (ph as f32).to_bits(), stroke.target, if stroke.batch { 3 } else { 0 }]);
            // SAFETY: recording buffer inside dynamic rendering with stroke pipeline bound.
            unsafe { (self.fns.cmd_draw)(self.cmd, 6, stroke.segs, 0, 0) };
            return Ok(());
        }
        let [x0, y0, x1, y1] = stroke.window;
        if x0 >= x1 || y0 >= y1 || x1 > pw || y1 > ph || st.scratch.image == 0 { return Err(FfiError::InvalidDimensions { width: x1.saturating_sub(x0), height: y1.saturating_sub(y0) }); }
        let (c, cmd, target, scratch, ww, wh) = (self.fns, self.cmd, self.target, st.scratch, x1 - x0, y1 - y0);
        let blur_ext = [self.blur_extent[0].max(ww), self.blur_extent[1].max(wh)];
        self.end_pass_raw();
        image_barrier(c, cmd, scratch.image, [L_UNDEFINED, L_COLOR], [0, A_COLOR_WRITE], [S_FRAGMENT, S_COLOR_OUT]);
        let area = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: ww, height: wh } };
        let vp = VkViewport { x: 0.0, y: 0.0, width: ww as f32, height: wh as f32, min_depth: 0.0, max_depth: 1.0 };
        self.begin_pass_raw(scratch.view, TARGET_FORMAT, blur_ext, area, 1, [0.0; 4])?;
        // SAFETY: recording buffer inside scratch render pass; scratch covers `ww` x `wh`.
        unsafe { (c.cmd_set_viewport)(cmd, 0, 1, &vp); (c.cmd_set_scissor)(cmd, 0, 1, &area); }
        self.bind_raw(st.cov, [(ww as f32).to_bits(), (wh as f32).to_bits(), stroke.prim, 1]);
        // SAFETY: recording buffer inside scratch render pass with `st.cov` bound.
        unsafe { (c.cmd_draw)(cmd, 6, stroke.segs, 0, 0); }
        self.end_pass_raw();
        image_barrier(c, cmd, scratch.image, [L_COLOR, L_SHADER_READ], [A_COLOR_WRITE, A_SHADER_READ], [S_COLOR_OUT, S_FRAGMENT]);
        let full = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: pw, height: ph } };
        let vp = VkViewport { x: 0.0, y: 0.0, width: pw as f32, height: ph as f32, min_depth: 0.0, max_depth: 1.0 };
        self.begin_pass_raw(target.view, self.target_format, self.target_fb_extent, full, 0, [0.0; 4])?;
        // SAFETY: target rests in COLOR_ATTACHMENT_OPTIMAL; stack structs outlive the calls.
        unsafe { (c.cmd_set_viewport)(cmd, 0, 1, &vp); (c.cmd_set_scissor)(cmd, 0, 1, &self.scissor); }
        self.bind_raw(st.direct, [(pw as f32).to_bits(), (ph as f32).to_bits(), stroke.prim, 2]);
        // SAFETY: recording buffer inside target render pass with `st.direct` bound.
        unsafe { (c.cmd_draw)(cmd, 6, 1, 0, 0) };
        Ok(())
    }
    fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("BackdropBlur")); }
        if !self.bound { return Err(FfiError::NoPipelineBound); }
        let parent = fx::SavedTarget { target: self.target, format: self.target_format, fb_extent: self.target_fb_extent, pass_extent: self.pass_extent, origin: self.origin, scissor: self.scissor };
        let (c, cmd) = (self.fns, self.cmd);
        let bd = {
            let vfx = self.vfx.as_ref().ok_or(FfiError::Backend("backdrop effect without VulkanFx"))?;
            *vfx.fx.backdrops.iter().find(|b| b.prim == barrier.prim).ok_or(FfiError::Backend("missing GpuBackdrop for barrier"))?
        };
        self.end_pass_raw();
        self.vfx.as_mut().ok_or(FfiError::Backend("backdrop effect without VulkanFx"))?.backdrop_effect(c, cmd, bd, parent)?;
        self.reopen_parent_pass(parent)
    }
    fn bind_shader(&mut self, slot: Option<u32>, blend: crate::BlendMode) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("BindShader")); }
        let &(_, _, pipe, pass2) = self.blend_pipes.iter().find(|e| e.0 == slot && e.1 == blend).ok_or(FfiError::Backend("shader/blend pipeline missing"))?;
        self.active_pipe = pipe;
        self.bind_quad(pipe);
        (self.multiply_pass2, self.bound) = (pass2, true);
        Ok(())
    }
    fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("PushLayer")); }
        let parent = fx::SavedTarget { target: self.target, format: self.target_format, fb_extent: self.target_fb_extent, pass_extent: self.pass_extent, origin: self.origin, scissor: self.scissor };
        let (c, cmd) = (self.fns, self.cmd);
        let layer = {
            let vfx = self.vfx.as_ref().ok_or(FfiError::Backend("PushLayer without VulkanFx"))?;
            *vfx.fx.layers.get(layer_id as usize).ok_or(FfiError::Backend("layer index out of range"))?
        };
        self.end_pass_raw();
        let (pool_idx, target, fb_extent) = self.vfx.as_mut().ok_or(FfiError::Backend("PushLayer without VulkanFx"))?.push_layer(c, cmd, layer)?;
        self.layers.push((pool_idx, layer, parent));
        self.target = target;
        self.target_format = TARGET_FORMAT;
        self.target_fb_extent = fb_extent;
        self.pass_extent = target.extent;
        self.origin = [layer.rect[0], layer.rect[1]];
        self.scissor = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: target.extent[0], height: target.extent[1] } };
        (self.cur_pipe, self.set_bound, self.multiply_pass2) = (0, false, 0);
        let first = *self.pipelines.first().ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
        self.active_pipe = first;
        self.bind_quad(first);
        self.bound = true;
        Ok(())
    }
    fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::CommandOutsideRenderPass("PopLayer")); }
        let (pool_idx, layer, parent) = self.layers.pop().ok_or(FfiError::Backend("PopLayer without matching PushLayer"))?;
        let (c, cmd) = (self.fns, self.cmd);
        self.end_pass_raw();
        self.vfx.as_mut().ok_or(FfiError::Backend("PopLayer without VulkanFx"))?.pop_layer(c, cmd, pool_idx, layer, parent)?;
        self.reopen_parent_pass(parent)
    }
    fn end_render_pass(&mut self) -> Result<(), FfiError> {
        if !self.in_pass { return Err(FfiError::NoActiveRenderPass); }
        self.end_pass_raw();
        (self.in_pass, self.bound) = (false, false);
        Ok(())
    }
    /// Offscreen target: presentation to a swapchain is the caller's job.
    fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> { if self.in_pass { Err(FfiError::PresentInsideRenderPass) } else { Ok(()) } }
    fn finish(&mut self) -> Result<(), FfiError> { if self.in_pass { Err(FfiError::UnclosedRenderPass) } else { Ok(()) } }
}

/// Hardware Vulkan color blend attachment matching Visage's `blendModeValue` + `kMultiplyUncovered` + `Screen`.
fn blend_attachment(blend: crate::BlendMode, uncovered: bool) -> VkPipelineColorBlendAttachmentState {
    use crate::BlendMode as B;
    // VkBlendFactor: ZERO=0, ONE=1, SRC_COLOR=2, ONE_MINUS_SRC_COLOR=3, DST_COLOR=4,
    //                SRC_ALPHA=6, ONE_MINUS_SRC_ALPHA=7, ONE_MINUS_DST_ALPHA=9.
    // VkBlendOp: ADD=0, REVERSE_SUBTRACT=2.
    let (en, sc, dc, oc, sa, da, oa, mask) = if uncovered {
        (1, 9, 1, 0, 9, 1, 0, 0xf)
    } else {
        match blend {
            B::SrcOver | B::Overlay => (1, 1, 7, 0, 1, 7, 0, 0xf),
            B::Opaque => (0, 1, 0, 0, 1, 0, 0, 0xf),
            B::Add => (1, 1, 1, 0, 1, 1, 0, 0xf),
            B::Sub => (1, 1, 1, 2, 0, 1, 0, 0xf),
            B::Multiply => (1, 4, 7, 0, 0, 1, 0, 0xf),
            B::Screen => (1, 1, 3, 0, 1, 7, 0, 0xf),
            B::MaskAdd => (1, 1, 7, 0, 1, 7, 0, 0x8),
            B::MaskRemove => (1, 1, 1, 2, 1, 1, 2, 0x8),
            B::MaskMult => (1, 0, 6, 0, 0, 6, 0, 0xf),
        }
    };
    VkPipelineColorBlendAttachmentState {
        blend_enable: en, src_color_blend_factor: sc, dst_color_blend_factor: dc, color_blend_op: oc,
        src_alpha_blend_factor: sa, dst_alpha_blend_factor: da, alpha_blend_op: oa, color_write_mask: mask,
    }
}

#[cfg(test)]
mod composite_alpha_tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::PathBuf;

    #[test]
    fn pick_composite_alpha_prefers_premultiplied_when_transparent_and_opaque_otherwise() {
        // Wayland Mesa WSI typical mask: OPAQUE (1) | PRE_MULTIPLIED (2)
        assert_eq!(pick_composite_alpha(1 | 2, false), 1);
        assert_eq!(pick_composite_alpha(1 | 2, true), 2);
        // X11 typical mask: OPAQUE (1) | INHERIT (8)
        assert_eq!(pick_composite_alpha(1 | 8, false), 1);
        assert_eq!(pick_composite_alpha(1 | 8, true), 8);
        // All bits supported
        assert_eq!(pick_composite_alpha(1 | 2 | 4 | 8, false), 1);
        assert_eq!(pick_composite_alpha(1 | 2 | 4 | 8, true), 2);
        // Only POST_MULTIPLIED (4) + OPAQUE (1)
        assert_eq!(pick_composite_alpha(1 | 4, true), 4);
        assert_eq!(pick_composite_alpha(1 | 4, false), 1);
        // Only OPAQUE supported or empty mask fallback
        assert_eq!(pick_composite_alpha(1, true), 1);
        assert_eq!(pick_composite_alpha(0, true), 1);
        assert_eq!(pick_composite_alpha(0, false), 1);
    }

    #[test]
    fn syncval_wait_stage_mask_includes_transfer_bit_for_direct_ldr_copy() {
        // VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT = 0x400, VK_PIPELINE_STAGE_TRANSFER_BIT = 0x1000
        let direct = swapchain_wait_stage_mask(true);
        assert_ne!(direct & S_TRANSFER, 0, "direct LDR vkCmdCopyImage must wait on VK_PIPELINE_STAGE_TRANSFER_BIT");
        assert_ne!(direct & S_COLOR_OUT, 0, "direct mask must also cover VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT");
        assert_eq!(direct, 0x1400);

        let hdr_post = swapchain_wait_stage_mask(false);
        assert_eq!(hdr_post, S_COLOR_OUT);
    }

    #[test]
    fn surface_lost_and_out_of_date_are_recoverable_never_device_lost() {
        assert!(is_recoverable_surface_error(VK_ERROR_SURFACE_LOST_KHR));
        assert!(is_recoverable_surface_error(VK_ERROR_OUT_OF_DATE_KHR));
        assert!(is_recoverable_surface_error(VK_ERROR_NATIVE_WINDOW_IN_USE_KHR));
        assert!(!is_recoverable_surface_error(VK_ERROR_DEVICE_LOST));
        assert!(!is_recoverable_surface_error(-1));

        assert!(!is_fatal_vulkan_error(&FfiError::Vulkan {
            call: "vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
            result: VK_ERROR_SURFACE_LOST_KHR,
        }));
        assert!(!is_fatal_vulkan_error(&FfiError::Vulkan {
            call: "vkAcquireNextImageKHR",
            result: VK_ERROR_OUT_OF_DATE_KHR,
        }));
        assert!(is_fatal_vulkan_error(&FfiError::Vulkan {
            call: "vkQueueSubmit",
            result: VK_ERROR_DEVICE_LOST,
        }));
        assert!(!is_fatal_vulkan_error(&FfiError::NeedsFullFrame));
    }

    #[test]
    fn vk_cmd_fns_load_v11_succeeds_without_vulkan_1_3_dynamic_rendering_symbols() {
        unsafe extern "system" fn dummy_fn() {}
        // Mock a strict Vulkan 1.1 driver that returns NULL for vkCmdBeginRendering / vkCmdEndRendering.
        // SAFETY: dummy function pointer is never invoked; only table resolution is tested.
        let loaded = unsafe {
            VkCmdFns::load_v11(|name| {
                if name == c"vkCmdBeginRendering" || name == c"vkCmdEndRendering" {
                    None
                } else {
                    Some(dummy_fn)
                }
            })
        };
        assert!(loaded.is_some(), "Vulkan 1.1 device must load without Vulkan 1.3 dynamic rendering entry points");

        // Missing a mandatory Vulkan 1.0/1.1 core command must still fail cleanly.
        // SAFETY: as above.
        let missing = unsafe {
            VkCmdFns::load_v11(|name| if name == c"vkCmdDraw" { None } else { Some(dummy_fn) })
        };
        assert!(missing.is_none());
    }

    #[test]
    fn pipeline_cache_tmp_paths_are_unique_across_threads_and_calls() {
        let base = PathBuf::from("/tmp/morf-vk-test/vk-pso-1002-744c.bin");
        let pid_tag = format!(".tmp.{}.", std::process::id());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let b = base.clone();
                std::thread::spawn(move || (0..16).map(|_| unique_cache_tmp_path(&b)).collect::<Vec<_>>())
            })
            .collect();
        let mut seen = HashSet::new();
        for h in handles {
            for p in h.join().expect("thread") {
                assert_eq!(p.parent(), base.parent());
                let name = p.file_name().expect("file_name").to_string_lossy();
                assert!(name.starts_with("vk-pso-1002-744c.bin.tmp."), "unexpected tmp format: {name}");
                assert!(name.contains(&pid_tag), "tmp path missing pid: {name}");
                // Expect `.tmp.<pid>.<tid>.<seq>` suffix (3 dot-separated numeric components after `.tmp.`).
                let suffix = name.split_once(".tmp.").expect(".tmp. marker").1;
                let parts: Vec<_> = suffix.split('.').collect();
                assert_eq!(parts.len(), 3, "expected <pid>.<tid>.<seq>, got {suffix}");
                assert!(parts.iter().all(|s| s.parse::<u64>().is_ok()), "non-numeric suffix {suffix}");
                assert!(seen.insert(p), "duplicate pipeline cache temp path generated");
            }
        }
        assert_eq!(seen.len(), 64);
    }

    #[test]
    fn vulkan_1_1_renderpass_framebuffer_lifecycle_and_xcb_guards_on_real_gpu() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            assert!(std::env::var_os("MORF_REQUIRE_GPU").is_none(), "MORF_REQUIRE_GPU=1 set but no Vulkan 1.1+ adapter");
            return;
        };
        assert_eq!(dev.cached_render_pass_count(), 0);
        assert_eq!(dev.cached_framebuffer_count(), 0);

        // XCB surface guards: null handles or zero dimensions fail cleanly without touching device state.
        assert!(matches!(dev.attach_xcb_surface(0, 1, 64, 64), Err(FfiError::Backend(_))));
        assert!(matches!(dev.attach_xcb_surface(1, 0, 64, 64), Err(FfiError::Backend(_))));
        assert!(matches!(dev.attach_xcb_surface(1, 1, 0, 64), Err(FfiError::InvalidDimensions { .. })));

        // Render two frames across a target resize so VkRenderPass + VkFramebuffer caching and
        // framebuffer eviction on target retirement are both exercised on real Vulkan hardware.
        dev.set_present_config(Some(PresentConfig { direct: false, ..PresentConfig::default() }));
        let mut enc = crate::CommandEncoder::with_capacity(16);
        let ring = dev.ring_mut(1024).expect("ring");
        ring[..64].fill(0);
        let slices = [
            crate::RingSlice { epoch: 1, slot_index: 0, offset_bytes: 0, len_bytes: 32, element_count: 1 },
            crate::RingSlice { epoch: 1, slot_index: 0, offset_bytes: 256, len_bytes: 48, element_count: 1 },
        ];
        let stream1 = enc.encode_frame(1, [64, 64], &crate::FrameDamage::Full, &slices, 0, 0, &[]).expect("encode 1");
        dev.execute(&stream1, [(0, 32), (256, 48)], &[], &[], Some([0.1, 0.2, 0.3, 1.0]), [64, 64], 0.5, None, &[]).expect("exec 1");
        assert!(dev.cached_render_pass_count() >= 2, "expected cached VkRenderPass for target + output formats");
        let fbs_before = dev.cached_framebuffer_count();
        assert!(fbs_before >= 2, "expected cached VkFramebuffer for target + offscreen output");

        // Growing past the 256px size-class triggers target + output reallocation and retires old framebuffers.
        let stream2 = enc.encode_frame(2, [320, 320], &crate::FrameDamage::Full, &slices, 0, 0, &[]).expect("encode 2");
        dev.execute(&stream2, [(0, 32), (256, 48)], &[], &[], Some([0.2, 0.3, 0.4, 1.0]), [320, 320], 0.5, None, &[]).expect("exec 2");
        dev.finish().expect("finish");
        assert_eq!(
            dev.cached_framebuffer_count(),
            fbs_before,
            "retired target/output framebuffers must be evicted instead of leaking across resizes",
        );

        // Simulate a lost surface state (missing valid native handle) and verify begin_present degrades
        // cleanly to offscreen output without marking the device lost or failing execution.
        if dev.supports_presentation() {
            dev.swapchain = Some(Swapchain {
                source: Some(VulkanSurfaceSource::Native(NativeSurface::Xlib { display: 0, window: 0 })),
                surface: 0,
                handle: 0,
                requested: [320, 320],
                dirty: true,
                surface_lost: true,
                ..Swapchain::default()
            });
            let stream3 = enc.encode_frame(3, [320, 320], &crate::FrameDamage::Full, &slices, 0, 0, &[]).expect("encode 3");
            dev.execute(&stream3, [(0, 32), (256, 48)], &[], &[], Some([0.3, 0.4, 0.5, 1.0]), [320, 320], 0.5, None, &[])
                .expect("surface-lost recovery failure must not kill VulkanDevice");
            dev.finish().expect("device still healthy after surface-lost frame");
            dev.swapchain = None;
        }
    }
}
