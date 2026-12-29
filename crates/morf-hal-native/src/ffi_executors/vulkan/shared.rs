//! Process-local shared Vulkan instance, physical/logical device, serialized queue, pipeline cache,
//! compiled shader/pipeline store, WSI loaders (including `swapchain_maintenance1`), and block
//! memory suballocator.
//!
//! Mirrors the `SharedD3d11` `Weak`-cached singleton lifecycle: opening multiple plugin editors in
//! the same host shares one `VkInstance`, one `VkDevice`, one `VkPipelineCache`, one set of
//! compiled pipelines, and one [`BlockAllocator`], while closing the last editor drops every
//! Vulkan handle cleanly and any `VK_ERROR_DEVICE_LOST` invalidates the slot for subsequent opens.

use core::ffi::{CStr, c_char};
use core::ptr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use ash::vk;
use ash::vk::Handle;

use crate::atlas::AtlasFormat;
use crate::ffi_executors::{FfiError, GpuShader, NativeSurface};
use crate::{AdapterFilter, AdapterInfo, DeviceType, HardwareSelection};

use super::allocator::{BlockAllocator, DEFAULT_DEVICE_BLOCK_SIZE, DEFAULT_HOST_BLOCK_SIZE};
use super::{
    AdapterRejectReason, DeviceLossGate, PUSH_STAGES, QueueFamilyProbe, RejectedAdapter,
    TARGET_FORMAT, VulkanSurfaceSource, adapter_memory_bytes, blend_attachment,
    classify_filter_rejection, classify_vk_create_instance_error, create_graphics_pipeline_raw,
    format_rejected_adapters_summary, format_vk_driver_version, has_extension, pipeline_cache_path,
    shader_error, should_log_rejected_adapters, timestamp_period, vk_format, vk_res,
    xlib_display_to_xcb_connection,
};

/// Minimum `DEVICE_LOCAL | HOST_VISIBLE | HOST_COHERENT` heap size required on a discrete GPU
/// before enabling direct zero-copy ring writes (strictly above classic 256 MiB non-ReBAR BARs).
pub(super) const MIN_DISCRETE_REBAR_HEAP_BYTES: u64 = 512 * 1024 * 1024;

/// Extension name for `VK_KHR_surface_maintenance1` (promoted from EXT; not yet in `ash` 0.38).
const VK_KHR_SURFACE_MAINTENANCE1_NAME: &CStr = c"VK_KHR_surface_maintenance1";
/// Extension name for `VK_KHR_swapchain_maintenance1` (promoted from EXT; ABI-identical structs).
const VK_KHR_SWAPCHAIN_MAINTENANCE1_NAME: &CStr = c"VK_KHR_swapchain_maintenance1";

/// Detects a `DEVICE_LOCAL | HOST_VISIBLE | HOST_COHERENT` memory type eligible for zero-copy
/// unified ring writes (UMA iGPUs, CPU/llvmpipe ICDs, and ReBAR discrete GPUs with > 256 MiB BAR).
#[must_use]
pub(super) fn detect_uma_zero_copy_mem_type(
    device_type: vk::PhysicalDeviceType,
    mem: &vk::PhysicalDeviceMemoryProperties,
) -> Option<u32> {
    let want = vk::MemoryPropertyFlags::DEVICE_LOCAL
        | vk::MemoryPropertyFlags::HOST_VISIBLE
        | vk::MemoryPropertyFlags::HOST_COHERENT;
    let is_unified_arch = matches!(
        device_type,
        vk::PhysicalDeviceType::INTEGRATED_GPU | vk::PhysicalDeviceType::CPU
    );
    let heaps = mem
        .memory_heaps
        .get(..(mem.memory_heap_count as usize).min(mem.memory_heaps.len()))
        .unwrap_or(&[]);
    let mut best: Option<(u32, u64)> = None;
    for i in 0..mem.memory_type_count.min(32) {
        let ty = mem.memory_types[i as usize];
        if !ty.property_flags.contains(want) {
            continue;
        }
        let heap_size = heaps.get(ty.heap_index as usize).map_or(0, |h| h.size);
        if !is_unified_arch && heap_size < MIN_DISCRETE_REBAR_HEAP_BYTES {
            continue;
        }
        if best.is_none_or(|(_, best_sz)| heap_size > best_sz) {
            best = Some((i, heap_size));
        }
    }
    best.map(|(idx, _)| idx)
}

/// Device-level loader for `VK_EXT_swapchain_maintenance1` or `VK_KHR_swapchain_maintenance1`.
#[derive(Clone, Copy)]
pub(super) struct SwapchainMaintenance1 {
    release_fn: vk::PFN_vkReleaseSwapchainImagesEXT,
    pub is_khr: bool,
}

// SAFETY: `PFN_vkReleaseSwapchainImagesEXT` is an immutable Vulkan device dispatch function pointer.
unsafe impl Send for SwapchainMaintenance1 {}
// SAFETY: `PFN_vkReleaseSwapchainImagesEXT` is safe to invoke concurrently across threads on a live device.
unsafe impl Sync for SwapchainMaintenance1 {}

impl core::fmt::Debug for SwapchainMaintenance1 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SwapchainMaintenance1")
            .field("is_khr", &self.is_khr)
            .finish_non_exhaustive()
    }
}

impl SwapchainMaintenance1 {
    fn load_ext(instance: &ash::Instance, device: &ash::Device) -> Option<Self> {
        let loader = ash::ext::swapchain_maintenance1::Device::new(instance, device);
        Some(Self {
            release_fn: loader.fp().release_swapchain_images_ext,
            is_khr: false,
        })
    }

    fn load_khr(instance: &ash::Instance, device: &ash::Device) -> Option<Self> {
        // SAFETY: `device` is a live logical device created with `VK_KHR_swapchain_maintenance1`.
        let pfn = unsafe {
            instance.get_device_proc_addr(device.handle(), c"vkReleaseSwapchainImagesKHR".as_ptr())
        }?;
        // SAFETY: `vkReleaseSwapchainImagesKHR` has the identical C ABI signature as
        // `vkReleaseSwapchainImagesEXT`.
        let release_fn: vk::PFN_vkReleaseSwapchainImagesEXT = unsafe { core::mem::transmute(pfn) };
        Some(Self {
            release_fn,
            is_khr: true,
        })
    }

    /// Calls `vkReleaseSwapchainImagesEXT` / `vkReleaseSwapchainImagesKHR`.
    ///
    /// # Safety
    /// `device` and `info.swapchain` must be live Vulkan handles, and every image index in `info`
    /// must be currently acquired and unused by any pending GPU submission.
    pub(super) unsafe fn release_swapchain_images(
        &self,
        device: vk::Device,
        info: &vk::ReleaseSwapchainImagesInfoEXT<'_>,
    ) -> ash::prelude::VkResult<()> {
        // SAFETY: caller upholds Vulkan `vkReleaseSwapchainImages{EXT,KHR}` validity requirements.
        unsafe { (self.release_fn)(device, info) }.result()
    }
}

/// Process-wide `Weak`-cached singleton slot (matches `morf-hal-d3d11`'s `SharedSingletonSlot`).
///
/// Any retired/lost `Arc<T>` is dropped strictly *after* releasing the slot mutex so `T::drop`
/// can never deadlock on re-entry.
pub(super) struct SharedSingletonSlot<T, K> {
    inner: Mutex<Vec<(K, Weak<T>)>>,
}

impl<T, K: PartialEq> SharedSingletonSlot<T, K> {
    pub(super) const fn new() -> Self {
        Self {
            inner: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn get_if_usable(&self, key: &K, is_usable: impl Fn(&T) -> bool) -> Option<Arc<T>> {
        let mut retired: Option<Arc<T>> = None;
        let found = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|(_, weak)| weak.strong_count() > 0);
            if let Some(pos) = guard.iter().position(|(slot_key, _)| slot_key == key)
                && let Some(arc) = guard[pos].1.upgrade()
            {
                if is_usable(&arc) {
                    Some(arc)
                } else {
                    retired = Some(arc);
                    guard.swap_remove(pos);
                    None
                }
            } else {
                None
            }
        };
        drop(retired);
        found
    }

    pub(super) fn acquire_or_create<E>(
        &self,
        key: K,
        is_usable: impl Fn(&T) -> bool,
        create: impl FnOnce() -> Result<T, E>,
    ) -> Result<(Arc<T>, bool), E> {
        let mut retired: Option<Arc<T>> = None;
        let result = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|(_, weak)| weak.strong_count() > 0);
            if let Some(pos) = guard.iter().position(|(slot_key, _)| *slot_key == key)
                && let Some(arc) = guard[pos].1.upgrade()
            {
                if is_usable(&arc) {
                    return Ok((arc, false));
                }
                retired = Some(arc);
                guard.swap_remove(pos);
            }
            match create() {
                Ok(value) => {
                    let created = Arc::new(value);
                    guard.push((key, Arc::downgrade(&created)));
                    Ok((created, true))
                }
                Err(err) => Err(err),
            }
        };
        drop(retired);
        result
    }

    pub(super) fn invalidate_if(&self, target: &Arc<T>) {
        let mut retired: Vec<Arc<T>> = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut idx = 0;
            while idx < guard.len() {
                if let Some(arc) = guard[idx].1.upgrade() {
                    if Arc::ptr_eq(&arc, target) {
                        retired.push(arc);
                        guard.swap_remove(idx);
                        continue;
                    }
                    idx += 1;
                } else {
                    guard.swap_remove(idx);
                }
            }
        }
        drop(retired);
    }

    #[cfg(test)]
    pub(super) fn has_live_matching(&self, predicate: impl Fn(&K) -> bool) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(_, weak)| weak.strong_count() > 0);
        guard
            .iter()
            .any(|(k, weak)| predicate(k) && weak.upgrade().is_some())
    }
}

#[cfg(test)]
static NEXT_TEST_SINGLETON_TAG: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(1);

#[cfg(test)]
thread_local! {
    static TEST_SINGLETON_TAG: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

/// RAII scope isolating a test thread's `SharedVulkan` singleton key during parallel `cargo test`
/// runs while still exercising the exact production `SharedVulkan::acquire` singleton path.
#[cfg(test)]
pub(super) struct TestSingletonScope {
    prev: u64,
}

#[cfg(test)]
impl TestSingletonScope {
    pub(super) fn isolated() -> Self {
        let tag = NEXT_TEST_SINGLETON_TAG.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let prev = TEST_SINGLETON_TAG.with(|c| c.replace(tag));
        Self { prev }
    }

    pub(super) fn current_tag() -> u64 {
        TEST_SINGLETON_TAG.with(core::cell::Cell::get)
    }

    pub(super) fn attach(tag: u64) -> Self {
        let prev = TEST_SINGLETON_TAG.with(|c| c.replace(tag));
        Self { prev }
    }
}

#[cfg(test)]
impl Drop for TestSingletonScope {
    fn drop(&mut self) {
        TEST_SINGLETON_TAG.with(|c| c.set(self.prev));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SharedVulkanKey {
    allow_sw: bool,
    prefer_discrete: bool,
    allow_virtual_gpu: bool,
    cache_dir_override: Option<Option<PathBuf>>,
    #[cfg(test)]
    test_tag: u64,
}

static SHARED_VULKAN: SharedSingletonSlot<SharedVulkan, SharedVulkanKey> =
    SharedSingletonSlot::new();

/// Kind of custom SPIR-V shader cached in [`SharedPipelines`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SharedShaderKind {
    Effect,
    Fill,
}

/// Content-addressed custom SPIR-V shader identity stored in [`SharedPipelines`].
///
/// Keyed by `(kind, 128-bit digest, exact SPIR-V words)` rather than caller-supplied numeric IDs
/// so independent editors sharing a [`SharedVulkan`] singleton never collide when reusing the same
/// numeric ID for different SPIR-V payloads (and automatically deduplicate identical payloads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SharedShaderKey {
    kind: SharedShaderKind,
    hash_a: u64,
    hash_b: u64,
    words: Vec<u32>,
}

impl SharedShaderKey {
    #[inline]
    fn digest(kind: SharedShaderKind, words: &[u32]) -> (u64, u64) {
        let kind_tag = match kind {
            SharedShaderKind::Effect => 0x517c_c1b7_2722_0a95u64,
            SharedShaderKind::Fill => 0x9e37_79b9_7f4a_7c15u64,
        };
        // Two independent 64-bit hashes (FNV-1a 64 + splitmix-mixed multiplicative hash).
        let mut h1 = 0xcbf2_9ce4_8422_2325u64 ^ kind_tag ^ (words.len() as u64);
        let mut h2 = 0x8422_2325_cbf2_9ce4u64
            ^ kind_tag.rotate_left(17)
            ^ ((words.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        for &w in words {
            h1 ^= u64::from(w);
            h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
            h2 = h2.wrapping_add(u64::from(w).wrapping_mul(0xbf58_476d_1ce4_e5b9));
            h2 ^= h2 >> 30;
            h2 = h2.wrapping_mul(0x94d0_49bb_1331_11eb);
        }
        (h1, h2 ^ (h2 >> 31))
    }

    fn from_words(kind: SharedShaderKind, words: &[u32]) -> Self {
        let (hash_a, hash_b) = Self::digest(kind, words);
        Self {
            kind,
            hash_a,
            hash_b,
            words: words.to_vec(),
        }
    }

    #[inline]
    fn matches(&self, kind: SharedShaderKind, hash_a: u64, hash_b: u64, words: &[u32]) -> bool {
        self.kind == kind
            && self.hash_a == hash_a
            && self.hash_b == hash_b
            && self.words.as_slice() == words
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SharedBlendPipeKey {
    shader: Option<SharedShaderKey>,
    format: vk::Format,
    blend: crate::BlendMode,
    uncovered: bool,
    clip: bool,
}

impl SharedBlendPipeKey {
    #[inline]
    fn matches(
        &self,
        shader: Option<(u64, u64, &[u32])>,
        format: vk::Format,
        blend: crate::BlendMode,
        uncovered: bool,
        clip: bool,
    ) -> bool {
        if self.format != format
            || self.blend != blend
            || self.uncovered != uncovered
            || self.clip != clip
        {
            return false;
        }
        match (&self.shader, shader) {
            (None, None) => true,
            (Some(k), Some((ha, hb, w))) => k.matches(SharedShaderKind::Fill, ha, hb, w),
            _ => false,
        }
    }
}

/// Lazily compiled built-in & custom shader modules and graphics pipelines shared across all
/// [`super::VulkanDevice`] sessions on the same [`SharedVulkan`].
pub(super) struct SharedPipelines {
    pub modules: [vk::ShaderModule; 6],
    compat_render_passes: Vec<(vk::Format, vk::RenderPass)>,
    pub quad_pipes: Vec<(vk::Format, u32, vk::Pipeline)>,
    pub stroke_pipes: Vec<(vk::Format, u32, vk::Pipeline)>,
    pub stroke_cov_pipe: vk::Pipeline,
    pub glyph_bake_pipe: vk::Pipeline,
    pub post_pipes: [vk::Pipeline; 3],
    pub present_pipes: Vec<(vk::Format, vk::Pipeline)>,
    pub effect_shaders: Vec<(SharedShaderKey, vk::Pipeline)>,
    pub shader_modules: Vec<(SharedShaderKey, vk::ShaderModule)>,
    pub rejected_shaders: Vec<SharedShaderKey>,
    blended_pipes: Vec<(SharedBlendPipeKey, vk::Pipeline)>,
}

impl Default for SharedPipelines {
    fn default() -> Self {
        Self {
            modules: [vk::ShaderModule::null(); 6],
            compat_render_passes: Vec::new(),
            quad_pipes: Vec::new(),
            stroke_pipes: Vec::new(),
            stroke_cov_pipe: vk::Pipeline::null(),
            glyph_bake_pipe: vk::Pipeline::null(),
            post_pipes: [vk::Pipeline::null(); 3],
            present_pipes: Vec::new(),
            effect_shaders: Vec::new(),
            shader_modules: Vec::new(),
            rejected_shaders: Vec::new(),
            blended_pipes: Vec::new(),
        }
    }
}

impl SharedPipelines {
    pub(super) fn compiled_count(&self) -> usize {
        self.quad_pipes.len()
            + self.stroke_pipes.len()
            + usize::from(!self.stroke_cov_pipe.is_null())
            + self.post_pipes.iter().filter(|p| !p.is_null()).count()
            + usize::from(!self.glyph_bake_pipe.is_null())
            + self.present_pipes.len()
            + self.blended_pipes.len()
            + self.effect_shaders.len()
    }

    /// Returns a Vulkan 1.1 `VkRenderPass` compatible with any 1x color render pass of `format`.
    pub(super) fn compat_render_pass(
        &mut self,
        d: &ash::Device,
        format: vk::Format,
    ) -> Result<vk::RenderPass, FfiError> {
        if let Some(&(_, rp)) = self
            .compat_render_passes
            .iter()
            .find(|&&(f, _)| f == format)
        {
            return Ok(rp);
        }
        let att = [vk::AttachmentDescription::default()
            .format(format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::LOAD)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
        let color_ref = [vk::AttachmentReference::default()
            .attachment(0)
            .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
        let subpass = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_ref)];
        let rpci = vk::RenderPassCreateInfo::default()
            .attachments(&att)
            .subpasses(&subpass);
        // SAFETY: stack create-info on live `d`.
        let rp = vk_res("vkCreateRenderPass", unsafe {
            d.create_render_pass(&rpci, None)
        })?;
        self.compat_render_passes.push((format, rp));
        Ok(rp)
    }

    pub(super) fn builtin_module(
        &mut self,
        d: &ash::Device,
        idx: usize,
    ) -> Result<vk::ShaderModule, FfiError> {
        if !self.modules[idx].is_null() {
            return Ok(self.modules[idx]);
        }
        static MODULES: [&[u32]; 6] = include!(concat!(env!("OUT_DIR"), "/modules.rs"));
        let spv = MODULES[idx];
        let ci = vk::ShaderModuleCreateInfo::default().code(spv);
        // SAFETY: `spv` is a static word-aligned SPIR-V module that outlives the call.
        let module = vk_res("vkCreateShaderModule", unsafe {
            d.create_shader_module(&ci, None)
        })?;
        self.modules[idx] = module;
        Ok(module)
    }

    pub(super) fn shader_module(
        &mut self,
        d: &ash::Device,
        kind: SharedShaderKind,
        words: &[u32],
    ) -> Result<vk::ShaderModule, FfiError> {
        let (hash_a, hash_b) = SharedShaderKey::digest(kind, words);
        if self
            .rejected_shaders
            .iter()
            .any(|k| k.matches(kind, hash_a, hash_b, words))
        {
            return Err(FfiError::Backend("custom shader rejected by the driver"));
        }
        if let Some(&(_, module)) = self
            .shader_modules
            .iter()
            .find(|(k, _)| k.matches(kind, hash_a, hash_b, words))
        {
            return Ok(module);
        }
        let key = SharedShaderKey {
            kind,
            hash_a,
            hash_b,
            words: words.to_vec(),
        };
        let ci = vk::ShaderModuleCreateInfo::default().code(words);
        // SAFETY: `words` is a word-aligned SPIR-V module that outlives the call.
        let module = vk_res("vkCreateShaderModule", unsafe {
            d.create_shader_module(&ci, None)
        })
        .map_err(|e| shader_error(&mut self.rejected_shaders, key.clone(), e))?;
        self.shader_modules.push((key, module));
        Ok(module)
    }

    fn destroy_all(&mut self, d: &ash::Device) {
        let pipes = [self.glyph_bake_pipe, self.stroke_cov_pipe]
            .into_iter()
            .chain(self.post_pipes)
            .chain(self.present_pipes.drain(..).map(|(_, p)| p))
            .chain(self.quad_pipes.drain(..).map(|(_, _, p)| p))
            .chain(self.stroke_pipes.drain(..).map(|(_, _, p)| p))
            .chain(self.blended_pipes.drain(..).map(|(_, p)| p))
            .chain(self.effect_shaders.drain(..).map(|(_, p)| p));
        // SAFETY: called only from `SharedVulkan::drop` after all sessions have dropped.
        unsafe {
            for p in pipes {
                if !p.is_null() {
                    d.destroy_pipeline(p, None);
                }
            }
            for (_, rp) in self.compat_render_passes.drain(..) {
                if !rp.is_null() {
                    d.destroy_render_pass(rp, None);
                }
            }
            for m in self
                .modules
                .into_iter()
                .chain(self.shader_modules.drain(..).map(|(_, m)| m))
            {
                if !m.is_null() {
                    d.destroy_shader_module(m, None);
                }
            }
        }
        self.modules = [vk::ShaderModule::null(); 6];
        self.stroke_cov_pipe = vk::Pipeline::null();
        self.glyph_bake_pipe = vk::Pipeline::null();
        self.post_pipes = [vk::Pipeline::null(); 3];
    }
}

/// Process-local shared Vulkan device, queue, WSI loaders, pipeline cache, compiled pipelines,
/// and block memory suballocator.
///
/// Field drop order matters: `entry` drops last so `libvulkan.so.1` stays loaded until after
/// `vkDestroyDevice` and `vkDestroyInstance` finish.
pub(super) struct SharedVulkan {
    pub instance: ash::Instance,
    pub phys: vk::PhysicalDevice,
    pub device: Option<ash::Device>,
    /// External synchronization for `vkQueueSubmit`, `vkQueuePresentKHR`, and fallback teardown `vkQueueWaitIdle`.
    pub queue: Mutex<vk::Queue>,
    pub api_version: u32,
    pub family: u32,
    pub timestamp_period: f32,
    pub timestamp_valid_bits: u32,
    pub mem: vk::PhysicalDeviceMemoryProperties,
    pub adapter: AdapterInfo,
    pub shared_mem_bytes: u64,
    pub max_image_dimension2_d: u32,
    pub has_memory_budget: bool,
    pub compute_cap: crate::ComputeCapability,
    #[cfg(feature = "scene3d")]
    pub scene3d_cap: morf_hal_core::scene3d::Scene3dCapability,
    #[cfg(feature = "scene3d")]
    pub scene3d_min_ubo_align: u64,
    pub wsi: Option<ash::khr::surface::Instance>,
    pub xlib: Option<ash::khr::xlib_surface::Instance>,
    pub xcb: Option<ash::khr::xcb_surface::Instance>,
    pub wayland: Option<ash::khr::wayland_surface::Instance>,
    pub sc: Option<ash::khr::swapchain::Device>,
    pub swapchain_maintenance1: Option<SwapchainMaintenance1>,
    pub uma_zero_copy_mem_type: Option<u32>,
    pub sampler: vk::Sampler,
    pub set_layout: vk::DescriptorSetLayout,
    pub layout: vk::PipelineLayout,
    pub post_set_layout: vk::DescriptorSetLayout,
    pub post_pipe_layout: vk::PipelineLayout,
    pub pipeline_cache: vk::PipelineCache,
    pub pipeline_cache_path: Mutex<Option<PathBuf>>,
    pub pipeline_cache_loaded_bytes: usize,
    pub pipeline_cache_tracker: Mutex<morf_hal_core::cache::CacheSaveTracker>,
    cache_io_lock: Mutex<()>,
    pub pipelines: Mutex<SharedPipelines>,
    pub allocator: Mutex<BlockAllocator>,
    pub device_loss: DeviceLossGate,
    /// Set when any session observed a fence timeout without driver-confirmed `DEVICE_LOST`:
    /// prevents `SharedVulkan::drop` from destroying potentially in-flight GPU objects while
    /// avoiding poisoning healthy sibling sessions.
    timed_out_leak: core::sync::atomic::AtomicBool,
    // Keep `entry` last so `libvulkan.so.1` unloads only after `vkDestroyInstance`.
    entry: Option<ash::Entry>,
}

// SAFETY: `SharedVulkan` wraps thread-safe Vulkan handles (`VkInstance`, `VkPhysicalDevice`,
// `VkDevice`, immutable layouts/sampler/pipeline-cache) and guards mutable state (`vk::Queue`,
// `SharedPipelines`, `BlockAllocator`, pipeline cache I/O) behind `Mutex`es.
unsafe impl Send for SharedVulkan {}
// SAFETY: all shared mutable state is synchronized via `Mutex` or atomics.
unsafe impl Sync for SharedVulkan {}

impl SharedVulkan {
    #[inline]
    pub(super) fn dev(&self) -> Result<&ash::Device, FfiError> {
        self.device
            .as_ref()
            .ok_or(FfiError::Backend("Vulkan device not initialised"))
    }

    #[inline]
    pub(super) fn lock_queue(&self) -> MutexGuard<'_, vk::Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    pub(super) fn lock_allocator(&self) -> MutexGuard<'_, BlockAllocator> {
        self.allocator.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    pub(super) fn lock_pipelines(&self) -> MutexGuard<'_, SharedPipelines> {
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    pub(super) fn is_lost(&self) -> bool {
        self.device_loss.is_lost()
    }

    /// Marks the shared device as lost and invalidates the singleton slot so newly created or
    /// rebuilt sessions construct a fresh `VkInstance`/`VkDevice`.
    pub(super) fn invalidate_on_device_loss(self: &Arc<Self>) {
        self.device_loss.mark_lost();
        SHARED_VULKAN.invalidate_if(self);
    }

    /// Centralized Vulkan error hook: invalidates the shared singleton immediately whenever any
    /// Vulkan call observes `VK_ERROR_DEVICE_LOST`.
    #[inline]
    pub(super) fn note_vk_error(self: &Arc<Self>, err: vk::Result) {
        if err == vk::Result::ERROR_DEVICE_LOST {
            self.invalidate_on_device_loss();
        }
    }

    /// Marks the shared device as having had an unconfirmed fence timeout so `SharedVulkan::drop`
    /// retains handles safely (`VUID-05149`) and new sessions construct a fresh `VkDevice`,
    /// without falsely poisoning unrelated live sessions that have not observed `DEVICE_LOST`.
    pub(super) fn mark_timed_out_teardown(self: &Arc<Self>) {
        self.timed_out_leak
            .store(true, core::sync::atomic::Ordering::Release);
        SHARED_VULKAN.invalidate_if(self);
    }

    /// Checks whether this shared adapter satisfies `filter`'s VRAM floor and optional native
    /// presentation surface compatibility.
    fn is_compatible_with(&self, filter: &AdapterFilter) -> bool {
        let vram_ok = AdapterFilter::effective_vram_bytes(&self.adapter, self.shared_mem_bytes)
            >= filter.min_vram_bytes;
        if !vram_ok {
            return false;
        }
        match filter.present_to {
            None => true,
            Some(surface) => self.supports_native_surface(surface),
        }
    }

    /// Acquires the process-local shared Vulkan device matching `filter`, or creates a new one.
    ///
    /// If `filter.present_to` names a native surface incompatible with the cached shared queue
    /// family (or `filter.min_vram_bytes` exceeds the cached adapter's VRAM), falls back
    /// gracefully to a dedicated `SharedVulkan` without evicting the healthy default singleton.
    pub(super) fn acquire(filter: &AdapterFilter) -> Result<Arc<Self>, FfiError> {
        if filter.min_vram_bytes == u64::MAX {
            return Err(FfiError::NoHardwareAdapter(
                crate::FallbackReason::InsufficientVram,
            ));
        }
        let allow_sw =
            std::env::var_os("MORF_ALLOW_SOFTWARE_GPU").is_some_and(|v| !v.is_empty() && v != "0");
        let key = SharedVulkanKey {
            allow_sw,
            prefer_discrete: filter.prefer_discrete,
            allow_virtual_gpu: filter.allow_virtual_gpu,
            cache_dir_override: super::current_pipeline_cache_dir_override(),
            #[cfg(test)]
            test_tag: TEST_SINGLETON_TAG.with(core::cell::Cell::get),
        };

        // Fast path: reuse cached singleton if healthy, VRAM-compatible, and surface-compatible.
        if let Some(existing) = SHARED_VULKAN.get_if_usable(&key, |arc| !arc.is_lost()) {
            if existing.is_compatible_with(filter) {
                return Ok(existing);
            }
            // Fall back gracefully without evicting the healthy default singleton.
            return Self::create(filter, allow_sw).map(Arc::new);
        }

        let (arc, freshly_created) = SHARED_VULKAN.acquire_or_create(
            key,
            |arc| !arc.is_lost(),
            || Self::create(filter, allow_sw),
        )?;
        // If another thread raced and populated the singleton between the fast path and the lock,
        // revalidate VRAM and surface compatibility for THIS caller outside the singleton lock.
        if !freshly_created && !arc.is_compatible_with(filter) {
            drop(arc);
            return Self::create(filter, allow_sw).map(Arc::new);
        }
        Ok(arc)
    }

    /// Creates a `VkSurfaceKHR` on this shared instance from `source`.
    pub(super) fn create_vk_surface(
        &self,
        source: VulkanSurfaceSource,
    ) -> Result<vk::SurfaceKHR, FfiError> {
        let created = match source {
            VulkanSurfaceSource::Native(NativeSurface::Xlib { display, window })
                if display != 0 && window != 0 =>
            {
                if let Some(x) = self.xlib.as_ref() {
                    let ci = vk::XlibSurfaceCreateInfoKHR::default()
                        .dpy(ptr::with_exposed_provenance_mut(display))
                        .window(window as vk::Window);
                    // SAFETY: caller-owned live Display* and Window; stack create-info.
                    Some(unsafe { x.create_xlib_surface(&ci, None) })
                } else if let Some(xcb) = self.xcb.as_ref() {
                    let conn = xlib_display_to_xcb_connection(display)?;
                    let win = u32::try_from(window)
                        .map_err(|_| FfiError::Backend("X11 window id exceeds xcb_window_t"))?;
                    let ci = vk::XcbSurfaceCreateInfoKHR::default()
                        .connection(conn)
                        .window(win);
                    // SAFETY: caller-owned Display* owns `conn`; stack create-info.
                    Some(unsafe { xcb.create_xcb_surface(&ci, None) })
                } else {
                    None
                }
            }
            VulkanSurfaceSource::Xcb { connection, window } if connection != 0 && window != 0 => {
                self.xcb.as_ref().map(|xcb| {
                    let ci = vk::XcbSurfaceCreateInfoKHR::default()
                        .connection(ptr::with_exposed_provenance_mut(connection))
                        .window(window);
                    // SAFETY: caller-owned live `xcb_connection_t*` and `xcb_window_t`; stack create-info.
                    unsafe { xcb.create_xcb_surface(&ci, None) }
                })
            }
            VulkanSurfaceSource::Native(NativeSurface::Wayland { display, surface })
                if display != 0 && surface != 0 =>
            {
                self.wayland.as_ref().map(|wl| {
                    let ci = vk::WaylandSurfaceCreateInfoKHR::default()
                        .display(ptr::with_exposed_provenance_mut(display))
                        .surface(ptr::with_exposed_provenance_mut(surface));
                    // SAFETY: caller-owned live wl_display* and wl_surface*; stack create-info.
                    unsafe { wl.create_wayland_surface(&ci, None) }
                })
            }
            _ => None,
        };
        let res = created.ok_or(FfiError::Backend("null or unsupported native surface"))?;
        vk_res("vkCreate*SurfaceKHR", res)
    }

    fn supports_native_surface(&self, surface: NativeSurface) -> bool {
        let Some(wsi) = self.wsi.as_ref() else {
            return false;
        };
        let Ok(vk_surface) = self.create_vk_surface(VulkanSurfaceSource::Native(surface)) else {
            return false;
        };
        // SAFETY: live physical device, queue family index, and temporary surface.
        let supported =
            unsafe { wsi.get_physical_device_surface_support(self.phys, self.family, vk_surface) }
                .unwrap_or(false);
        // SAFETY: temporary surface has no swapchain attached.
        unsafe { wsi.destroy_surface(vk_surface, None) };
        supported
    }

    fn create(filter: &AdapterFilter, allow_sw: bool) -> Result<Self, FfiError> {
        // SAFETY: loads `libvulkan.so.1` via `dlopen`; `entry` stays alive inside `SharedVulkan`.
        let entry = unsafe { ash::Entry::load() }
            .map_err(|_| FfiError::NoHardwareAdapter(crate::FallbackReason::NoAdaptersFound))?;
        // SAFETY: global-level loader query with no layer filter.
        let offered =
            unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
        let has_surface = has_extension(&offered, ash::khr::surface::NAME);
        let has_xlib = has_surface && has_extension(&offered, ash::khr::xlib_surface::NAME);
        let has_xcb = has_surface && has_extension(&offered, ash::khr::xcb_surface::NAME);
        let has_wayland = has_surface && has_extension(&offered, ash::khr::wayland_surface::NAME);
        let has_surf_caps2 =
            has_surface && has_extension(&offered, ash::khr::get_surface_capabilities2::NAME);
        let has_ext_surf_maint1 =
            has_surf_caps2 && has_extension(&offered, ash::ext::surface_maintenance1::NAME);
        let has_khr_surf_maint1 =
            has_surf_caps2 && has_extension(&offered, VK_KHR_SURFACE_MAINTENANCE1_NAME);

        let mut enabled_exts: Vec<*const c_char> = Vec::with_capacity(8);
        if has_surface {
            enabled_exts.push(ash::khr::surface::NAME.as_ptr());
        }
        if has_xlib {
            enabled_exts.push(ash::khr::xlib_surface::NAME.as_ptr());
        }
        if has_xcb {
            enabled_exts.push(ash::khr::xcb_surface::NAME.as_ptr());
        }
        if has_wayland {
            enabled_exts.push(ash::khr::wayland_surface::NAME.as_ptr());
        }
        if has_ext_surf_maint1 || has_khr_surf_maint1 {
            enabled_exts.push(ash::khr::get_surface_capabilities2::NAME.as_ptr());
        }
        if has_ext_surf_maint1 {
            enabled_exts.push(ash::ext::surface_maintenance1::NAME.as_ptr());
        }
        if has_khr_surf_maint1 {
            enabled_exts.push(VK_KHR_SURFACE_MAINTENANCE1_NAME.as_ptr());
        }

        let app = vk::ApplicationInfo::default()
            .application_name(c"MORF")
            .application_version(1)
            .engine_name(c"MORF")
            .engine_version(1)
            .api_version(vk::API_VERSION_1_1);
        let ici = vk::InstanceCreateInfo::default()
            .application_info(&app)
            .enabled_extension_names(&enabled_exts);
        // SAFETY: `app` and `enabled_exts` outlive `create_instance`; `entry` lives inside `SharedVulkan`.
        let instance = match unsafe { entry.create_instance(&ici, None) } {
            Ok(inst) => inst,
            Err(r) => return Err(classify_vk_create_instance_error(r)),
        };

        let wsi = has_surface.then(|| ash::khr::surface::Instance::new(&entry, &instance));
        let xlib = has_xlib.then(|| ash::khr::xlib_surface::Instance::new(&entry, &instance));
        let xcb = has_xcb.then(|| ash::khr::xcb_surface::Instance::new(&entry, &instance));
        let wayland =
            has_wayland.then(|| ash::khr::wayland_surface::Instance::new(&entry, &instance));

        let mut shared = Self {
            instance,
            phys: vk::PhysicalDevice::null(),
            device: None,
            queue: Mutex::new(vk::Queue::null()),
            api_version: vk::API_VERSION_1_1,
            family: 0,
            timestamp_period: 0.0,
            timestamp_valid_bits: 0,
            mem: vk::PhysicalDeviceMemoryProperties::default(),
            adapter: AdapterInfo {
                name: String::new(),
                vendor_id: 0,
                device_id: 0,
                device_type: DeviceType::Other,
                driver_name: String::new(),
                vram_bytes: 0,
            },
            shared_mem_bytes: 0,
            max_image_dimension2_d: 4096,
            has_memory_budget: false,
            compute_cap: crate::ComputeCapability::unsupported(),
            #[cfg(feature = "scene3d")]
            scene3d_cap: morf_hal_core::scene3d::Scene3dCapability::unsupported(),
            #[cfg(feature = "scene3d")]
            scene3d_min_ubo_align: 256,
            wsi,
            xlib,
            xcb,
            wayland,
            sc: None,
            swapchain_maintenance1: None,
            uma_zero_copy_mem_type: None,
            sampler: vk::Sampler::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            post_set_layout: vk::DescriptorSetLayout::null(),
            post_pipe_layout: vk::PipelineLayout::null(),
            pipeline_cache: vk::PipelineCache::null(),
            pipeline_cache_path: Mutex::new(None),
            pipeline_cache_loaded_bytes: 0,
            pipeline_cache_tracker: Mutex::new(morf_hal_core::cache::CacheSaveTracker::new()),
            cache_io_lock: Mutex::new(()),
            pipelines: Mutex::new(SharedPipelines::default()),
            allocator: Mutex::new(BlockAllocator::new(
                1,
                DEFAULT_DEVICE_BLOCK_SIZE,
                DEFAULT_HOST_BLOCK_SIZE,
            )),
            device_loss: DeviceLossGate::default(),
            timed_out_leak: core::sync::atomic::AtomicBool::new(false),
            entry: Some(entry),
        };

        // SAFETY: live instance created above.
        let phys = vk_res("vkEnumeratePhysicalDevices", unsafe {
            shared.instance.enumerate_physical_devices()
        })?;
        let (mut infos, mut metas, mut rejected) = (Vec::new(), Vec::new(), Vec::new());
        for pd in phys {
            // SAFETY: `pd` came from `enumerate_physical_devices` on `shared.instance`.
            let (props, mem) = unsafe {
                (
                    shared.instance.get_physical_device_properties(pd),
                    shared.instance.get_physical_device_memory_properties(pd),
                )
            };
            let name = props
                .device_name_as_c_str()
                .map_or_else(|_| String::new(), |c| c.to_string_lossy().into_owned());
            let device_type = match props.device_type {
                vk::PhysicalDeviceType::INTEGRATED_GPU => DeviceType::IntegratedGpu,
                vk::PhysicalDeviceType::DISCRETE_GPU => DeviceType::DiscreteGpu,
                vk::PhysicalDeviceType::VIRTUAL_GPU => DeviceType::VirtualGpu,
                vk::PhysicalDeviceType::CPU => DeviceType::Cpu,
                _ => DeviceType::Other,
            };
            if props.api_version < vk::API_VERSION_1_1 {
                rejected.push(RejectedAdapter {
                    name,
                    vendor_id: props.vendor_id,
                    device_id: props.device_id,
                    device_type,
                    reason: AdapterRejectReason::ApiVersionTooOld(props.api_version),
                });
                continue;
            }
            let heaps = mem
                .memory_heaps
                .get(..mem.memory_heap_count as usize)
                .unwrap_or(&[]);
            let (vram_bytes, shared_bytes) = adapter_memory_bytes(device_type, heaps);
            infos.push(AdapterInfo {
                name,
                vendor_id: props.vendor_id,
                device_id: props.device_id,
                device_type,
                driver_name: format_vk_driver_version(props.vendor_id, props.driver_version),
                vram_bytes,
            });
            metas.push((
                pd,
                mem,
                timestamp_period(&props),
                pipeline_cache_path(&props),
                props,
                shared_bytes,
            ));
        }

        let target = match (filter.present_to, shared.wsi.as_ref()) {
            (Some(surface), Some(wsi)) => Some((
                wsi,
                shared.create_vk_surface(VulkanSurfaceSource::Native(surface))?,
            )),
            _ => None,
        };
        let family_of = |pd: vk::PhysicalDevice| {
            // SAFETY: `pd` is a valid physical device on `shared.instance`.
            let props = unsafe {
                shared
                    .instance
                    .get_physical_device_queue_family_properties(pd)
            };
            let mut saw_graphics = false;
            for (i, f) in (0u32..).zip(&props) {
                if !f.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                    continue;
                }
                saw_graphics = true;
                let presents = target.as_ref().is_none_or(|(wsi, surface)| {
                    // SAFETY: live physical device, in-range family index, and live surface.
                    unsafe { wsi.get_physical_device_surface_support(pd, i, *surface) }
                        .unwrap_or(false)
                });
                if presents {
                    return QueueFamilyProbe::Found(i, f.queue_flags, f.timestamp_valid_bits);
                }
            }
            if saw_graphics {
                QueueFamilyProbe::NoSurfaceSupport
            } else {
                QueueFamilyProbe::NoGraphicsQueue
            }
        };
        let families: Vec<_> = metas.iter().map(|(pd, ..)| family_of(*pd)).collect();
        if let Some((wsi, surface)) = target {
            // SAFETY: `surface` was created above and has no swapchain.
            unsafe { wsi.destroy_surface(surface, None) };
        }
        let mut usable_infos = Vec::with_capacity(infos.len());
        let mut usable_metas = Vec::with_capacity(metas.len());
        for ((info, meta), probe) in infos.into_iter().zip(metas).zip(families) {
            match probe {
                QueueFamilyProbe::Found(family, qflags, bits) => {
                    usable_infos.push(info);
                    usable_metas.push((meta, (family, qflags, bits)));
                }
                QueueFamilyProbe::NoGraphicsQueue => rejected.push(RejectedAdapter {
                    name: info.name,
                    vendor_id: info.vendor_id,
                    device_id: info.device_id,
                    device_type: info.device_type,
                    reason: AdapterRejectReason::NoGraphicsQueue,
                }),
                QueueFamilyProbe::NoSurfaceSupport => rejected.push(RejectedAdapter {
                    name: info.name,
                    vendor_id: info.vendor_id,
                    device_id: info.device_id,
                    device_type: info.device_type,
                    reason: AdapterRejectReason::NoSurfaceSupport,
                }),
            }
        }
        let mut infos = usable_infos;
        let mut metas = usable_metas;
        if infos.is_empty() {
            let reason = crate::FallbackReason::NoAdaptersFound;
            if should_log_rejected_adapters(filter) {
                eprintln!(
                    "[morf-hal-vulkan] {}",
                    format_rejected_adapters_summary(reason, &rejected)
                );
            }
            return Err(FfiError::NoHardwareAdapter(reason));
        }

        let chosen = match filter.select_hardware(&infos) {
            HardwareSelection::Hardware(a) => infos.iter().position(|i| ptr::eq(i, a)),
            HardwareSelection::FallbackToCpu {
                reason: crate::FallbackReason::OnlySoftwareAdapters,
                ..
            } if allow_sw && filter.min_vram_bytes < u64::MAX => infos
                .iter()
                .enumerate()
                .filter(|(_, a)| a.vram_bytes >= filter.min_vram_bytes)
                .max_by_key(|(_, a)| a.vram_bytes)
                .or_else(|| {
                    (filter.min_vram_bytes <= AdapterFilter::default().min_vram_bytes)
                        .then(|| infos.iter().enumerate().max_by_key(|(_, a)| a.vram_bytes))
                        .flatten()
                })
                .map(|(i, _)| i),
            HardwareSelection::FallbackToCpu { reason, .. } => {
                if should_log_rejected_adapters(filter) {
                    for info in &infos {
                        rejected.push(RejectedAdapter {
                            name: info.name.clone(),
                            vendor_id: info.vendor_id,
                            device_id: info.device_id,
                            device_type: info.device_type,
                            reason: classify_filter_rejection(info, filter),
                        });
                    }
                    eprintln!(
                        "[morf-hal-vulkan] {}",
                        format_rejected_adapters_summary(reason, &rejected)
                    );
                }
                return Err(FfiError::NoHardwareAdapter(reason));
            }
        };
        let Some((
            ((pd, mem, period, cache_path, chosen_props, shared_bytes), (family, qflags, bits)),
            adapter,
        )) = chosen.map(|i| (metas.swap_remove(i), infos.swap_remove(i)))
        else {
            return Err(FfiError::Backend("adapter selection"));
        };

        shared.phys = pd;
        shared.api_version = chosen_props.api_version;
        shared.mem = mem;
        shared.family = family;
        shared.timestamp_period = period;
        shared.timestamp_valid_bits = bits;
        shared.adapter = adapter;
        shared.shared_mem_bytes = shared_bytes;
        shared.max_image_dimension2_d = chosen_props.limits.max_image_dimension2_d;
        shared.uma_zero_copy_mem_type =
            detect_uma_zero_copy_mem_type(chosen_props.device_type, &mem);
        *shared
            .pipeline_cache_path
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = cache_path;
        *shared.lock_allocator() = BlockAllocator::new(
            chosen_props.limits.buffer_image_granularity.max(1),
            DEFAULT_DEVICE_BLOCK_SIZE,
            DEFAULT_HOST_BLOCK_SIZE,
        );

        // SAFETY: `pd` is a valid physical device handle on `shared.instance`.
        let rgba8_fmt = unsafe {
            shared
                .instance
                .get_physical_device_format_properties(pd, vk_format(AtlasFormat::Rgba8Unorm))
        };
        shared.compute_cap = super::compute::query_compute_capability(
            &chosen_props.limits,
            qflags,
            rgba8_fmt.optimal_tiling_features,
        );
        #[cfg(feature = "scene3d")]
        {
            // SAFETY: `pd` is a valid physical device handle on `shared.instance`.
            let (rgba16f_fmt, d32f_fmt) = unsafe {
                (
                    shared
                        .instance
                        .get_physical_device_format_properties(pd, vk::Format::R16G16B16A16_SFLOAT),
                    shared
                        .instance
                        .get_physical_device_format_properties(pd, vk::Format::D32_SFLOAT),
                )
            };
            shared.scene3d_cap = super::scene3d::query_scene3d_capability(
                &chosen_props.limits,
                rgba8_fmt.optimal_tiling_features,
                rgba16f_fmt.optimal_tiling_features,
                d32f_fmt.optimal_tiling_features,
            );
            shared.scene3d_min_ubo_align = chosen_props.limits.min_uniform_buffer_offset_alignment;
        }

        // SAFETY: valid physical device handle.
        let dev_exts = unsafe { shared.instance.enumerate_device_extension_properties(pd) }
            .unwrap_or_default();
        let swap_ext = shared.wsi.is_some() && has_extension(&dev_exts, ash::khr::swapchain::NAME);
        shared.has_memory_budget = has_extension(&dev_exts, ash::ext::memory_budget::NAME);

        // Probe `VK_EXT_swapchain_maintenance1` (preferring EXT because `ash 0.38` carries its
        // generated loader) and fall back to `VK_KHR_swapchain_maintenance1` if only KHR is exposed.
        let ext_maint1_offered = swap_ext
            && has_ext_surf_maint1
            && has_extension(&dev_exts, ash::ext::swapchain_maintenance1::NAME);
        let khr_maint1_offered = swap_ext
            && !ext_maint1_offered
            && has_khr_surf_maint1
            && has_extension(&dev_exts, VK_KHR_SWAPCHAIN_MAINTENANCE1_NAME);
        let maint1_supported = if ext_maint1_offered || khr_maint1_offered {
            let mut maint1_feat = vk::PhysicalDeviceSwapchainMaintenance1FeaturesEXT::default();
            let mut features2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut maint1_feat);
            // SAFETY: Vulkan 1.1 guarantees `vkGetPhysicalDeviceFeatures2`; `maint1_feat` lives on stack.
            unsafe {
                shared
                    .instance
                    .get_physical_device_features2(pd, &mut features2);
            }
            maint1_feat.swapchain_maintenance1 == vk::TRUE
        } else {
            false
        };

        let mut dev_ext_names: Vec<*const c_char> = Vec::with_capacity(3);
        if swap_ext {
            dev_ext_names.push(ash::khr::swapchain::NAME.as_ptr());
        }
        let enable_ext_maint1 = ext_maint1_offered && maint1_supported;
        let enable_khr_maint1 = khr_maint1_offered && maint1_supported;
        if enable_ext_maint1 {
            dev_ext_names.push(ash::ext::swapchain_maintenance1::NAME.as_ptr());
        } else if enable_khr_maint1 {
            dev_ext_names.push(VK_KHR_SWAPCHAIN_MAINTENANCE1_NAME.as_ptr());
        }

        let prios = [1.0f32];
        let qcis = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(shared.family)
            .queue_priorities(&prios)];
        let mut maint1_enable = vk::PhysicalDeviceSwapchainMaintenance1FeaturesEXT::default()
            .swapchain_maintenance1(true);
        let mut dci = vk::DeviceCreateInfo::default()
            .queue_create_infos(&qcis)
            .enabled_extension_names(&dev_ext_names);
        if enable_ext_maint1 || enable_khr_maint1 {
            dci = dci.push_next(&mut maint1_enable);
        }
        // SAFETY: create-info chain lives on the stack for the call; `pd` belongs to `shared.instance`.
        let device = vk_res("vkCreateDevice", unsafe {
            shared.instance.create_device(pd, &dci, None)
        })?;
        if swap_ext {
            shared.sc = Some(ash::khr::swapchain::Device::new(&shared.instance, &device));
        }
        if enable_ext_maint1 {
            shared.swapchain_maintenance1 =
                SwapchainMaintenance1::load_ext(&shared.instance, &device);
        } else if enable_khr_maint1 {
            shared.swapchain_maintenance1 =
                SwapchainMaintenance1::load_khr(&shared.instance, &device);
        }
        // SAFETY: queue 0 of `shared.family` was requested at device creation.
        let raw_queue = unsafe { device.get_device_queue(shared.family, 0) };
        *shared.lock_queue() = raw_queue;
        shared.device = Some(device.clone());

        shared.create_shared_layouts_and_cache(&device)?;
        Ok(shared)
    }

    fn create_shared_layouts_and_cache(&mut self, d: &ash::Device) -> Result<(), FfiError> {
        let sci = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);
        // SAFETY: stack create-info on live `d`.
        self.sampler = vk_res("vkCreateSampler", unsafe { d.create_sampler(&sci, None) })?;

        let binding = |binding, ty, stage_flags| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(ty)
                .descriptor_count(1)
                .stage_flags(stage_flags)
        };
        let frag = vk::ShaderStageFlags::FRAGMENT;
        let quad = [
            binding(0, vk::DescriptorType::STORAGE_BUFFER, PUSH_STAGES),
            binding(1, vk::DescriptorType::STORAGE_BUFFER, PUSH_STAGES),
            binding(2, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
            binding(3, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
            binding(4, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
            binding(5, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
            binding(6, vk::DescriptorType::STORAGE_BUFFER, PUSH_STAGES),
            binding(7, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
            binding(8, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
        ];
        let post = [
            binding(0, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
            binding(1, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
            binding(2, vk::DescriptorType::STORAGE_BUFFER, frag),
            binding(3, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, frag),
        ];
        let quad_lci = vk::DescriptorSetLayoutCreateInfo::default().bindings(&quad);
        // SAFETY: `quad` outlives the call on live `d`.
        self.set_layout = vk_res("vkCreateDescriptorSetLayout", unsafe {
            d.create_descriptor_set_layout(&quad_lci, None)
        })?;
        let post_lci = vk::DescriptorSetLayoutCreateInfo::default().bindings(&post);
        // SAFETY: `post` outlives the call on live `d`.
        self.post_set_layout = vk_res("vkCreateDescriptorSetLayout", unsafe {
            d.create_descriptor_set_layout(&post_lci, None)
        })?;

        let quad_set_layouts = [self.set_layout];
        let quad_push = [vk::PushConstantRange::default()
            .stage_flags(PUSH_STAGES)
            .offset(0)
            .size(32)];
        let quad_plci = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&quad_set_layouts)
            .push_constant_ranges(&quad_push);
        // SAFETY: set layout and push range live for the call on live `d`.
        self.layout = vk_res("vkCreatePipelineLayout", unsafe {
            d.create_pipeline_layout(&quad_plci, None)
        })?;

        let post_set_layouts = [self.post_set_layout];
        let post_push = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .offset(0)
            .size(32)];
        let post_plci = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&post_set_layouts)
            .push_constant_ranges(&post_push);
        // SAFETY: set layout and push range live for the call on live `d`.
        self.post_pipe_layout = vk_res("vkCreatePipelineLayout", unsafe {
            d.create_pipeline_layout(&post_plci, None)
        })?;

        let initial = self
            .pipeline_cache_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .filter(|b| b.len() <= (64 << 20))
            .unwrap_or_default();
        let create_cache = |data: &[u8]| {
            let mut pcci = vk::PipelineCacheCreateInfo::default();
            if !data.is_empty() {
                pcci = pcci.initial_data(data);
            }
            // SAFETY: stack create-info; `data` outlives the call and driver validates its header.
            unsafe { d.create_pipeline_cache(&pcci, None) }
        };
        let (cache, loaded_bytes) = if initial.is_empty() {
            (vk_res("vkCreatePipelineCache", create_cache(&[]))?, 0)
        } else {
            match create_cache(&initial) {
                Ok(c) => (c, initial.len()),
                Err(_) => (vk_res("vkCreatePipelineCache", create_cache(&[]))?, 0),
            }
        };
        self.pipeline_cache = cache;
        self.pipeline_cache_loaded_bytes = loaded_bytes;
        Ok(())
    }

    pub(super) fn mark_pipeline_cache_dirty(&self) {
        let mut tracker = self
            .pipeline_cache_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        tracker.mark_dirty();
    }

    #[cfg(test)]
    pub(super) fn save_pipeline_cache_to(
        &self,
        path: &std::path::Path,
        tracker: &mut morf_hal_core::cache::CacheSaveTracker,
        force: bool,
    ) {
        if self.pipeline_cache.is_null() {
            return;
        }
        let Ok(d) = self.dev() else {
            return;
        };
        let generation = if force {
            tracker.pending_generation_force()
        } else {
            tracker.pending_generation()
        };
        let Some(generation) = generation else {
            return;
        };
        // SAFETY: live device & pipeline cache.
        let Ok(data) = (unsafe { d.get_pipeline_cache_data(self.pipeline_cache) }) else {
            return;
        };
        if data.is_empty() {
            return;
        }
        let wrote_ok = morf_hal_core::cache::write_cache_atomic_if_changed(path, &data).is_ok();
        tracker.finish_attempt(generation, wrote_ok);
    }

    pub(super) fn save_pipeline_cache(&self, force: bool) {
        if self.pipeline_cache.is_null() {
            return;
        }
        let Ok(d) = self.dev() else {
            return;
        };
        let _io_guard = if force {
            self.cache_io_lock.lock().unwrap_or_else(|e| e.into_inner())
        } else {
            match self.cache_io_lock.try_lock() {
                Ok(g) => g,
                Err(std::sync::TryLockError::WouldBlock) => return,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            }
        };
        let generation = {
            let tracker = self
                .pipeline_cache_tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if force {
                tracker.pending_generation_force()
            } else {
                tracker.pending_generation()
            }
        };
        let Some(generation) = generation else {
            return;
        };
        let path = self
            .pipeline_cache_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(path) = path else {
            return;
        };
        // SAFETY: live device & pipeline cache.
        let Ok(data) = (unsafe { d.get_pipeline_cache_data(self.pipeline_cache) }) else {
            return;
        };
        if data.is_empty() {
            return;
        }
        let wrote_ok = morf_hal_core::cache::write_cache_atomic_if_changed(&path, &data).is_ok();
        let mut tracker = self
            .pipeline_cache_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        tracker.finish_attempt(generation, wrote_ok);
    }

    pub(super) fn graphics_pipeline_att(
        &self,
        modules: [vk::ShaderModule; 2],
        layout: vk::PipelineLayout,
        render_pass: vk::RenderPass,
        att: vk::PipelineColorBlendAttachmentState,
        spec_flags: u32,
    ) -> Result<vk::Pipeline, FfiError> {
        let d = self.dev()?;
        let pipe = create_graphics_pipeline_raw(
            d,
            self.pipeline_cache,
            modules,
            layout,
            render_pass,
            att,
            spec_flags,
        )?;
        self.mark_pipeline_cache_dirty();
        Ok(pipe)
    }

    pub(super) fn graphics_pipeline(
        &self,
        modules: [vk::ShaderModule; 2],
        layout: vk::PipelineLayout,
        render_pass: vk::RenderPass,
        blend: Option<(vk::BlendFactor, vk::BlendFactor, vk::BlendOp)>,
        spec_flags: u32,
    ) -> Result<vk::Pipeline, FfiError> {
        let (src, dst, op) = blend.unwrap_or((
            vk::BlendFactor::ONE,
            vk::BlendFactor::ZERO,
            vk::BlendOp::ADD,
        ));
        let att = vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(blend.is_some())
            .src_color_blend_factor(src)
            .dst_color_blend_factor(dst)
            .color_blend_op(op)
            .src_alpha_blend_factor(src)
            .dst_alpha_blend_factor(dst)
            .alpha_blend_op(op)
            .color_write_mask(vk::ColorComponentFlags::RGBA);
        self.graphics_pipeline_att(modules, layout, render_pass, att, spec_flags)
    }

    pub(super) fn quad_pipe(
        &self,
        format: vk::Format,
        spec: u32,
    ) -> Result<vk::Pipeline, FfiError> {
        let d = self.dev()?;
        let (v, fg, rp) = {
            let mut p = self.lock_pipelines();
            if let Some(&(_, _, pipe)) = p
                .quad_pipes
                .iter()
                .find(|&&(f, s, _)| f == format && s == spec)
            {
                return Ok(pipe);
            }
            (
                p.builtin_module(d, 0)?,
                p.builtin_module(d, 1)?,
                p.compat_render_pass(d, format)?,
            )
        };
        let pipe = self.graphics_pipeline(
            [v, fg],
            self.layout,
            rp,
            Some((
                vk::BlendFactor::ONE,
                vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
                vk::BlendOp::ADD,
            )),
            spec,
        )?;
        let mut p = self.lock_pipelines();
        if let Some(&(_, _, existing)) = p
            .quad_pipes
            .iter()
            .find(|&&(f, s, _)| f == format && s == spec)
        {
            // SAFETY: duplicate pipeline created concurrently by another thread; never exposed.
            unsafe { d.destroy_pipeline(pipe, None) };
            return Ok(existing);
        }
        p.quad_pipes.push((format, spec, pipe));
        Ok(pipe)
    }

    pub(super) fn present_pipe(&self, format: vk::Format) -> Result<vk::Pipeline, FfiError> {
        let d = self.dev()?;
        let (v, fg, rp) = {
            let mut p = self.lock_pipelines();
            if let Some(&(_, pipe)) = p.present_pipes.iter().find(|(f, _)| *f == format) {
                return Ok(pipe);
            }
            (
                p.builtin_module(d, 2)?,
                p.builtin_module(d, 3)?,
                p.compat_render_pass(d, format)?,
            )
        };
        let pipe = self.graphics_pipeline([v, fg], self.post_pipe_layout, rp, None, 0)?;
        let mut p = self.lock_pipelines();
        if let Some(&(_, existing)) = p.present_pipes.iter().find(|(f, _)| *f == format) {
            // SAFETY: duplicate pipeline created concurrently; never exposed.
            unsafe { d.destroy_pipeline(pipe, None) };
            return Ok(existing);
        }
        p.present_pipes.push((format, pipe));
        Ok(pipe)
    }

    pub(super) fn effect_pipes(
        &self,
        shaders: &[GpuShader<'_>],
        out: &mut Vec<vk::Pipeline>,
    ) -> Result<(), FfiError> {
        out.clear();
        let d = self.dev()?;
        for sh in shaders {
            let (hash_a, hash_b) = SharedShaderKey::digest(SharedShaderKind::Effect, sh.spirv);
            let (post_vert, module, rp) =
                {
                    let mut p = self.lock_pipelines();
                    if let Some(&(_, pipe)) = p.effect_shaders.iter().find(|(k, _)| {
                        k.matches(SharedShaderKind::Effect, hash_a, hash_b, sh.spirv)
                    }) {
                        out.push(pipe);
                        continue;
                    }
                    (
                        p.builtin_module(d, 2)?,
                        p.shader_module(d, SharedShaderKind::Effect, sh.spirv)?,
                        p.compat_render_pass(d, TARGET_FORMAT)?,
                    )
                };
            let created =
                self.graphics_pipeline([post_vert, module], self.post_pipe_layout, rp, None, 0);
            let key = SharedShaderKey::from_words(SharedShaderKind::Effect, sh.spirv);
            let mut p = self.lock_pipelines();
            let pipe = match created {
                Ok(pipe) => pipe,
                Err(e) => return Err(shader_error(&mut p.rejected_shaders, key, e)),
            };
            if let Some(&(_, existing)) = p
                .effect_shaders
                .iter()
                .find(|(k, _)| k.matches(SharedShaderKind::Effect, hash_a, hash_b, sh.spirv))
            {
                // SAFETY: duplicate pipeline created concurrently; never exposed.
                unsafe { d.destroy_pipeline(pipe, None) };
                out.push(existing);
            } else {
                p.effect_shaders.push((key, pipe));
                out.push(pipe);
            }
        }
        Ok(())
    }

    pub(super) fn blend_pipe(
        &self,
        shader: Option<(u64, &[u32])>,
        format: vk::Format,
        blend: crate::BlendMode,
        uncovered: bool,
        ldr: bool,
        has_clip: bool,
    ) -> Result<vk::Pipeline, FfiError> {
        let clip = has_clip && shader.is_none();
        if shader.is_none() && blend == crate::BlendMode::SrcOver && !uncovered {
            return self.quad_pipe(format, u32::from(ldr) | (u32::from(clip) << 1));
        }
        let shader_sig = shader.map(|(_, words)| {
            let (ha, hb) = SharedShaderKey::digest(SharedShaderKind::Fill, words);
            (ha, hb, words)
        });
        let d = self.dev()?;
        let (vert, frag, rp) = {
            let mut p = self.lock_pipelines();
            if let Some(&(_, pipe)) = p
                .blended_pipes
                .iter()
                .find(|(k, _)| k.matches(shader_sig, format, blend, uncovered, clip))
            {
                return Ok(pipe);
            }
            let vert = p.builtin_module(d, 0)?;
            let frag = match shader {
                Some((_, w)) => p.shader_module(d, SharedShaderKind::Fill, w)?,
                None => p.builtin_module(d, 1)?,
            };
            let rp = p.compat_render_pass(d, format)?;
            (vert, frag, rp)
        };
        let spec = if shader.is_none() {
            u32::from(ldr) | (u32::from(clip) << 1)
        } else {
            0
        };
        let created = self.graphics_pipeline_att(
            [vert, frag],
            self.layout,
            rp,
            blend_attachment(blend, uncovered),
            spec,
        );
        let shader_key =
            shader.map(|(_, w)| SharedShaderKey::from_words(SharedShaderKind::Fill, w));
        let key = SharedBlendPipeKey {
            shader: shader_key.clone(),
            format,
            blend,
            uncovered,
            clip,
        };
        let mut p = self.lock_pipelines();
        let pipe = match created {
            Ok(pipe) => pipe,
            Err(e) => {
                if let Some(sk) = shader_key {
                    return Err(shader_error(&mut p.rejected_shaders, sk, e));
                }
                return Err(e);
            }
        };
        if let Some(&(_, existing)) = p
            .blended_pipes
            .iter()
            .find(|(k, _)| k.matches(shader_sig, format, blend, uncovered, clip))
        {
            // SAFETY: duplicate pipeline created concurrently; never exposed.
            unsafe { d.destroy_pipeline(pipe, None) };
            return Ok(existing);
        }
        p.blended_pipes.push((key, pipe));
        Ok(pipe)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_frame_pipes(
        &self,
        format: vk::Format,
        quad_spec: u32,
        stroke_spec: u32,
        need_stroke: bool,
        need_stroke_cov: bool,
        need_glyph: bool,
        need_bloom: bool,
        need_fx: bool,
    ) -> Result<
        (
            vk::Pipeline,
            vk::Pipeline,
            vk::Pipeline,
            vk::Pipeline,
            [vk::Pipeline; 3],
        ),
        FfiError,
    > {
        #[derive(Clone, Copy)]
        enum SlotKind {
            Quad,
            Stroke,
            StrokeCov,
            GlyphBake,
            Post(usize),
        }
        #[derive(Clone, Copy)]
        struct Job {
            kind: SlotKind,
            mods: [vk::ShaderModule; 2],
            layout: vk::PipelineLayout,
            render_pass: vk::RenderPass,
            blend: Option<(vk::BlendFactor, vk::BlendFactor, vk::BlendOp)>,
            spec: u32,
        }
        const SRC_OVER: (vk::BlendFactor, vk::BlendFactor, vk::BlendOp) = (
            vk::BlendFactor::ONE,
            vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
            vk::BlendOp::ADD,
        );
        const MAX_BLEND: (vk::BlendFactor, vk::BlendFactor, vk::BlendOp) =
            (vk::BlendFactor::ONE, vk::BlendFactor::ONE, vk::BlendOp::MAX);
        const ADD_BLEND: (vk::BlendFactor, vk::BlendFactor, vk::BlendOp) =
            (vk::BlendFactor::ONE, vk::BlendFactor::ONE, vk::BlendOp::ADD);

        let d = self.dev()?;
        let mut jobs = [None; 7];
        let mut n = 0usize;
        let (mut first, mut stroke_direct, mut stroke_cov, mut glyph_bake, mut post_pipes);
        {
            let mut p = self.lock_pipelines();
            first = p
                .quad_pipes
                .iter()
                .find(|&&(f, s, _)| f == format && s == quad_spec)
                .map_or(vk::Pipeline::null(), |&(_, _, pipe)| pipe);
            stroke_direct = if need_stroke {
                p.stroke_pipes
                    .iter()
                    .find(|&&(f, s, _)| f == format && s == stroke_spec)
                    .map_or(vk::Pipeline::null(), |&(_, _, pipe)| pipe)
            } else {
                vk::Pipeline::null()
            };
            stroke_cov = if need_stroke_cov {
                p.stroke_cov_pipe
            } else {
                vk::Pipeline::null()
            };
            glyph_bake = p.glyph_bake_pipe;
            post_pipes = p.post_pipes;

            let mut push = |kind: SlotKind,
                            mod_idxs: [usize; 2],
                            layout: vk::PipelineLayout,
                            fmt: vk::Format,
                            blend,
                            spec|
             -> Result<(), FfiError> {
                let m0 = p.builtin_module(d, mod_idxs[0])?;
                let m1 = p.builtin_module(d, mod_idxs[1])?;
                let rp = p.compat_render_pass(d, fmt)?;
                jobs[n] = Some(Job {
                    kind,
                    mods: [m0, m1],
                    layout,
                    render_pass: rp,
                    blend,
                    spec,
                });
                n += 1;
                Ok(())
            };

            if first.is_null() {
                push(
                    SlotKind::Quad,
                    [0, 1],
                    self.layout,
                    format,
                    Some(SRC_OVER),
                    quad_spec,
                )?;
            }
            if need_stroke && stroke_direct.is_null() {
                push(
                    SlotKind::Stroke,
                    [4, 5],
                    self.layout,
                    format,
                    Some(SRC_OVER),
                    stroke_spec,
                )?;
            }
            if need_stroke_cov && stroke_cov.is_null() {
                push(
                    SlotKind::StrokeCov,
                    [4, 5],
                    self.layout,
                    TARGET_FORMAT,
                    Some(MAX_BLEND),
                    0,
                )?;
            }
            if need_glyph && glyph_bake.is_null() {
                push(
                    SlotKind::GlyphBake,
                    [0, 1],
                    self.layout,
                    super::GLYPH_ATLAS_FORMAT,
                    None,
                    0,
                )?;
            }
            if need_bloom || need_fx {
                for (i, blend) in [None, Some(ADD_BLEND), Some(SRC_OVER)]
                    .into_iter()
                    .enumerate()
                {
                    if (i < 2 || need_fx) && post_pipes[i].is_null() {
                        push(
                            SlotKind::Post(i),
                            [2, 3],
                            self.post_pipe_layout,
                            TARGET_FORMAT,
                            blend,
                            0,
                        )?;
                    }
                }
            }
        }

        if n == 0 {
            return Ok((first, stroke_direct, stroke_cov, glyph_bake, post_pipes));
        }

        let cache = self.pipeline_cache;
        let compile = |job: Job| {
            let (src, dst, op) = job.blend.unwrap_or((
                vk::BlendFactor::ONE,
                vk::BlendFactor::ZERO,
                vk::BlendOp::ADD,
            ));
            let att = vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(job.blend.is_some())
                .src_color_blend_factor(src)
                .dst_color_blend_factor(dst)
                .color_blend_op(op)
                .src_alpha_blend_factor(src)
                .dst_alpha_blend_factor(dst)
                .alpha_blend_op(op)
                .color_write_mask(vk::ColorComponentFlags::RGBA);
            create_graphics_pipeline_raw(
                d,
                cache,
                job.mods,
                job.layout,
                job.render_pass,
                att,
                job.spec,
            )
        };
        let mut results: [Option<Result<vk::Pipeline, FfiError>>; 7] = [None; 7];
        if n == 1 {
            if let Some(job) = jobs[0] {
                results[0] = Some(compile(job));
            }
        } else {
            // Vulkan 1.1 §10.6: `vkCreateGraphicsPipelines` is thread-safe on `VkDevice` and on
            // a `VkPipelineCache` created with `flags == 0`.
            std::thread::scope(|s| {
                for (&j, out) in jobs[..n].iter().zip(&mut results[..n]) {
                    if let Some(job) = j {
                        s.spawn(move || {
                            *out = Some(compile(job));
                        });
                    }
                }
            });
        }

        if let Some(err) = results[..n]
            .iter()
            .flatten()
            .find_map(|r| r.as_ref().err().copied())
        {
            for res in results[..n].iter().flatten() {
                if let Ok(pipe) = *res
                    && !pipe.is_null()
                {
                    // SAFETY: newly created pipeline on `d` that is never exposed.
                    unsafe { d.destroy_pipeline(pipe, None) };
                }
            }
            return Err(err);
        }

        self.mark_pipeline_cache_dirty();
        let mut p = self.lock_pipelines();
        for (&j, &res) in jobs[..n].iter().zip(&results[..n]) {
            let (Some(job), Some(Ok(pipe))) = (j, res) else {
                continue;
            };
            match job.kind {
                SlotKind::Quad => {
                    if let Some(&(_, _, existing)) = p
                        .quad_pipes
                        .iter()
                        .find(|&&(f, s, _)| f == format && s == quad_spec)
                    {
                        // SAFETY: duplicate pipeline; never exposed.
                        unsafe { d.destroy_pipeline(pipe, None) };
                        first = existing;
                    } else {
                        p.quad_pipes.push((format, quad_spec, pipe));
                        first = pipe;
                    }
                }
                SlotKind::Stroke => {
                    if let Some(&(_, _, existing)) = p
                        .stroke_pipes
                        .iter()
                        .find(|&&(f, s, _)| f == format && s == stroke_spec)
                    {
                        // SAFETY: duplicate pipeline; never exposed.
                        unsafe { d.destroy_pipeline(pipe, None) };
                        stroke_direct = existing;
                    } else {
                        p.stroke_pipes.push((format, stroke_spec, pipe));
                        stroke_direct = pipe;
                    }
                }
                SlotKind::StrokeCov => {
                    if !p.stroke_cov_pipe.is_null() {
                        // SAFETY: duplicate pipeline; never exposed.
                        unsafe { d.destroy_pipeline(pipe, None) };
                        stroke_cov = p.stroke_cov_pipe;
                    } else {
                        p.stroke_cov_pipe = pipe;
                        stroke_cov = pipe;
                    }
                }
                SlotKind::GlyphBake => {
                    if !p.glyph_bake_pipe.is_null() {
                        // SAFETY: duplicate pipeline; never exposed.
                        unsafe { d.destroy_pipeline(pipe, None) };
                        glyph_bake = p.glyph_bake_pipe;
                    } else {
                        p.glyph_bake_pipe = pipe;
                        glyph_bake = pipe;
                    }
                }
                SlotKind::Post(i) => {
                    if !p.post_pipes[i].is_null() {
                        // SAFETY: duplicate pipeline; never exposed.
                        unsafe { d.destroy_pipeline(pipe, None) };
                        post_pipes[i] = p.post_pipes[i];
                    } else {
                        p.post_pipes[i] = pipe;
                        post_pipes[i] = pipe;
                    }
                }
            }
        }
        Ok((first, stroke_direct, stroke_cov, glyph_bake, post_pipes))
    }

    #[cfg(test)]
    pub(super) fn singleton_is_alive_for_current_scope() -> bool {
        let tag = TEST_SINGLETON_TAG.with(core::cell::Cell::get);
        SHARED_VULKAN.has_live_matching(|k| k.test_tag == tag)
    }
}

impl Drop for SharedVulkan {
    fn drop(&mut self) {
        if self.device_loss.should_leak_on_teardown()
            || self
                .timed_out_leak
                .load(core::sync::atomic::Ordering::Acquire)
        {
            eprintln!(
                "[morf-hal-vulkan] fence timed out without driver-confirmed DEVICE_LOST; \
                 retaining retired shared Vulkan device to avoid destroying in-flight GPU resources"
            );
            core::mem::forget(self.entry.take());
            return;
        }
        if !self.device_loss.is_lost() {
            self.save_pipeline_cache(true);
        }
        if let Some(d) = self.device.take() {
            self.lock_pipelines().destroy_all(&d);
            self.lock_allocator().destroy_all(&d);
            // SAFETY: every session holding `Arc<SharedVulkan>` has already dropped and drained
            // its own fences/resources; shared layouts, sampler, cache, and device drop once here.
            unsafe {
                if !self.pipeline_cache.is_null() {
                    d.destroy_pipeline_cache(self.pipeline_cache, None);
                }
                if !self.layout.is_null() {
                    d.destroy_pipeline_layout(self.layout, None);
                }
                if !self.post_pipe_layout.is_null() {
                    d.destroy_pipeline_layout(self.post_pipe_layout, None);
                }
                if !self.set_layout.is_null() {
                    d.destroy_descriptor_set_layout(self.set_layout, None);
                }
                if !self.post_set_layout.is_null() {
                    d.destroy_descriptor_set_layout(self.post_set_layout, None);
                }
                if !self.sampler.is_null() {
                    d.destroy_sampler(self.sampler, None);
                }
                d.destroy_device(None);
            }
        }
        // SAFETY: `self.instance` has no live children left and `self.entry` drops right after.
        unsafe { self.instance.destroy_instance(None) };
    }
}
