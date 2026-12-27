//! Dynamic-loaded Vulkan 1.1+ backend via [`ash`] (`Entry::load()`, zero link-time `libvulkan.so.1`).
//! [`VulkanDevice`] owns a host-coherent staging/SSBO buffer, atlas images, an RGBA16F linear render
//! target, cached `VkRenderPass`/`VkFramebuffer` objects, and the instanced-quad pipeline (one
//! descriptor set: primitive/style SSBO slices of the ring plus the glyph-curve and colour-ramp data
//! textures), and keeps up to [`FRAMES_IN_FLIGHT`] frames in flight (one fence per slot; setup, resize
//! and readback drain them). An optional post chain (Dual-Kawase bloom + HDR present) writes an RGBA8
//! image or, with an attached [`NativeSurface`], a `VK_KHR_swapchain` image that is presented without
//! any CPU readback. The present pass redraws only the part of its image that [`PresentAges`] reports
//! stale.
#![cfg(target_os = "linux")]

use super::*;
use crate::atlas::{AtlasFormat, AtlasTextureId};
use crate::resilience::{
    AdapterProbeInfo, DriverFingerprint, GpuErrorClass, classify_vulkan_result,
};
use crate::{AdapterFilter, AdapterInfo, DeviceType, HardwareSelection};

pub use ash;
pub use ash::vk;
use ash::vk::Handle;

#[path = "vulkan_compute.rs"]
pub mod compute;
#[path = "vulkan_effects.rs"]
mod fx;
#[cfg(feature = "scene3d")]
#[path = "vulkan_scene3d.rs"]
pub mod scene3d;

use core::ffi::{CStr, c_char, c_void};
use core::ptr::{self, null_mut};
use core::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;

pub const VK_SUCCESS: i32 = vk::Result::SUCCESS.as_raw();
pub const VK_INCOMPLETE: i32 = vk::Result::INCOMPLETE.as_raw();
pub const VK_SUBOPTIMAL_KHR: i32 = vk::Result::SUBOPTIMAL_KHR.as_raw();
pub const VK_ERROR_OUT_OF_HOST_MEMORY: i32 = vk::Result::ERROR_OUT_OF_HOST_MEMORY.as_raw();
pub const VK_ERROR_OUT_OF_DEVICE_MEMORY: i32 = vk::Result::ERROR_OUT_OF_DEVICE_MEMORY.as_raw();
pub const VK_ERROR_OUT_OF_DATE_KHR: i32 = vk::Result::ERROR_OUT_OF_DATE_KHR.as_raw();
pub const VK_ERROR_SURFACE_LOST_KHR: i32 = vk::Result::ERROR_SURFACE_LOST_KHR.as_raw();
pub const VK_ERROR_NATIVE_WINDOW_IN_USE_KHR: i32 =
    vk::Result::ERROR_NATIVE_WINDOW_IN_USE_KHR.as_raw();
pub const VK_ERROR_DEVICE_LOST: i32 = vk::Result::ERROR_DEVICE_LOST.as_raw();
pub const VK_API_VERSION_1_1: u32 = vk::API_VERSION_1_1;
pub const VK_API_VERSION_1_3: u32 = vk::API_VERSION_1_3;

// Pin core classification constants to the exact Vulkan C ABI (`ash::vk::Result`) at compile time.
const _: () = {
    assert!(matches!(
        classify_vulkan_result(VK_ERROR_OUT_OF_DATE_KHR),
        GpuErrorClass::SwapchainOutOfDate
    ));
    assert!(matches!(
        classify_vulkan_result(VK_SUBOPTIMAL_KHR),
        GpuErrorClass::SwapchainOutOfDate
    ));
    assert!(matches!(
        classify_vulkan_result(VK_ERROR_SURFACE_LOST_KHR),
        GpuErrorClass::SurfaceLost
    ));
    assert!(matches!(
        classify_vulkan_result(VK_ERROR_NATIVE_WINDOW_IN_USE_KHR),
        GpuErrorClass::SurfaceLost
    ));
    assert!(matches!(
        classify_vulkan_result(VK_ERROR_OUT_OF_HOST_MEMORY),
        GpuErrorClass::OutOfMemory
    ));
    assert!(matches!(
        classify_vulkan_result(VK_ERROR_OUT_OF_DEVICE_MEMORY),
        GpuErrorClass::OutOfMemory
    ));
    assert!(matches!(
        classify_vulkan_result(VK_ERROR_DEVICE_LOST),
        GpuErrorClass::DeviceLost
    ));
};

/// Returns `true` when `result` is a recoverable WSI surface error rather than a lost logical device.
#[inline]
#[must_use]
pub const fn is_recoverable_surface_error(result: i32) -> bool {
    matches!(
        classify_vulkan_result(result),
        GpuErrorClass::SwapchainOutOfDate | GpuErrorClass::SurfaceLost
    )
}

/// Classifies a Vulkan [`FfiError`] into a structured [`GpuErrorClass`].
#[inline]
#[must_use]
pub fn classify_vulkan_error(err: &FfiError) -> GpuErrorClass {
    err.classify()
}

/// Returns `true` when `err` represents a fatal Vulkan device error that requires tearing down [`VulkanDevice`].
/// Recoverable WSI surface errors (`SwapchainOutOfDate`, `SurfaceLost`) and bounded `OutOfMemory` return `false`.
#[inline]
#[must_use]
pub const fn is_fatal_vulkan_error(err: &FfiError) -> bool {
    match *err {
        FfiError::Vulkan { result, .. } => {
            matches!(classify_vulkan_result(result), GpuErrorClass::DeviceLost)
        }
        _ => false,
    }
}

/// RAII guard armed immediately after `vkAcquireNextImageKHR` succeeds.
///
/// Dropping an armed guard (via any early `?` error or unwind between `vkAcquireNextImageKHR`
/// and `vkQueueSubmit` taking ownership of the acquire semaphore) latches `aborted = true` so
/// the device marks the swapchain dirty and invalidates frame ages before the next acquire.
#[must_use = "dropping an armed AcquiredImageGuard marks the swapchain dirty"]
#[derive(Debug)]
pub struct AcquiredImageGuard {
    image_index: u32,
    armed: bool,
    aborted: Arc<AtomicBool>,
}

impl AcquiredImageGuard {
    /// Arms a new guard for acquired swapchain image `image_index`.
    pub fn arm(image_index: u32, aborted: Arc<AtomicBool>) -> Self {
        Self {
            image_index,
            armed: true,
            aborted,
        }
    }

    /// Disarms the guard once `vkQueueSubmit` has successfully taken ownership of the acquire semaphore.
    pub fn disarm(&mut self) {
        self.armed = false;
    }

    /// Returns `true` while the guard will trigger swapchain invalidation on drop.
    #[must_use]
    pub const fn is_armed(&self) -> bool {
        self.armed
    }

    /// Acquired swapchain image index tracked by this guard.
    #[must_use]
    pub const fn image_index(&self) -> u32 {
        self.image_index
    }
}

impl Drop for AcquiredImageGuard {
    fn drop(&mut self) {
        if self.armed {
            self.aborted.store(true, AtomicOrdering::Release);
        }
    }
}

/// Outcome of a best-effort teardown idle drain on [`DeviceLossGate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TeardownIdleState {
    /// All GPU work completed cleanly; handles may be destroyed synchronously.
    Idle,
    /// The Vulkan driver returned `VK_ERROR_DEVICE_LOST`; handles may be destroyed synchronously
    /// without calling `vkDeviceWaitIdle`.
    DriverLost,
    /// A fence timed out (`VK_TIMEOUT`) without driver-confirmed device loss; GPU work may still
    /// reference handles, so teardown MUST deliberately leak this retired Vulkan generation
    /// (device, instance, swapchain/surface, and `libvulkan`) rather than destroying in-use
    /// handles (`VUID-05149`) or spawning a detached thread that could outlive the display or `.so`.
    TimedOutInFlight,
}

#[derive(Debug, Default)]
struct DeviceLossInner {
    /// True ONLY when the Vulkan driver itself returned `VK_ERROR_DEVICE_LOST`.
    driver_lost: AtomicBool,
    /// True when a bounded `vkWaitForFences` timed out (`VK_TIMEOUT`).
    timed_out: AtomicBool,
}

/// Sticky device-loss / fence-timeout latch that retires the device immediately from rendering on
/// either `VK_ERROR_DEVICE_LOST` or `VK_TIMEOUT`, while distinguishing driver-confirmed device loss
/// from still-in-flight fence timeouts so teardown never destroys in-use GPU objects (`VUID-05149`).
#[derive(Debug, Clone, Default)]
struct DeviceLossGate(Arc<DeviceLossInner>);

impl DeviceLossGate {
    #[inline]
    #[must_use]
    fn is_driver_lost(&self) -> bool {
        self.0.driver_lost.load(AtomicOrdering::Acquire)
    }

    #[inline]
    #[must_use]
    fn is_timed_out(&self) -> bool {
        self.0.timed_out.load(AtomicOrdering::Acquire)
    }

    /// True when the device is retired from rendering (driver-confirmed loss OR fence timeout).
    #[inline]
    #[must_use]
    fn is_lost(&self) -> bool {
        self.is_driver_lost() || self.is_timed_out()
    }

    /// True when teardown must deliberately leak the retired Vulkan generation because a fence
    /// timed out without driver-confirmed `VK_ERROR_DEVICE_LOST`.
    #[inline]
    #[must_use]
    pub(super) fn should_leak_on_teardown(&self) -> bool {
        self.is_timed_out() && !self.is_driver_lost()
    }

    #[inline]
    fn mark_lost(&self) {
        self.0.driver_lost.store(true, AtomicOrdering::Release);
    }

    #[inline]
    fn mark_timed_out(&self) {
        self.0.timed_out.store(true, AtomicOrdering::Release);
    }

    /// Records `VK_ERROR_DEVICE_LOST` when returned by a Vulkan call.
    #[inline]
    fn record_vk_err(&self, call: &'static str, result: vk::Result) -> FfiError {
        if result == vk::Result::ERROR_DEVICE_LOST {
            self.mark_lost();
        }
        vk_err(call, result)
    }

    /// Maps a Vulkan result to [`FfiError`], latching device loss on `VK_ERROR_DEVICE_LOST`.
    #[inline]
    fn check_vk_result<T>(
        &self,
        call: &'static str,
        res: ash::prelude::VkResult<T>,
    ) -> Result<T, FfiError> {
        res.map_err(|e| self.record_vk_err(call, e))
    }

    /// Interprets a `vkWaitForFences` result under `call`:
    /// - `VK_ERROR_DEVICE_LOST` latches driver-confirmed device loss.
    /// - `VK_TIMEOUT` latches `timed_out` (distinct from driver-confirmed loss so teardown leaks
    ///   the retired generation instead of destroying in-use handles under `VUID-05149`), while
    ///   still surfacing fatal `VK_ERROR_DEVICE_LOST` so callers retire this generation immediately.
    #[inline]
    fn check_fence_wait_call(
        &self,
        call: &'static str,
        res: ash::prelude::VkResult<()>,
    ) -> Result<(), FfiError> {
        if self.is_lost() {
            return Err(vk_err(call, vk::Result::ERROR_DEVICE_LOST));
        }
        match res {
            Ok(()) => Ok(()),
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                self.mark_lost();
                Err(vk_err(call, vk::Result::ERROR_DEVICE_LOST))
            }
            Err(vk::Result::TIMEOUT) => {
                self.mark_timed_out();
                Err(vk_err(call, vk::Result::ERROR_DEVICE_LOST))
            }
            Err(e) => Err(vk_err(call, e)),
        }
    }

    /// Interprets a `vkWaitForFences` result: retires the generation immediately on both
    /// `VK_TIMEOUT` and `VK_ERROR_DEVICE_LOST`, while keeping the two states distinct for teardown.
    #[inline]
    fn check_fence_wait(&self, res: ash::prelude::VkResult<()>) -> Result<(), FfiError> {
        self.check_fence_wait_call("vkWaitForFences", res)
    }

    /// Drains submitted GPU work with a bounded fence wait (`drain_fences`) before invoking
    /// `wait_idle` (`vkDeviceWaitIdle`). When the device is already retired—or `drain_fences`
    /// observes a fence timeout / device loss—returns `VK_ERROR_DEVICE_LOST` immediately and
    /// never calls `wait_idle`.
    fn wait_idle_bounded(
        &self,
        drain_fences: impl FnOnce() -> Result<(), FfiError>,
        wait_idle: impl FnOnce() -> ash::prelude::VkResult<()>,
    ) -> Result<(), FfiError> {
        if self.is_lost() {
            return Err(vk_err("vkDeviceWaitIdle", vk::Result::ERROR_DEVICE_LOST));
        }
        drain_fences()?;
        if self.is_lost() {
            return Err(vk_err("vkDeviceWaitIdle", vk::Result::ERROR_DEVICE_LOST));
        }
        self.check_vk_result("vkDeviceWaitIdle", wait_idle())
    }

    /// Best-effort bounded idle drain for teardown paths (`detach_surface`, `Drop`).
    /// Skips both `drain_fences` and `wait_idle` once the device is lost or timed out, while
    /// returning [`TeardownIdleState::TimedOutInFlight`] when a fence timed out without
    /// driver-confirmed device loss so callers defer object destruction off the UI thread.
    fn wait_idle_for_teardown(
        &self,
        drain_fences: impl FnOnce() -> Result<(), FfiError>,
        wait_idle: impl FnOnce() -> ash::prelude::VkResult<()>,
    ) -> TeardownIdleState {
        if self.is_driver_lost() {
            return TeardownIdleState::DriverLost;
        }
        if self.is_timed_out() {
            return TeardownIdleState::TimedOutInFlight;
        }
        let _ = drain_fences();
        if self.is_driver_lost() {
            return TeardownIdleState::DriverLost;
        }
        if self.is_timed_out() {
            return TeardownIdleState::TimedOutInFlight;
        }
        match self.check_vk_result("vkDeviceWaitIdle", wait_idle()) {
            Ok(()) => TeardownIdleState::Idle,
            Err(_) if self.is_driver_lost() => TeardownIdleState::DriverLost,
            Err(_) => TeardownIdleState::Idle,
        }
    }
}

/// Why a physical Vulkan device was skipped during [`VulkanDevice::new`] adapter selection.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AdapterRejectReason {
    /// Physical device advertises a Vulkan API version below 1.1.
    ApiVersionTooOld(u32),
    /// Physical device exposes no queue family with `VK_QUEUE_GRAPHICS_BIT`.
    NoGraphicsQueue,
    /// Physical device exposes graphics queue(s) but none can present to the target surface.
    NoSurfaceSupport,
    /// Adapter is a CPU / software rasterizer rejected by [`AdapterFilter`].
    SoftwareAdapter,
    /// Adapter is a virtual GPU and `AdapterFilter::allow_virtual_gpu` is `false`.
    VirtualGpuDisallowed,
    /// Adapter VRAM is below `AdapterFilter::min_vram_bytes`.
    InsufficientVram {
        vram_bytes: u64,
        min_vram_bytes: u64,
    },
}

/// One physical Vulkan adapter skipped during [`VulkanDevice::new`] enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RejectedAdapter {
    name: String,
    vendor_id: u32,
    device_id: u32,
    device_type: DeviceType,
    reason: AdapterRejectReason,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueFamilyProbe {
    Found(u32, vk::QueueFlags, u32),
    NoGraphicsQueue,
    NoSurfaceSupport,
}

/// Returns `false` when the caller intentionally forces CPU fallback via `min_vram_bytes == u64::MAX`,
/// suppressing misleading `InsufficientVram` rejection logs on expected software-only requests.
#[inline]
#[must_use]
const fn should_log_rejected_adapters(filter: &AdapterFilter) -> bool {
    filter.min_vram_bytes < u64::MAX
}

fn classify_filter_rejection(adapter: &AdapterInfo, filter: &AdapterFilter) -> AdapterRejectReason {
    if AdapterFilter::is_software_adapter(adapter) {
        AdapterRejectReason::SoftwareAdapter
    } else if adapter.device_type == DeviceType::VirtualGpu && !filter.allow_virtual_gpu {
        AdapterRejectReason::VirtualGpuDisallowed
    } else {
        AdapterRejectReason::InsufficientVram {
            vram_bytes: adapter.vram_bytes,
            min_vram_bytes: filter.min_vram_bytes,
        }
    }
}

fn format_rejected_adapters_summary(
    reason: crate::FallbackReason,
    rejected: &[RejectedAdapter],
) -> String {
    use core::fmt::Write as _;

    if rejected.is_empty() {
        return format!(
            "no suitable Vulkan hardware adapter ({reason:?}): 0 physical devices enumerated"
        );
    }
    let mut out = format!(
        "no suitable Vulkan hardware adapter ({reason:?}); rejected {} adapter(s): ",
        rejected.len()
    );
    for (idx, item) in rejected.iter().enumerate() {
        if idx > 0 {
            out.push_str("; ");
        }
        let name = if item.name.is_empty() {
            "<unnamed>"
        } else {
            item.name.as_str()
        };
        let _ = write!(
            out,
            "\"{name}\" (0x{:04x}:0x{:04x}, {:?}: ",
            item.vendor_id, item.device_id, item.device_type
        );
        match item.reason {
            AdapterRejectReason::ApiVersionTooOld(v) => {
                let _ = write!(
                    out,
                    "api {}.{}.{} < 1.1",
                    vk::api_version_major(v),
                    vk::api_version_minor(v),
                    vk::api_version_patch(v)
                );
            }
            AdapterRejectReason::NoGraphicsQueue => out.push_str("no_graphics_queue"),
            AdapterRejectReason::NoSurfaceSupport => out.push_str("!surface_support"),
            AdapterRejectReason::SoftwareAdapter => out.push_str("software"),
            AdapterRejectReason::VirtualGpuDisallowed => out.push_str("virtual_gpu"),
            AdapterRejectReason::InsufficientVram {
                vram_bytes,
                min_vram_bytes,
            } => {
                let _ = write!(
                    out,
                    "vram {} MiB < {} MiB",
                    vram_bytes / (1024 * 1024),
                    min_vram_bytes / (1024 * 1024)
                );
            }
        }
        out.push(')');
    }
    out
}

/// Executes `body` under an armed [`AcquiredImageGuard`], returning `body`'s result.
/// Any early `Err` or unwind before `body` calls `guard.disarm()` leaves `aborted` latched `true`.
pub fn run_acquired_frame_boundary<T>(
    aborted: &Arc<AtomicBool>,
    image_index: u32,
    body: impl FnOnce(&mut AcquiredImageGuard) -> Result<T, FfiError>,
) -> Result<T, FfiError> {
    let mut guard = AcquiredImageGuard::arm(image_index, Arc::clone(aborted));
    body(&mut guard)
}

/// Returns the `pWaitDstStageMask` used for the swapchain acquire semaphore in `vkQueueSubmit`.
/// Direct LDR frames present via `vkCmdCopyImage` (transfer stage), so `VK_PIPELINE_STAGE_TRANSFER_BIT`
/// must be included alongside `VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT` to prevent SyncVal hazards.
#[inline]
#[must_use]
pub const fn swapchain_wait_stage_mask(direct_copy: bool) -> vk::PipelineStageFlags {
    if direct_copy {
        vk::PipelineStageFlags::from_raw(
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT.as_raw()
                | vk::PipelineStageFlags::TRANSFER.as_raw(),
        )
    } else {
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
    }
}

/// Bounded number of frames to keep probing a fixed-extent WSI surface (`current_extent != u32::MAX`)
/// after a viewport change before concluding the window manager permanently clamped the extent.
const FIXED_EXTENT_RECHECK_BUDGET: u8 = 30;

/// Unified 1:1 present geometry shared by `record_copy` and `record_post`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PresentGeometry {
    /// Clamped destination/copy/scissor rect `[0, 0, min(vp.w, out.w), min(vp.h, out.h)]`.
    scissor: [u32; 4],
    /// True when the present surface extends beyond the rendered viewport on X or Y.
    uncovered: bool,
    /// 1:1 reciprocal target capacity `[1.0 / target_cap[0].max(1), 1.0 / target_cap[1].max(1)]`.
    inv_target_cap: [f32; 2],
}

#[inline]
#[must_use]
fn compute_present_geometry(
    viewport: [u32; 2],
    out_extent: [u32; 2],
    target_cap: [u32; 2],
) -> PresentGeometry {
    PresentGeometry {
        scissor: [
            0,
            0,
            viewport[0].min(out_extent[0]),
            viewport[1].min(out_extent[1]),
        ],
        uncovered: out_extent[0] > viewport[0] || out_extent[1] > viewport[1],
        inv_target_cap: [
            1.0 / target_cap[0].max(1) as f32,
            1.0 / target_cap[1].max(1) as f32,
        ],
    }
}

#[inline]
fn linear_to_srgb_channel(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Encodes a premultiplied linear target clear color into the exact RGBA clear value expected by
/// `out` (`record_post` when `cfg.is_some()`, direct opaque LDR `record_copy` when `cfg.is_none()`).
///
/// Vulkan clear values are always in RGBA channel order: Vulkan automatically swizzles BGRA
/// formats and applies hardware linear->sRGB conversion only when `srgb_hw == true`.
#[must_use]
fn encode_clear_for_output(
    linear: [f32; 4],
    cfg: Option<PresentConfig>,
    srgb_hw: bool,
    premul: bool,
) -> [f32; 4] {
    if let Some(post_cfg) = cfg {
        let alpha = linear[3].clamp(0.0, 1.0);
        let mut rgb = [0.0f32; 3];
        for (dst, &ch) in rgb.iter_mut().zip(&linear[..3]) {
            let straight = if alpha > 1e-6 {
                ch.max(0.0) / alpha
            } else {
                0.0
            };
            let hdr = (straight * post_cfg.exposure).max(0.0);
            let mapped = if hdr > 0.95 {
                let over = hdr - 0.95;
                (0.95 + 0.05 * (over / (0.05 + over))).clamp(0.0, 1.0)
            } else {
                hdr.clamp(0.0, 1.0)
            };
            let encoded = if srgb_hw {
                mapped
            } else {
                linear_to_srgb_channel(mapped)
            };
            *dst = if premul { encoded * alpha } else { encoded };
        }
        [rgb[0], rgb[1], rgb[2], alpha]
    } else {
        let mut rgb = [0.0f32; 3];
        for (dst, &ch) in rgb.iter_mut().zip(&linear[..3]) {
            let c = ch.clamp(0.0, 1.0);
            *dst = if srgb_hw {
                c
            } else {
                linear_to_srgb_channel(c)
            };
        }
        [rgb[0], rgb[1], rgb[2], 1.0]
    }
}

#[derive(Clone, Copy)]
enum PostPassMode {
    /// Discard full attachment (`LOAD_OP_DONT_CARE`), render and scissor over `[0, 0, w, h]`.
    DiscardFull,
    /// Clear full attachment (`LOAD_OP_CLEAR`) over `[0, 0, w, h]` with `clear`, then scissor draw to `scissor`.
    ClearFull { clear: [f32; 4], scissor: [u32; 4] },
    /// Load attachment (`LOAD_OP_LOAD`), render over `render_area`, scissor to `scissor`.
    Load {
        render_area: [u32; 4],
        scissor: [u32; 4],
    },
}

/// Whether `record_copy` overwrites every pixel of the swapchain image and may safely transition
/// from `VK_IMAGE_LAYOUT_UNDEFINED` (discarding prior pixels and DCC metadata).
///
/// Disjoint dirty `tiles` can have bounding box `out_area == [0, 0, w, h]` while leaving most of
/// the image untouched; only an untiled full-extent copy may discard the swapchain image.
#[inline]
#[must_use]
fn record_copy_discards_swapchain(
    out_area: [u32; 4],
    out_extent: [u32; 2],
    tiles: &[[u32; 4]],
) -> bool {
    tiles.is_empty() && out_area == [0, 0, out_extent[0], out_extent[1]]
}

#[inline]
#[must_use]
fn record_copy_old_layout(
    is_swapchain: bool,
    post_presented: bool,
    out_area: [u32; 4],
    out_extent: [u32; 2],
    tiles: &[[u32; 4]],
) -> vk::ImageLayout {
    if !is_swapchain {
        if post_presented {
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
        } else {
            vk::ImageLayout::UNDEFINED
        }
    } else if record_copy_discards_swapchain(out_area, out_extent, tiles) {
        vk::ImageLayout::UNDEFINED
    } else {
        vk::ImageLayout::PRESENT_SRC_KHR
    }
}

/// Linear-light render target format (`VK_FORMAT_R16G16B16A16_SFLOAT`).
pub const TARGET_FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
/// Offscreen present output format (`VK_FORMAT_R8G8B8A8_UNORM`, software sRGB OETF).
pub const OUTPUT_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
/// GPU glyph atlas format (`VK_FORMAT_R16_SFLOAT`).
const GLYPH_ATLAS_FORMAT: vk::Format = vk::Format::R16_SFLOAT;

/// IEEE half to `f32` (subnormals, infinities and NaN included).
fn f16_to_f32(h: u16) -> f32 {
    let (sign, exp, mant) = (
        u32::from(h >> 15) << 31,
        u32::from(h >> 10) & 0x1f,
        u32::from(h) & 0x3ff,
    );
    match exp {
        0 => {
            f32::from_bits(sign) + if sign == 0 { 1.0 } else { -1.0 } * mant as f32 * 2f32.powi(-24)
        }
        31 => f32::from_bits(sign | 0x7f80_0000 | (mant << 13)),
        _ => f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13)),
    }
}

/// Frames a target keeps the HDR format after drawing HDR content, so content that flickers across the HDR
/// threshold does not switch targets (a full frame each way) every frame.
const HDR_HOLD: u64 = 30;

/// Default per-slot atlas staging capacity in bytes (one disjoint slice per [`FRAMES_IN_FLIGHT`] slot; grows
/// dynamically on demand when a frame uploads more bytes, e.g. a 4096×4096 RGBA8 image atlas).
pub const ATLAS_STAGING_BYTES: usize = 2 << 20;

pub use morf_hal_core::atlas_uploads_bytes;

/// Hardware GPU fence wait ceiling (2 s), strictly below 5 s UI hang watchdogs so a stalled
/// GPU fence transitions cleanly to device-loss fallback before tripping host UI hang guards.
const FENCE_TIMEOUT_NS: u64 = 2_000_000_000;
/// Longest wait for the window system to hand over an image: one frame at 10 Hz.
///
/// A compositor keeps every image of a window nobody can see. The caller is the
/// host's UI thread, so waiting as long as for the GPU would freeze the host.
const ACQUIRE_TIMEOUT_NS: u64 = 100_000_000;
/// After this many frames in a row without an image, the swapchain is rebuilt in case it is stuck.
const MISSES_BEFORE_REBUILD: u32 = 20;
/// Software Vulkan rasterizers (e.g. lavapipe) under SyncVal + GPU-AV run orders of magnitude slower than
/// hardware GPUs; give `DeviceType::Cpu` adapters a generous wait budget while keeping the 2 s hardware guard.
const SOFTWARE_FENCE_TIMEOUT_NS: u64 = 60_000_000_000;

/// Returns the `vkAcquireNextImageKHR` timeout in nanoseconds.
///
/// WSI image acquisition ALWAYS stays short (`<= ACQUIRE_TIMEOUT_NS`, 100 ms) across every
/// adapter type — including CPU/software rasterizers — so a stalled compositor never freezes
/// the DAW UI thread. Software shader/fence completion budgets live solely in
/// [`fence_timeout_for_device_type`].
#[inline]
#[must_use]
const fn acquire_timeout_for_missed(missed: u32) -> u64 {
    if missed > 0 { 0 } else { ACQUIRE_TIMEOUT_NS }
}

/// Returns the `vkWaitForFences` timeout in nanoseconds for `device_type`.
#[inline]
#[must_use]
const fn fence_timeout_for_device_type(device_type: DeviceType) -> u64 {
    if matches!(device_type, DeviceType::Cpu) {
        SOFTWARE_FENCE_TIMEOUT_NS
    } else {
        FENCE_TIMEOUT_NS
    }
}
/// Frames the CPU may record while the GPU still runs earlier ones (each owns a command buffer, fence,
/// quad descriptor set, acquire semaphore and two timestamp queries).
pub const FRAMES_IN_FLIGHT: usize = 2;

const COLOR_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

const COLOR_LAYERS: vk::ImageSubresourceLayers = vk::ImageSubresourceLayers {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    mip_level: 0,
    base_array_layer: 0,
    layer_count: 1,
};

/// Vertex + fragment stages for the push constants (16 B for quads, 32 B for strokes).
const PUSH_STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::VERTEX.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw(),
);

#[inline]
fn vk_err(call: &'static str, result: vk::Result) -> FfiError {
    FfiError::Vulkan {
        call,
        result: result.as_raw(),
    }
}

#[inline]
fn vk_res<T>(call: &'static str, res: ash::prelude::VkResult<T>) -> Result<T, FfiError> {
    res.map_err(|e| vk_err(call, e))
}

/// Maps `vkCreateInstance` errors on Linux VMs / headless hosts without a usable Vulkan ICD
/// (`VK_ERROR_INCOMPATIBLE_DRIVER` `-9`, `VK_ERROR_EXTENSION_NOT_PRESENT` `-7`) to benign
/// `FfiError::NoHardwareAdapter` instead of surfacing a hard GPU probe fault.
fn classify_vk_create_instance_error(err: vk::Result) -> FfiError {
    if matches!(
        err,
        vk::Result::ERROR_INCOMPATIBLE_DRIVER | vk::Result::ERROR_EXTENSION_NOT_PRESENT
    ) {
        FfiError::NoHardwareAdapter(crate::FallbackReason::NoAdaptersFound)
    } else {
        vk_err("vkCreateInstance", err)
    }
}

#[inline]
fn f32x8_to_bytes(v: [f32; 8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, f) in v.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&f.to_ne_bytes());
    }
    out
}

/// `VkPhysicalDeviceLimits::timestampPeriod` (ns per tick).
fn timestamp_period(props: &vk::PhysicalDeviceProperties) -> f32 {
    props.limits.timestamp_period.max(0.0)
}

static CACHE_DIR_OVERRIDE: std::sync::Mutex<Option<Option<std::path::PathBuf>>> =
    std::sync::Mutex::new(None);

/// Overrides the on-disk directory used for `VkPipelineCache` persistence without mutating process env vars.
/// `Some(Some(dir))` uses `dir`, `Some(None)` disables disk persistence, and `None` restores default lookup.
pub fn set_pipeline_cache_dir(dir: Option<Option<std::path::PathBuf>>) {
    if let Ok(mut slot) = CACHE_DIR_OVERRIDE.lock() {
        *slot = dir;
    }
}

/// On-disk `VkPipelineCache` path keyed by `(vendor_id, device_id, driver_version, pipelineCacheUUID)`.
/// `MORF_PIPELINE_CACHE_DIR=""` disables disk persistence; setting it overrides the cache directory.
fn pipeline_cache_path(props: &vk::PhysicalDeviceProperties) -> Option<std::path::PathBuf> {
    let dir = if let Ok(slot) = CACHE_DIR_OVERRIDE.lock()
        && let Some(over) = slot.as_ref()
    {
        over.clone()?
    } else {
        match std::env::var_os("MORF_PIPELINE_CACHE_DIR") {
            Some(v) if v.is_empty() => return None,
            Some(v) => std::path::PathBuf::from(v),
            None => std::env::var_os("XDG_CACHE_HOME")
                .filter(|v| !v.is_empty())
                .map(|v| std::path::PathBuf::from(v).join("morf"))
                .or_else(|| {
                    std::env::var_os("HOME")
                        .filter(|v| !v.is_empty())
                        .map(|v| std::path::PathBuf::from(v).join(".cache").join("morf"))
                })
                .unwrap_or_else(|| std::env::temp_dir().join("morf-vk-cache")),
        }
    };
    let mut hex = String::with_capacity(32);
    for &b in &props.pipeline_cache_uuid {
        use core::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Some(dir.join(format!(
        "vk-pso-{:04x}-{:04x}-{:08x}-{hex}.bin",
        props.vendor_id, props.device_id, props.driver_version
    )))
}

fn has_extension(props: &[vk::ExtensionProperties], name: &CStr) -> bool {
    props
        .iter()
        .any(|p| p.extension_name_as_c_str().ok() == Some(name))
}

// One image must fit on one eligible heap. Discrete GPUs require DEVICE_LOCAL VRAM;
// integrated GPUs (e.g. 64 MiB BIOS UMA APUs with multi-GiB GTT) also use shared heaps.
// Skip heaps whose driver reports a zero budget limit so an unreported heap does not
// abort headroom checks for others.
fn adapter_heap_headroom(
    device_type: DeviceType,
    heaps: &[vk::MemoryHeap],
    budget: &vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>,
) -> Option<u64> {
    let include_shared = matches!(device_type, DeviceType::IntegratedGpu);
    let mut largest = None;
    for (i, heap) in heaps.iter().enumerate() {
        if !include_shared && !heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL) {
            continue;
        }
        let limit = budget.heap_budget[i];
        if limit == 0 {
            continue;
        }
        let remaining = limit.saturating_sub(budget.heap_usage[i]);
        largest = Some(remaining.max(largest.unwrap_or(0)));
    }
    largest
}

#[cfg(test)]
fn local_heap_headroom(
    heaps: &[vk::MemoryHeap],
    budget: &vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>,
) -> Option<u64> {
    adapter_heap_headroom(DeviceType::DiscreteGpu, heaps, budget)
}

/// Computes `(vram_bytes, shared_bytes)` from physical-device memory heaps.
///
/// Integrated GPUs (e.g. 64 MiB BIOS UMA APUs backed by multi-GiB GTT) report
/// `vram_bytes = device_local.max(host_visible_shared)` so adapter selection floors
/// reflect usable unified memory rather than a tiny BIOS carveout.
fn adapter_memory_bytes(device_type: DeviceType, heaps: &[vk::MemoryHeap]) -> (u64, u64) {
    let device_local = heaps
        .iter()
        .filter(|h| h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .map(|h| h.size)
        .max()
        .unwrap_or(0);
    let shared_bytes = heaps
        .iter()
        .filter(|h| !h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .map(|h| h.size)
        .max()
        .unwrap_or(0);
    let vram_bytes = if matches!(device_type, DeviceType::IntegratedGpu) {
        device_local.max(shared_bytes)
    } else {
        device_local
    };
    (vram_bytes, shared_bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwapchainCreateRecovery {
    RetryRecreateSurface,
    RetryRequeryCapabilities,
    Fail,
}

const fn classify_swapchain_create_error(
    result: vk::Result,
    attempt: usize,
) -> SwapchainCreateRecovery {
    if attempt == 0 {
        match result {
            vk::Result::ERROR_SURFACE_LOST_KHR => SwapchainCreateRecovery::RetryRecreateSurface,
            vk::Result::ERROR_OUT_OF_DATE_KHR => SwapchainCreateRecovery::RetryRequeryCapabilities,
            _ => SwapchainCreateRecovery::Fail,
        }
    } else {
        SwapchainCreateRecovery::Fail
    }
}

/// Image, its memory, and a 2D colour view (null handles are absent).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VulkanImage {
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub view: vk::ImageView,
}

/// Render target as seen by the executor; it rests in `COLOR_ATTACHMENT_OPTIMAL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VulkanTarget {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub extent: [u32; 2],
}

#[derive(Debug, Clone, Copy, Default)]
pub struct VulkanBuffer {
    pub buffer: vk::Buffer,
    pub memory: vk::DeviceMemory,
    pub capacity: usize,
}

/// Persistently mapped staging buffer: ring uploads in `[0, ring_capacity)`, atlas rows
/// and readback in `[atlas_offset, capacity)`. Active slices are copied into `DEVICE_LOCAL` SSBOs.
#[derive(Debug, Clone, Copy)]
pub struct VulkanStaging {
    pub buffer: vk::Buffer,
    pub ptr: *mut u8,
    pub ring_capacity: usize,
    pub atlas_offset: usize,
    pub capacity: usize,
}

/// Vertex-extruded stroke pipelines (target direct/composite and `MAX`-blend coverage into `scratch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VulkanStroke {
    pub direct: vk::Pipeline,
    pub cov: vk::Pipeline,
    pub scratch: VulkanImage,
    /// Allocated pixel extent of `scratch` (`[0, 0]` when `scratch.image.is_null()`).
    /// Bundled with `scratch` so executor validation can never desync from the backing image.
    pub scratch_extent: [u32; 2],
}

impl VulkanStroke {
    #[inline]
    #[must_use]
    pub fn validated_scratch_extent(self) -> [u32; 2] {
        if self.scratch.image.is_null() {
            [0; 2]
        } else {
            self.scratch_extent
        }
    }
}

/// Pipeline layout and descriptor set bound with every pipeline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VulkanBindings {
    pub layout: vk::PipelineLayout,
    pub set: vk::DescriptorSet,
}

const fn vk_format(f: AtlasFormat) -> vk::Format {
    match f {
        AtlasFormat::R8Unorm => vk::Format::R8_UNORM,
        AtlasFormat::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
        AtlasFormat::R32Float => vk::Format::R32_SFLOAT,
        AtlasFormat::Rgba16Float => TARGET_FORMAT,
        AtlasFormat::Rgba32Float => vk::Format::R32G32B32A32_SFLOAT,
    }
}

fn image_barrier(
    d: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    layouts: [vk::ImageLayout; 2],
    access: [vk::AccessFlags; 2],
    stages: [vk::PipelineStageFlags; 2],
) {
    let b = vk::ImageMemoryBarrier::default()
        .src_access_mask(access[0])
        .dst_access_mask(access[1])
        .old_layout(layouts[0])
        .new_layout(layouts[1])
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(COLOR_RANGE);
    // SAFETY: callers pass a recording command buffer and a live image (executor/device contract); one stack barrier.
    unsafe {
        d.cmd_pipeline_barrier(
            cmd,
            stages[0],
            stages[1],
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[b],
        );
    }
}

/// Swapchain state of an attached [`NativeSurface`] (see [`VulkanDevice::swapchain_status`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapchainStatus {
    pub extent: [u32; 2],
    pub format: u32,
    pub image_count: usize,
    pub presents: u64,
    pub rebuilds: u32,
}

/// Native window handle stored so [`VulkanDevice`] can recreate `VkSurfaceKHR` on `VK_ERROR_SURFACE_LOST_KHR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VulkanSurfaceSource {
    Native(NativeSurface),
    Xcb { connection: usize, window: u32 },
}

/// `images` holds `(image, view, render-done semaphore)`; null `handle` while the window is minimised or awaiting recovery.
/// `acquire` has one semaphore per frame slot, so a frame in flight never shares one. `dirty` forces a rebuild
/// (out of date, surface lost, an acquired image never submitted); `surface_lost` recreates `VkSurfaceKHR` before
/// rebuilding the swapchain; `recheck` (suboptimal) rebuilds only when the surface's extent differs from the swapchain's.
#[derive(Default)]
struct Swapchain {
    source: Option<VulkanSurfaceSource>,
    surface: vk::SurfaceKHR,
    handle: vk::SwapchainKHR,
    format: vk::Format,
    srgb_hw: bool,
    copy_dst: bool,
    transparent: bool,
    composite_alpha: vk::CompositeAlphaFlagsKHR,
    extent: [u32; 2],
    requested: [u32; 2],
    images: Vec<(vk::Image, vk::ImageView, vk::Semaphore)>,
    acquire: [vk::Semaphore; FRAMES_IN_FLIGHT],
    present_mode: vk::PresentModeKHR,
    dirty: bool,
    surface_lost: bool,
    recheck: bool,
    /// Bounded remaining frames to re-query a fixed-extent WSI surface after a viewport change
    /// whose surface extent has not yet caught up.
    recheck_frames: u8,
    /// True when the last fixed-extent surface query (`caps.current_extent.width != u32::MAX`)
    /// still differed from the requested viewport.
    fixed_extent_mismatch: bool,
    /// Frames in a row that got no image from the window system.
    missed: u32,
    presents: u64,
    rebuilds: u32,
}

impl Swapchain {
    /// True only when this swapchain generation holds a live handle, at least one image view,
    /// and a full set of non-null acquire semaphores (preventing `VUID-01780`).
    #[inline]
    #[must_use]
    fn is_ready_for_acquire(&self) -> bool {
        !self.handle.is_null()
            && !self.images.is_empty()
            && self.acquire.iter().all(|a| !a.is_null())
    }
}

/// Selects a `VkCompositeAlphaFlagBitsKHR` value from `supported`.
#[must_use]
pub fn pick_composite_alpha(
    supported: vk::CompositeAlphaFlagsKHR,
    transparent: bool,
) -> vk::CompositeAlphaFlagsKHR {
    let order = if transparent {
        [
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::INHERIT,
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::OPAQUE,
        ]
    } else {
        [
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::INHERIT,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
        ]
    };
    order
        .into_iter()
        .find(|&b| supported.contains(b))
        .unwrap_or(vk::CompositeAlphaFlagsKHR::OPAQUE)
}

/// Pure swapchain creation parameters derived from surface capabilities and present modes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SwapchainCreateConfig {
    present_mode: vk::PresentModeKHR,
    min_image_count: u32,
    image_usage: vk::ImageUsageFlags,
    clipped: bool,
}

impl SwapchainCreateConfig {
    #[inline]
    const fn copy_dst(self) -> bool {
        self.image_usage.contains(vk::ImageUsageFlags::TRANSFER_DST)
    }
}

/// Chooses swapchain parameters from surface capabilities and present modes.
///
/// Primary (`conservative == false`) prefers `MAILBOX` over `FIFO`, requests one extra image when
/// `max_image_count` allows, and includes `TRANSFER_DST` when supported.
///
/// Conservative (`conservative == true`) is used once as a fallback when `vkCreateSwapchainKHR`
/// returns `VK_ERROR_INITIALIZATION_FAILED`: it drops to `FIFO`, `caps.min_image_count`, and
/// `COLOR_ATTACHMENT`-only usage (clearing `copy_dst`) while keeping `clipped = false` so partial
/// presents still preserve untouched pixels.
fn choose_swapchain_config(
    caps: &vk::SurfaceCapabilitiesKHR,
    modes: &[vk::PresentModeKHR],
    conservative: bool,
) -> SwapchainCreateConfig {
    if conservative {
        SwapchainCreateConfig {
            present_mode: vk::PresentModeKHR::FIFO,
            min_image_count: caps.min_image_count,
            image_usage: vk::ImageUsageFlags::COLOR_ATTACHMENT,
            clipped: false,
        }
    } else {
        let present_mode = if modes.contains(&vk::PresentModeKHR::MAILBOX) {
            vk::PresentModeKHR::MAILBOX
        } else {
            vk::PresentModeKHR::FIFO
        };
        let max_images = if caps.max_image_count == 0 {
            u32::MAX
        } else {
            caps.max_image_count
        };
        let min_image_count = caps.min_image_count.saturating_add(1).min(max_images);
        let image_usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
            | (caps.supported_usage_flags & vk::ImageUsageFlags::TRANSFER_DST);
        SwapchainCreateConfig {
            present_mode,
            min_image_count,
            image_usage,
            clipped: false,
        }
    }
}

/// Swapchain properties that govern whether direct 8-bit LDR `vkCmdCopyImage` presentation is valid.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SwapchainLdrState {
    has_handle: bool,
    pending_rebuild: bool,
    copy_dst: bool,
    format: vk::Format,
}

impl SwapchainLdrState {
    /// Builds LDR eligibility state from live swapchain flags.
    ///
    /// `recheck` (`VK_SUBOPTIMAL_KHR` at an unchanged extent) intentionally does not set
    /// `pending_rebuild`: otherwise `switches_target()` before `execute_effects` would force a
    /// full redraw on every partial frame whenever the WSI reports persistent `VK_SUBOPTIMAL_KHR`.
    /// `execute_effects` reconciles `recheck` via `prepare_swapchain_for_viewport` before
    /// choosing `format`, and `swapchain_compatible_with_ldr` still guards acquire if a rebuild
    /// clears `copy_dst` or changes channel order.
    const fn from_swapchain_flags(
        has_handle: bool,
        dirty: bool,
        surface_lost: bool,
        _recheck: bool,
        copy_dst: bool,
        format: vk::Format,
    ) -> Self {
        Self {
            has_handle,
            pending_rebuild: dirty || surface_lost,
            copy_dst,
            format,
        }
    }
}

/// Maps a swapchain format to its matching 8-bit sRGB direct-copy target format.
///
/// Only strictly 8-bit BGRA/RGBA formats (`B8G8R8A8_{UNORM,SRGB}` and `R8G8B8A8_{UNORM,SRGB}`)
/// are eligible for raw-byte `vkCmdCopyImage` direct LDR presentation; 10-bit/16-bit and other
/// swapchain formats return `None` so presentation routes through `record_post` (`COLOR_ATTACHMENT`).
const fn ldr_format_for_swapchain(format: vk::Format) -> Option<vk::Format> {
    match format {
        vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => Some(vk::Format::B8G8R8A8_SRGB),
        vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => Some(vk::Format::R8G8B8A8_SRGB),
        _ => None,
    }
}

/// Resolves the 8-bit sRGB direct-copy target format for a frame, or `None` when the frame must
/// render to `TARGET_FORMAT` and present via `record_post` (`COLOR_ATTACHMENT`).
///
/// An attached swapchain with a null handle, pending rebuild (`dirty`/`surface_lost`),
/// `copy_dst == false`, or a non-8-bit BGRA/RGBA format never assumes direct-copy LDR,
/// preventing invalid `vkCmdCopyImage` onto conservative fallback or 10-bit/16-bit swapchains.
fn resolve_ldr_format(swapchain: Option<SwapchainLdrState>) -> Option<vk::Format> {
    match swapchain {
        None => Some(vk::Format::R8G8B8A8_SRGB),
        Some(s) if s.has_handle && !s.pending_rebuild && s.copy_dst => {
            ldr_format_for_swapchain(s.format)
        }
        Some(_) => None,
    }
}

/// Returns `true` when an acquired present target `(dst_copy_dst, dst_format)` can receive a frame
/// prepared for `(ldr, target_format)`.
///
/// Non-LDR frames (`ldr == false`) present through `record_post` (`COLOR_ATTACHMENT`), so any
/// destination format and `copy_dst` capability is valid. Direct LDR frames (`ldr == true`) copy
/// raw bytes with `vkCmdCopyImage`, which requires `dst_copy_dst == true` and an 8-bit
/// `B8G8R8A8`/`R8G8B8A8` swapchain format matching `target_format`'s channel order.
fn swapchain_compatible_with_ldr(
    ldr: bool,
    target_format: vk::Format,
    dst_copy_dst: bool,
    dst_format: vk::Format,
) -> bool {
    if !ldr {
        return true;
    }
    if !dst_copy_dst {
        return false;
    }
    ldr_format_for_swapchain(dst_format) == Some(target_format)
}

enum AcquireStep {
    Ready(u32),
    RebuildAndRetry,
    Fallback(morf_hal_core::PresentOutcome),
}

fn apply_acquire_result(
    s: &mut Swapchain,
    device_loss: &DeviceLossGate,
    attempt: usize,
    res: Result<(u32, bool), vk::Result>,
) -> Result<AcquireStep, FfiError> {
    match res {
        Ok((index, suboptimal)) => {
            s.recheck |= suboptimal;
            s.missed = 0;
            Ok(AcquireStep::Ready(index))
        }
        Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
            s.surface_lost = true;
            s.dirty = true;
            if attempt == 0 {
                Ok(AcquireStep::RebuildAndRetry)
            } else {
                Ok(AcquireStep::Fallback(morf_hal_core::PresentOutcome::Retry))
            }
        }
        Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
            s.dirty = true;
            if attempt == 0 {
                Ok(AcquireStep::RebuildAndRetry)
            } else {
                Ok(AcquireStep::Fallback(morf_hal_core::PresentOutcome::Retry))
            }
        }
        // The swapchain is fine, only nobody looks at it: draw offscreen and ask again later.
        Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => {
            s.missed += 1;
            s.dirty |= s.missed.is_multiple_of(MISSES_BEFORE_REBUILD);
            Ok(AcquireStep::Fallback(morf_hal_core::PresentOutcome::Hidden))
        }
        Err(r) => Err(device_loss.record_vk_err("vkAcquireNextImageKHR", r)),
    }
}

fn swapchain_needs_prepare(s: &Swapchain, viewport: [u32; 2]) -> bool {
    s.surface_lost
        || s.dirty
        || s.recheck
        || s.recheck_frames > 0
        || s.requested != viewport
        || (s.handle.is_null() && !s.surface.is_null())
}

fn seed_swapchain_prepare(s: &mut Swapchain, viewport: [u32; 2]) {
    let viewport_changed = s.requested != viewport;
    let was_null_handle = s.handle.is_null();
    (s.requested, s.recheck) = (viewport, false);
    if viewport_changed || was_null_handle {
        s.recheck_frames = FIXED_EXTENT_RECHECK_BUDGET;
        s.fixed_extent_mismatch = false;
    }
}

fn apply_built_swapchain_extent(s: &mut Swapchain, cur_width: u32, extent: [u32; 2]) {
    if cur_width == u32::MAX || extent == s.requested || extent.contains(&0) {
        s.recheck_frames = 0;
        s.fixed_extent_mismatch = false;
    } else {
        s.fixed_extent_mismatch = true;
    }
}

fn reconcile_swapchain_extent(
    s: &mut Swapchain,
    cur_width: u32,
    ext: [u32; 2],
    viewport: [u32; 2],
) -> bool {
    let need_rebuild = ext != s.extent || (s.handle.is_null() && !ext.contains(&0));
    if cur_width == u32::MAX || ext == viewport || ext.contains(&0) {
        s.recheck_frames = 0;
        s.fixed_extent_mismatch = false;
    } else {
        s.recheck_frames = s.recheck_frames.saturating_sub(1);
        s.fixed_extent_mismatch = true;
    }
    need_rebuild
}

fn apply_queue_present_result(
    s: &mut Swapchain,
    device_loss: &DeviceLossGate,
    res: Result<bool, vk::Result>,
) -> Result<morf_hal_core::PresentOutcome, FfiError> {
    match res {
        Ok(suboptimal) => {
            s.presents += 1;
            s.recheck |= suboptimal;
            if !s.handle.is_null() && s.fixed_extent_mismatch && s.recheck_frames > 0 {
                Ok(morf_hal_core::PresentOutcome::Retry)
            } else {
                Ok(morf_hal_core::PresentOutcome::Shown)
            }
        }
        Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
            s.surface_lost = true;
            s.dirty = true;
            Ok(morf_hal_core::PresentOutcome::Retry)
        }
        Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
            s.dirty = true;
            Ok(morf_hal_core::PresentOutcome::Retry)
        }
        Err(r) => Err(device_loss.record_vk_err("vkQueuePresentKHR", r)),
    }
}

enum BeginPresentOutcome {
    Ready(PresentOut, Option<AcquiredImageGuard>),
    /// A reactive swapchain rebuild or offscreen fallback invalidated the frame's direct-LDR
    /// target/pipeline assumptions (e.g. conservative fallback cleared `copy_dst` or channel order
    /// changed); caller must re-prepare with `TARGET_FORMAT` or request a full frame.
    LdrIncompatible,
}

/// Bloom levels (1/2, 1/4, 1/8 res) and the RGBA8 offscreen output. Each slot's seven post descriptor sets:
/// threshold-down(target), down(b0), down(b1), up(b2), up(b1), present(target, b0), present(target, none).
/// `generation` changes whenever a view the post sets name is replaced; each slot rewrites its sets to match.
/// Bloom levels are created on the first frame that blooms.
#[derive(Default)]
struct PostChain {
    extent: [u32; 2],
    cap: [u32; 2],
    bloom: [VulkanImage; 3],
    output: VulkanImage,
    output_recreates: u64,
    presented: bool,
    generation: u64,
    present_pipes: Vec<(vk::Format, vk::Pipeline)>,
}

/// Tracks which region of the current `self.staging.buffer` a Vulkan slot's submitted GPU copy reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum StagingUse {
    /// Slot is idle or reads only a retired staging buffer.
    #[default]
    None,
    /// Slot reads `TripleRingBuffer` slot `r` in the current `self.staging.buffer`.
    RingSlot(usize),
    /// Slot reads arbitrary offsets in the current `self.staging.buffer` (direct `ring_mut` caller).
    WholeRing,
}

/// One frame in flight: command buffer, fence, quad and coverage sets, post sets (and their generation),
/// the number of the frame it last submitted (0 = idle), and which staging region it still reads.
#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    set: vk::DescriptorSet,
    coverage_set: vk::DescriptorSet,
    post: [vk::DescriptorSet; 7],
    post_generation: u64,
    frame: u64,
    staging_use: StagingUse,
}

/// Where one frame's present pass lands: swapchain image `swap` or the offscreen output (`None`).
#[derive(Clone, Copy)]
struct PresentOut {
    image: vk::Image,
    view: vk::ImageView,
    format: vk::Format,
    extent: [u32; 2],
    fb_extent: [u32; 2],
    pipe: vk::Pipeline,
    srgb_hw: bool,
    premul: bool,
    swap: Option<u32>,
    sems: [vk::Semaphore; 2],
    area: [u32; 4],
    outcome: morf_hal_core::PresentOutcome,
}

/// Cached Vulkan 1.1 `VkRenderPass` (keyed by `(format, load_op)`) and `VkFramebuffer` (keyed by `view`)
/// objects. All single-color-attachment passes of the same `format` are mutually compatible (Vulkan §8.2),
/// so one framebuffer per `VkImageView` serves LOAD, CLEAR, and DONT_CARE passes and is evicted before its
/// view is destroyed on resize, detach, or drop.
#[derive(Default)]
pub(super) struct RenderPassCache {
    passes: Vec<((vk::Format, vk::AttachmentLoadOp), vk::RenderPass)>,
    framebuffers: Vec<(vk::ImageView, vk::Format, [u32; 2], vk::Framebuffer)>,
}

impl RenderPassCache {
    pub(super) fn get_or_create_pass(
        &mut self,
        device: &ash::Device,
        format: vk::Format,
        load_op: vk::AttachmentLoadOp,
    ) -> Result<vk::RenderPass, FfiError> {
        if let Some(&(_, rp)) = self.passes.iter().find(|&&(k, _)| k == (format, load_op)) {
            return Ok(rp);
        }
        let att = [vk::AttachmentDescription::default()
            .format(format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(load_op)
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
        // SAFETY: all create-info structs live on the stack for the call on live `device`.
        let rp = vk_res("vkCreateRenderPass", unsafe {
            device.create_render_pass(&rpci, None)
        })?;
        self.passes.push(((format, load_op), rp));
        Ok(rp)
    }

    pub(super) fn acquire_pass_and_fb(
        &mut self,
        device: &ash::Device,
        format: vk::Format,
        load_op: vk::AttachmentLoadOp,
        view: vk::ImageView,
        fb_extent: [u32; 2],
    ) -> Result<(vk::RenderPass, vk::Framebuffer), FfiError> {
        let rp = self.get_or_create_pass(device, format, load_op)?;
        if let Some(&(_, _, _, fb)) = self
            .framebuffers
            .iter()
            .find(|&&(v, fmt, ext, _)| v == view && fmt == format && ext == fb_extent)
        {
            return Ok((rp, fb));
        }
        let compat_rp = self.get_or_create_pass(device, format, vk::AttachmentLoadOp::LOAD)?;
        let attachments = [view];
        let fbci = vk::FramebufferCreateInfo::default()
            .render_pass(compat_rp)
            .attachments(&attachments)
            .width(fb_extent[0].max(1))
            .height(fb_extent[1].max(1))
            .layers(1);
        // SAFETY: stack create-info referencing live compatible `compat_rp` and `view`.
        let fb = vk_res("vkCreateFramebuffer", unsafe {
            device.create_framebuffer(&fbci, None)
        })?;
        self.framebuffers.push((view, format, fb_extent, fb));
        Ok((rp, fb))
    }

    pub(super) fn destroy_view_fbs(&mut self, device: &ash::Device, view: vk::ImageView) {
        if view.is_null() {
            return;
        }
        let mut i = 0;
        while i < self.framebuffers.len() {
            if self.framebuffers[i].0 == view {
                let (_, _, _, fb) = self.framebuffers.swap_remove(i);
                if !fb.is_null() {
                    // SAFETY: caller drained GPU work referencing `view`; `fb` belongs to `device` and is destroyed once.
                    unsafe { device.destroy_framebuffer(fb, None) };
                }
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn destroy_all(&mut self, device: &ash::Device) {
        for (_, _, _, fb) in self.framebuffers.drain(..) {
            if !fb.is_null() {
                // SAFETY: device is idle during Drop; every framebuffer is destroyed once.
                unsafe { device.destroy_framebuffer(fb, None) };
            }
        }
        for (_, rp) in self.passes.drain(..) {
            if !rp.is_null() {
                // SAFETY: device is idle during Drop and all pipelines/framebuffers are destroyed; each render pass is destroyed once.
                unsafe { device.destroy_render_pass(rp, None) };
            }
        }
    }

    pub(super) fn pass_count(&self) -> usize {
        self.passes.len()
    }
    pub(super) fn framebuffer_count(&self) -> usize {
        self.framebuffers.len()
    }
}

/// Borrowed Vulkan 1.1 render-pass/framebuffer helper threaded into `VulkanFfiExecutor` and `VulkanFx`.
#[derive(Clone, Copy)]
pub(super) struct RenderPassCtx<'a> {
    pub device: &'a ash::Device,
    pub cache: &'a core::cell::RefCell<RenderPassCache>,
}

impl RenderPassCtx<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin(
        self,
        cmd: vk::CommandBuffer,
        view: vk::ImageView,
        format: vk::Format,
        fb_extent: [u32; 2],
        area: vk::Rect2D,
        load_op: vk::AttachmentLoadOp,
        clear_color: [f32; 4],
    ) -> Result<(), FfiError> {
        let (rp, fb) = self.cache.borrow_mut().acquire_pass_and_fb(
            self.device,
            format,
            load_op,
            view,
            fb_extent,
        )?;
        let clear_val = vk::ClearValue {
            color: vk::ClearColorValue {
                float32: clear_color,
            },
        };
        let clears = if load_op == vk::AttachmentLoadOp::CLEAR {
            core::slice::from_ref(&clear_val)
        } else {
            &[]
        };
        let bi = vk::RenderPassBeginInfo::default()
            .render_pass(rp)
            .framebuffer(fb)
            .render_area(area)
            .clear_values(clears);
        // SAFETY: `cmd` is recording outside any render pass; `rp` and `fb` are compatible live Vulkan 1.1
        // handles on `self.device`, `area` lies within `fb_extent`, and `clear_val` outlives the call.
        unsafe {
            self.device
                .cmd_begin_render_pass(cmd, &bi, vk::SubpassContents::INLINE);
        }
        Ok(())
    }

    pub(super) fn end(self, cmd: vk::CommandBuffer) {
        // SAFETY: `cmd` is recording inside an active Vulkan 1.1 render pass started by `Self::begin`.
        unsafe { self.device.cmd_end_render_pass(cmd) };
    }
}

/// Device memory of retired target-sized images, kept for the next image of a similar size. A resize then
/// reuses memory instead of allocating fresh VRAM, which the kernel clears before the GPU may touch it (ms of
/// GPU time per resize). A block is only spare once every frame that used its image has finished.
#[derive(Debug, Default)]
struct MemoryPool {
    blocks: Vec<(vk::DeviceMemory, u64, u32)>,
    spare: Vec<vk::DeviceMemory>,
}

/// Spare blocks kept for the next resize; older ones are freed.
const SPARE_BLOCKS: usize = 4;

const fn bloom_extent(e: [u32; 2], level: usize) -> [u32; 2] {
    [max1(e[0] >> (level + 1)), max1(e[1] >> (level + 1))]
}
const fn max1(v: u32) -> u32 {
    if v == 0 { 1 } else { v }
}

/// Offscreen Vulkan 1.1+ device selected through [`AdapterFilter`]. All resources are released on drop.
pub struct VulkanDevice {
    _entry: Option<ash::Entry>,
    instance: ash::Instance,
    device: Option<ash::Device>,
    queue: vk::Queue,
    mem: vk::PhysicalDeviceMemoryProperties,
    has_memory_budget: bool,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    slots: [Slot; FRAMES_IN_FLIGHT],
    frames: u64,
    ages: PresentAges,
    /// Newest finished frame; images a frame in flight may still use, with the frame that last could;
    /// whether the target was just created (the next frame clears it first).
    done: u64,
    graveyard: Vec<(u64, VulkanImage)>,
    /// Superseded staging / device-ring / records buffers kept alive until their last submitted frame completes.
    retired_buffers: Vec<(u64, VulkanBuffer)>,
    /// Queued `(old_records, new_records, used_bytes)` copies encoded into the next submitted frame command buffer.
    pending_record_grows: Vec<(VulkanBuffer, VulkanBuffer, u64)>,
    fresh_target: bool,
    recycled: MemoryPool,
    staging: VulkanStaging,
    staging_memory: vk::DeviceMemory,
    staged_ring: StagingUse,
    atlas_slot_bytes: usize,
    /// `DEVICE_LOCAL` SSBO mirror of the 3-slot staging ring (bindings 0 & 1) and persistent record arena (binding 6).
    device_ring: VulkanBuffer,
    records_buf: VulkanBuffer,
    records_used: usize,
    atlases: Vec<(AtlasTextureDesc, VulkanImage)>,
    target: Option<([u32; 2], VulkanImage)>,
    /// The target image's own size: at least the viewport `target` names, so a resize within it keeps the pixels.
    target_cap: [u32; 2],
    /// The target a reallocation replaced, with its viewport: the next frame copies its picture into the new
    /// target (zgui's `composed_survives_configure`), then retires it.
    grown_from: Option<([u32; 2], VulkanImage)>,
    /// The target's format: `TARGET_FORMAT`, or an 8-bit sRGB format for direct frames ([`PresentConfig::direct`]);
    /// the quad pipelines for each `(format, spec)` built on demand; whether the last full frame cleared to an opaque
    /// colour; the frame before which the HDR target stays after HDR content was drawn; whether the last frame was direct.
    target_format: vk::Format,
    quad_pipes: Vec<(vk::Format, u32, vk::Pipeline)>,
    opaque: bool,
    last_clear_color: [f32; 4],
    hdr_until: u64,
    direct: bool,
    modules: [vk::ShaderModule; 6],
    layout: vk::PipelineLayout,
    pipeline_cache: vk::PipelineCache,
    pipeline_cache_path: Option<std::path::PathBuf>,
    pipeline_cache_loaded_bytes: usize,
    pipeline_cache_tracker: core::cell::Cell<morf_hal_core::cache::CacheSaveTracker>,
    stroke_pipes: Vec<(vk::Format, u32, vk::Pipeline)>,
    stroke_cov_pipe: vk::Pipeline,
    glyph_atlas: VulkanImage,
    glyph_bake_pipe: vk::Pipeline,
    glyph_bake: Option<(u32, u32, bool)>,
    frame_spec: u32,
    damage_tiles: [[u32; 4]; 16],
    damage_tiles_len: usize,
    adapter: AdapterInfo,
    sampler: vk::Sampler,
    set_layout: vk::DescriptorSetLayout,
    pool_desc: vk::DescriptorPool,
    dummies: [VulkanImage; 2],
    /// Cached Vulkan 1.1 `VkRenderPass` and `VkFramebuffer` objects.
    rp_cache: core::cell::RefCell<RenderPassCache>,
    /// Post set layout and pipeline layout; `[opaque, additive, src_over]` pipelines.
    post_set_layout: vk::DescriptorSetLayout,
    post_pipe_layout: vk::PipelineLayout,
    post_pipes: [vk::Pipeline; 3],
    post: PostChain,
    config: Option<PresentConfig>,
    /// Union-stroke scratch (created on first use, grown to the largest window).
    blur: ([u32; 2], VulkanImage),
    /// Per-slot pooled RGBA16F layer/effect targets and resettable post descriptor pools.
    fx_pools: [fx::FxPool; FRAMES_IN_FLIGHT],
    /// Custom effect shaders (`post.vert` + user SPIR-V) seen so far; this frame's pipelines by slot.
    effect_shaders: Vec<(u64, vk::ShaderModule, vk::Pipeline)>,
    frame_effect_pipes: Vec<vk::Pipeline>,
    /// Custom fill shader modules by shader id; graphics pipelines keyed by `(shader_id, format, BlendMode, uncovered_pass, clip)`.
    shader_modules: Vec<(u64, vk::ShaderModule)>,
    blended_pipes: Vec<(u64, vk::Format, crate::BlendMode, bool, bool, vk::Pipeline)>,
    frame_pipes: Vec<vk::Pipeline>,
    frame_blend_pipes: Vec<morf_hal_core::BlendEntry<vk::Pipeline>>,
    phys: vk::PhysicalDevice,
    family: u32,
    wsi: Option<ash::khr::surface::Instance>,
    xlib: Option<ash::khr::xlib_surface::Instance>,
    xcb: Option<ash::khr::xcb_surface::Instance>,
    wayland: Option<ash::khr::wayland_surface::Instance>,
    sc: Option<ash::khr::swapchain::Device>,
    swapchain: Option<Swapchain>,
    /// Atomic abort latch set by [`AcquiredImageGuard::drop`] whenever a post-acquire step errors
    /// or unwinds before `vkQueueSubmit` takes ownership of the acquire semaphore.
    acquire_aborted: Arc<AtomicBool>,
    /// Sticky device-loss latch set on fence timeout (`VK_TIMEOUT`) or `VK_ERROR_DEVICE_LOST`.
    device_loss: DeviceLossGate,
    /// Timestamp query pool, two per slot (null when the queue cannot time); ns per tick; valid-bit mask;
    /// `(frame, GPU ns)` of the newest finished frame.
    timer: (vk::QueryPool, f64, u64, Option<(u64, u64)>),
    /// Compute capability queried from typed `VkPhysicalDeviceLimits` + `vkGetPhysicalDeviceFormatProperties`.
    compute_cap: crate::ComputeCapability,
    /// Lazily initialized generic zero-readback GPU compute pipelines, buffers, and per-slot pools.
    compute: Option<compute::VulkanCompute>,
    /// Compute jobs queued to execute at the start of the next graphics command buffer (zero queue stall).
    pending_compute: Vec<compute::PendingCompute>,
    /// Hardware `scene3d` capability queried from physical-device limits and format properties.
    #[cfg(feature = "scene3d")]
    scene3d_cap: morf_hal_core::scene3d::Scene3dCapability,
    /// `VkPhysicalDeviceLimits::minUniformBufferOffsetAlignment` for aligned per-draw constant slices.
    #[cfg(feature = "scene3d")]
    scene3d_min_ubo_align: u64,
    /// Lazily initialized Vulkan 1.1 `scene3d` targets, mesh buffers, pipelines, and execution state.
    #[cfg(feature = "scene3d")]
    scene3d: Option<scene3d::VulkanScene3d>,
    /// Largest host-visible non-device-local memory heap reported by the physical device.
    shared_mem_bytes: u64,
    /// `VkPhysicalDeviceLimits::maxImageDimension2D` enforced before `vkCreateImage`.
    max_image_dimension2_d: u32,
    /// Optional fine-grained HAL watchdog stage hook.
    stage_hook: Option<Arc<dyn morf_hal_core::HalStageHook>>,
}

impl core::fmt::Debug for VulkanDevice {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VulkanDevice")
            .field("adapter", &self.adapter)
            .field("frames", &self.frames)
            .field("target_extent", &self.target_extent())
            .field("direct", &self.direct)
            .field("swapchain_mode", &self.swapchain_mode_name())
            .finish_non_exhaustive()
    }
}

fn format_vk_driver_version(vendor_id: u32, v: u32) -> String {
    if v == 0 {
        return String::new();
    }
    if vendor_id == 0x10DE {
        // NVIDIA official Vulkan driverVersion packing: 10.8.8.6
        format!(
            "{}.{}.{}.{}",
            (v >> 22) & 0x3ff,
            (v >> 14) & 0xff,
            (v >> 6) & 0xff,
            v & 0x3f
        )
    } else {
        // Standard Vulkan VK_API_VERSION major.minor.patch packing: 10.10.12
        format!("{}.{}.{}", (v >> 22) & 0x3ff, (v >> 12) & 0x3ff, v & 0xfff)
    }
}

/// Compiles a single Vulkan 1.1 `VkRenderPass`-backed graphics pipeline against `cache` (thread-safe when
/// `cache` was created with `flags == 0`, Vulkan 1.1 §10.6).
#[allow(clippy::too_many_arguments)]
fn create_graphics_pipeline_raw(
    device: &ash::Device,
    cache: vk::PipelineCache,
    modules: [vk::ShaderModule; 2],
    layout: vk::PipelineLayout,
    render_pass: vk::RenderPass,
    att: vk::PipelineColorBlendAttachmentState,
    spec_flags: u32,
) -> Result<vk::Pipeline, FfiError> {
    let mut entries = [vk::SpecializationMapEntry::default(); 3];
    let mut data = [0u8; 12];
    let mut count = 0usize;
    for bit in 0..3u32 {
        if (spec_flags & (1 << bit)) != 0 {
            entries[count] = vk::SpecializationMapEntry {
                constant_id: bit,
                offset: (count * 4) as u32,
                size: 4,
            };
            data[count * 4..count * 4 + 4].copy_from_slice(&1u32.to_ne_bytes());
            count += 1;
        }
    }
    let spec = vk::SpecializationInfo::default()
        .map_entries(&entries[..count])
        .data(&data[..count * 4]);
    let mut frag_stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::FRAGMENT)
        .module(modules[1])
        .name(c"main");
    if count > 0 {
        frag_stage = frag_stage.specialization_info(&spec);
    }
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(modules[0])
            .name(c"main"),
        frag_stage,
    ];
    let vi = vk::PipelineVertexInputStateCreateInfo::default();
    let ia = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let vp = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rs = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
    let ms = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let atts = [att];
    let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&atts);
    let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let ds = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
    let gci = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vi)
        .input_assembly_state(&ia)
        .viewport_state(&vp)
        .rasterization_state(&rs)
        .multisample_state(&ms)
        .color_blend_state(&cb)
        .dynamic_state(&ds)
        .layout(layout)
        .render_pass(render_pass)
        .subpass(0);
    // SAFETY: every referenced state struct lives on this stack frame for the call; `render_pass` is live on `device`.
    let pipes = match unsafe { device.create_graphics_pipelines(cache, &[gci], None) } {
        Ok(p) => p,
        Err((partial, res)) => {
            for p in partial {
                if !p.is_null() {
                    // SAFETY: partial pipeline created on `device`, never exposed.
                    unsafe { device.destroy_pipeline(p, None) };
                }
            }
            return Err(vk_err("vkCreateGraphicsPipelines", res));
        }
    };
    Ok(pipes[0])
}

/// Lightweight Vulkan hardware adapter fingerprint probe using a temporary `VkInstance` and
/// `vkGetPhysicalDeviceProperties` (no logical device, queues, or VRAM allocations).
#[must_use]
pub fn probe_driver_fingerprint() -> AdapterProbeInfo {
    // SAFETY: dynamically loads `libvulkan.so.1` via `libloading`; zero link-time `DT_NEEDED`.
    let Ok(entry) = (unsafe { ash::Entry::load() }) else {
        return AdapterProbeInfo::no_hardware("vulkan");
    };
    let app = vk::ApplicationInfo::default()
        .application_name(c"MORF")
        .application_version(1)
        .engine_name(c"MORF")
        .engine_version(1)
        .api_version(vk::API_VERSION_1_1);
    let ici = vk::InstanceCreateInfo::default().application_info(&app);
    // SAFETY: `app` outlives `create_instance`; instance is destroyed before returning.
    let Ok(instance) = (unsafe { entry.create_instance(&ici, None) }) else {
        return AdapterProbeInfo::no_hardware("vulkan");
    };
    // SAFETY: `instance` is live.
    let pds = unsafe { instance.enumerate_physical_devices() }.unwrap_or_default();
    let mut infos = Vec::with_capacity(pds.len());
    for pd in pds {
        // SAFETY: `pd` belongs to `instance`.
        let (props, mem) = unsafe {
            (
                instance.get_physical_device_properties(pd),
                instance.get_physical_device_memory_properties(pd),
            )
        };
        if props.api_version < vk::API_VERSION_1_1 {
            continue;
        }
        let name = props
            .device_name_as_c_str()
            .map_or_else(|_| String::new(), |c| c.to_string_lossy().into_owned());
        let heaps = mem
            .memory_heaps
            .get(..mem.memory_heap_count as usize)
            .unwrap_or(&[]);
        let device_type = match props.device_type {
            vk::PhysicalDeviceType::INTEGRATED_GPU => DeviceType::IntegratedGpu,
            vk::PhysicalDeviceType::DISCRETE_GPU => DeviceType::DiscreteGpu,
            vk::PhysicalDeviceType::VIRTUAL_GPU => DeviceType::VirtualGpu,
            vk::PhysicalDeviceType::CPU => DeviceType::Cpu,
            _ => DeviceType::Other,
        };
        let (vram_bytes, _) = adapter_memory_bytes(device_type, heaps);
        infos.push(AdapterInfo {
            name,
            vendor_id: props.vendor_id,
            device_id: props.device_id,
            device_type,
            driver_name: format_vk_driver_version(props.vendor_id, props.driver_version),
            vram_bytes,
        });
    }
    // SAFETY: no logical devices or surfaces were created on `instance`.
    unsafe { instance.destroy_instance(None) };
    let filter = AdapterFilter::default();
    let allow_sw =
        std::env::var_os("MORF_ALLOW_SOFTWARE_GPU").is_some_and(|v| !v.is_empty() && v != "0");
    let chosen = match filter.select_hardware(&infos) {
        HardwareSelection::Hardware(a) => Some(a),
        HardwareSelection::FallbackToCpu {
            reason: crate::FallbackReason::OnlySoftwareAdapters,
            ..
        } if allow_sw => infos.first(),
        HardwareSelection::FallbackToCpu { .. } => None,
    };
    let Some(a) = chosen else {
        return AdapterProbeInfo::no_hardware("vulkan");
    };
    let driver_version = if a.driver_name.is_empty() {
        a.name.clone()
    } else {
        format!("{} ({})", a.driver_name, a.name)
    };
    AdapterProbeInfo {
        backend: "vulkan",
        has_hw_adapter: true,
        fingerprint: DriverFingerprint {
            backend: String::from("vulkan"),
            vendor_id: a.vendor_id,
            device_id: a.device_id,
            driver_version,
        },
    }
}

impl VulkanDevice {
    /// Loads Vulkan dynamically via `ash::Entry::load()`, picks the adapter `filter` selects among
    /// Vulkan 1.1+ devices, and builds the queue, command buffer, fence, and pipelines. WSI extensions
    /// are enabled when offered. Errors (and partial resources) are torn down.
    pub fn new(filter: &AdapterFilter) -> Result<Self, FfiError> {
        // SAFETY: dynamically loads `libvulkan.so.1` via `libloading`; zero link-time `DT_NEEDED`.
        // `_entry` is dropped last in `VulkanDevice` after `destroy_instance`.
        let entry = unsafe { ash::Entry::load() }
            .map_err(|_| FfiError::NoHardwareAdapter(crate::FallbackReason::NoAdaptersFound))?;
        // SAFETY: global-level loader query with no layer filter.
        let offered =
            unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
        let has_surface = has_extension(&offered, ash::khr::surface::NAME);
        let has_xlib = has_surface && has_extension(&offered, ash::khr::xlib_surface::NAME);
        let has_xcb = has_surface && has_extension(&offered, ash::khr::xcb_surface::NAME);
        let has_wayland = has_surface && has_extension(&offered, ash::khr::wayland_surface::NAME);
        let mut enabled_exts: Vec<*const c_char> = Vec::with_capacity(4);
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
        let app = vk::ApplicationInfo::default()
            .application_name(c"MORF")
            .application_version(1)
            .engine_name(c"MORF")
            .engine_version(1)
            .api_version(vk::API_VERSION_1_1);
        let ici = vk::InstanceCreateInfo::default()
            .application_info(&app)
            .enabled_extension_names(&enabled_exts);
        // SAFETY: `app` and `enabled_exts` outlive `create_instance`; `entry` lives inside `VulkanDevice`.
        let instance = match unsafe { entry.create_instance(&ici, None) } {
            Ok(inst) => inst,
            Err(r) => return Err(classify_vk_create_instance_error(r)),
        };
        let wsi = has_surface.then(|| ash::khr::surface::Instance::new(&entry, &instance));
        let xlib = has_xlib.then(|| ash::khr::xlib_surface::Instance::new(&entry, &instance));
        let xcb = has_xcb.then(|| ash::khr::xcb_surface::Instance::new(&entry, &instance));
        let wayland =
            has_wayland.then(|| ash::khr::wayland_surface::Instance::new(&entry, &instance));
        let mut dev = Self {
            _entry: Some(entry),
            instance,
            device: None,
            queue: vk::Queue::null(),
            mem: vk::PhysicalDeviceMemoryProperties::default(),
            has_memory_budget: false,
            pool: vk::CommandPool::null(),
            cmd: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
            slots: [Slot::default(); FRAMES_IN_FLIGHT],
            frames: 0,
            ages: PresentAges::default(),
            done: 0,
            graveyard: Vec::new(),
            retired_buffers: Vec::new(),
            pending_record_grows: Vec::new(),
            fresh_target: false,
            recycled: MemoryPool::default(),
            staging: VulkanStaging {
                buffer: vk::Buffer::null(),
                ptr: null_mut(),
                ring_capacity: 0,
                atlas_offset: 0,
                capacity: 0,
            },
            staging_memory: vk::DeviceMemory::null(),
            staged_ring: StagingUse::None,
            atlas_slot_bytes: ATLAS_STAGING_BYTES,
            device_ring: VulkanBuffer::default(),
            records_buf: VulkanBuffer::default(),
            records_used: 0,
            atlases: Vec::new(),
            target: None,
            target_cap: [0; 2],
            grown_from: None,
            target_format: TARGET_FORMAT,
            quad_pipes: Vec::new(),
            opaque: false,
            last_clear_color: [0.0, 0.0, 0.0, 1.0],
            hdr_until: 0,
            direct: false,
            modules: [vk::ShaderModule::null(); 6],
            layout: vk::PipelineLayout::null(),
            pipeline_cache: vk::PipelineCache::null(),
            pipeline_cache_path: None,
            pipeline_cache_loaded_bytes: 0,
            pipeline_cache_tracker: core::cell::Cell::new(
                morf_hal_core::cache::CacheSaveTracker::new(),
            ),
            stroke_pipes: Vec::new(),
            stroke_cov_pipe: vk::Pipeline::null(),
            glyph_atlas: VulkanImage::default(),
            glyph_bake_pipe: vk::Pipeline::null(),
            glyph_bake: None,
            frame_spec: 0,
            damage_tiles: [[0; 4]; 16],
            damage_tiles_len: 0,
            adapter: AdapterInfo {
                name: String::new(),
                vendor_id: 0,
                device_id: 0,
                device_type: DeviceType::Other,
                driver_name: String::new(),
                vram_bytes: 0,
            },
            sampler: vk::Sampler::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            pool_desc: vk::DescriptorPool::null(),
            dummies: [VulkanImage::default(); 2],
            rp_cache: core::cell::RefCell::new(RenderPassCache::default()),
            post_set_layout: vk::DescriptorSetLayout::null(),
            post_pipe_layout: vk::PipelineLayout::null(),
            post_pipes: [vk::Pipeline::null(); 3],
            post: PostChain::default(),
            config: None,
            blur: ([0; 2], VulkanImage::default()),
            fx_pools: core::array::from_fn(|_| fx::FxPool::default()),
            effect_shaders: Vec::new(),
            frame_effect_pipes: Vec::new(),
            shader_modules: Vec::new(),
            blended_pipes: Vec::new(),
            frame_blend_pipes: Vec::new(),
            frame_pipes: Vec::new(),
            phys: vk::PhysicalDevice::null(),
            family: 0,
            wsi,
            xlib,
            xcb,
            wayland,
            sc: None,
            swapchain: None,
            acquire_aborted: Arc::new(AtomicBool::new(false)),
            device_loss: DeviceLossGate::default(),
            timer: (vk::QueryPool::null(), 0.0, 0, None),
            compute_cap: crate::ComputeCapability::unsupported(),
            compute: None,
            pending_compute: Vec::new(),
            #[cfg(feature = "scene3d")]
            scene3d_cap: morf_hal_core::scene3d::Scene3dCapability::unsupported(),
            #[cfg(feature = "scene3d")]
            scene3d_min_ubo_align: 256,
            #[cfg(feature = "scene3d")]
            scene3d: None,
            shared_mem_bytes: 0,
            max_image_dimension2_d: 4096,
            stage_hook: None,
        };

        // SAFETY: live instance created above.
        let phys = vk_res("vkEnumeratePhysicalDevices", unsafe {
            dev.instance.enumerate_physical_devices()
        })?;
        let (mut infos, mut metas, mut rejected) = (Vec::new(), Vec::new(), Vec::new());
        for pd in phys {
            // SAFETY: `pd` came from `enumerate_physical_devices` on `dev.instance`.
            let (props, mem) = unsafe {
                (
                    dev.instance.get_physical_device_properties(pd),
                    dev.instance.get_physical_device_memory_properties(pd),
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
        // A headless compute GPU can outrank the GPU that drives the display, so only adapters with a
        // graphics queue that can present to the window stay in the running.
        let target = match (filter.present_to, dev.wsi.as_ref()) {
            (Some(surface), Some(wsi)) => Some((
                wsi,
                dev.create_vk_surface(VulkanSurfaceSource::Native(surface))?,
            )),
            _ => None,
        };
        let family_of = |pd: vk::PhysicalDevice| {
            // SAFETY: `pd` is a valid physical device on `dev.instance`.
            let props = unsafe { dev.instance.get_physical_device_queue_family_properties(pd) };
            let mut saw_graphics = false;
            for (i, f) in (0u32..).zip(&props) {
                if !f.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                    continue;
                }
                saw_graphics = true;
                let presents = target.as_ref().is_none_or(|(wsi, surface)| {
                    // SAFETY: live physical device, in-range family index and live surface.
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
        let allow_sw =
            std::env::var_os("MORF_ALLOW_SOFTWARE_GPU").is_some_and(|v| !v.is_empty() && v != "0");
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
        (
            dev.mem,
            dev.adapter,
            dev.phys,
            dev.pipeline_cache_path,
            dev.shared_mem_bytes,
        ) = (mem, adapter, pd, cache_path, shared_bytes);

        dev.family = family;
        // SAFETY: `pd` is a valid physical device handle.
        let rgba8_fmt = unsafe {
            dev.instance
                .get_physical_device_format_properties(pd, vk_format(AtlasFormat::Rgba8Unorm))
        };
        dev.max_image_dimension2_d = chosen_props.limits.max_image_dimension2_d;
        dev.compute_cap = compute::query_compute_capability(
            &chosen_props.limits,
            qflags,
            rgba8_fmt.optimal_tiling_features,
        );
        #[cfg(feature = "scene3d")]
        {
            // SAFETY: `pd` is a valid physical device handle on `dev.instance`.
            let (rgba16f_fmt, d32f_fmt) = unsafe {
                (
                    dev.instance
                        .get_physical_device_format_properties(pd, vk::Format::R16G16B16A16_SFLOAT),
                    dev.instance
                        .get_physical_device_format_properties(pd, vk::Format::D32_SFLOAT),
                )
            };
            dev.scene3d_cap = scene3d::query_scene3d_capability(
                &chosen_props.limits,
                rgba8_fmt.optimal_tiling_features,
                rgba16f_fmt.optimal_tiling_features,
                d32f_fmt.optimal_tiling_features,
            );
            dev.scene3d_min_ubo_align = chosen_props.limits.min_uniform_buffer_offset_alignment;
        }
        // SAFETY: valid physical device handle.
        let dev_exts =
            unsafe { dev.instance.enumerate_device_extension_properties(pd) }.unwrap_or_default();
        let swap_ext = dev.wsi.is_some() && has_extension(&dev_exts, ash::khr::swapchain::NAME);
        dev.has_memory_budget = has_extension(&dev_exts, ash::ext::memory_budget::NAME);
        let prios = [1.0f32];
        let qcis = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(dev.family)
            .queue_priorities(&prios)];
        let swap_ext_names = [ash::khr::swapchain::NAME.as_ptr()];
        let dci = vk::DeviceCreateInfo::default()
            .queue_create_infos(&qcis)
            .enabled_extension_names(if swap_ext { &swap_ext_names } else { &[] });
        // SAFETY: create-info chain lives on the stack for the call; `pd` belongs to `dev.instance`.
        let device = vk_res("vkCreateDevice", unsafe {
            dev.instance.create_device(pd, &dci, None)
        })?;
        if swap_ext {
            dev.sc = Some(ash::khr::swapchain::Device::new(&dev.instance, &device));
        }
        dev.device = Some(device.clone());
        // SAFETY: queue 0 of `dev.family` was requested at device creation.
        dev.queue = unsafe { device.get_device_queue(dev.family, 0) };
        let pci = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(dev.family);
        // SAFETY: stack create-info on live `device`.
        dev.pool = vk_res("vkCreateCommandPool", unsafe {
            device.create_command_pool(&pci, None)
        })?;
        let cai = vk::CommandBufferAllocateInfo::default()
            .command_pool(dev.pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count((1 + FRAMES_IN_FLIGHT) as u32);
        // SAFETY: allocating primary command buffers from live `dev.pool`.
        let cmds = vk_res("vkAllocateCommandBuffers", unsafe {
            device.allocate_command_buffers(&cai)
        })?;
        dev.cmd = cmds[0];
        for (slot, &cmd) in dev.slots.iter_mut().zip(&cmds[1..]) {
            slot.cmd = cmd;
        }
        let fci = vk::FenceCreateInfo::default();
        for fence in [&mut dev.fence]
            .into_iter()
            .chain(dev.slots.iter_mut().map(|s| &mut s.fence))
        {
            // SAFETY: unsignalled fence create-info on live `device`.
            *fence = vk_res("vkCreateFence", unsafe { device.create_fence(&fci, None) })?;
        }
        dev.create_pipelines(&device)?;
        if bits > 0 && period > 0.0 {
            let qci = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(2 * FRAMES_IN_FLIGHT as u32);
            // SAFETY: stack create-info (two timestamp queries per slot) on live `device`.
            let pool = vk_res("vkCreateQueryPool", unsafe {
                device.create_query_pool(&qci, None)
            })?;
            dev.timer = (
                pool,
                f64::from(period),
                if bits >= 64 {
                    u64::MAX
                } else {
                    (1 << bits) - 1
                },
                None,
            );
        }
        // 1x1 zero stand-ins bound while GLYPH_CURVES / COLOR_RAMP (or the bloom) are absent; R16F GPU glyph atlas.
        // Batch all three layout transitions and clears into a single queue submit at startup.
        let gside = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
        dev.dummies[0] = dev.create_image(
            &device,
            1,
            1,
            vk_format(AtlasFormat::Rgba32Float),
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
        )?;
        dev.dummies[1] = dev.create_image(
            &device,
            1,
            1,
            TARGET_FORMAT,
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
        )?;
        dev.glyph_atlas = dev.create_image(
            &device,
            gside,
            gside,
            GLYPH_ATLAS_FORMAT,
            vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::COLOR_ATTACHMENT,
        )?;
        let init_imgs = [
            dev.dummies[0].image,
            dev.dummies[1].image,
            dev.glyph_atlas.image,
        ];
        let zero_clear = vk::ClearColorValue { float32: [0.0; 4] };
        dev.submit([vk::Semaphore::null(); 2], |_, d, cmd| {
            for img in init_imgs {
                image_barrier(
                    d,
                    cmd,
                    img,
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
                // SAFETY: recording buffer; image in TRANSFER_DST layout; stack colour and range.
                unsafe {
                    d.cmd_clear_color_image(
                        cmd,
                        img,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &zero_clear,
                        &[COLOR_RANGE],
                    );
                }
                image_barrier(
                    d,
                    cmd,
                    img,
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
                        vk::PipelineStageFlags::FRAGMENT_SHADER,
                    ],
                );
            }
            Ok(())
        })?;
        Ok(dev)
    }

    pub(super) fn dev(&self) -> Result<&ash::Device, FfiError> {
        self.device
            .as_ref()
            .ok_or(FfiError::Backend("Vulkan device not initialised"))
    }

    #[must_use]
    pub const fn adapter(&self) -> &AdapterInfo {
        &self.adapter
    }
    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter.name
    }
    #[must_use]
    pub fn adapter_driver_version(&self) -> &str {
        &self.adapter.driver_name
    }
    #[must_use]
    pub fn adapter_memory_mb(&self) -> (u64, u64) {
        (
            self.adapter.vram_bytes / (1024 * 1024),
            self.shared_mem_bytes / (1024 * 1024),
        )
    }
    #[must_use]
    pub fn local_budget_remaining(&self) -> Option<u64> {
        if !self.has_memory_budget {
            return None;
        }
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
        // SAFETY: the selected physical device belongs to this Vulkan 1.1 instance
        // and advertises EXT_memory_budget. Both output structs live through the call.
        unsafe {
            self.instance
                .get_physical_device_memory_properties2(self.phys, &mut props);
        }
        let heaps = self
            .mem
            .memory_heaps
            .get(..self.mem.memory_heap_count as usize)?;
        adapter_heap_headroom(self.adapter.device_type, heaps, &budget)
    }
    #[must_use]
    pub fn adapter_pci_ids(&self) -> (u32, u32) {
        (self.adapter.vendor_id, self.adapter.device_id)
    }
    #[must_use]
    pub fn swapchain_mode_name(&self) -> &'static str {
        match self.swapchain.as_ref() {
            Some(s) if !s.handle.is_null() => match s.present_mode {
                vk::PresentModeKHR::IMMEDIATE => "Vulkan/Immediate",
                vk::PresentModeKHR::MAILBOX => "Vulkan/Mailbox",
                vk::PresentModeKHR::FIFO => "Vulkan/Fifo",
                vk::PresentModeKHR::FIFO_RELAXED => "Vulkan/FifoRelaxed",
                _ => "Vulkan/Swapchain",
            },
            Some(_) => "Vulkan/Minimized",
            None => "Vulkan/Offscreen",
        }
    }
    #[must_use]
    pub fn tier_label(&self) -> &'static str {
        match self.adapter.device_type {
            DeviceType::DiscreteGpu => "Vulkan Discrete GPU",
            DeviceType::IntegratedGpu => "Vulkan Integrated GPU",
            DeviceType::VirtualGpu => "Vulkan Virtual GPU",
            DeviceType::Cpu => "Vulkan Software GPU",
            _ => "Vulkan Hardware GPU",
        }
    }
    #[must_use]
    pub fn target_extent(&self) -> Option<[u32; 2]> {
        self.target.map(|(e, _)| e)
    }
    /// GPU time (first command to last) of the newest [`Self::execute`] frame the device has finished, from
    /// timestamp queries; `None` when the queue has no timestamps. [`Self::finish`] makes it the last frame.
    #[must_use]
    pub fn last_gpu_ns(&self) -> Option<u64> {
        self.timer.3.map(|(_, ns)| ns)
    }
    /// Returns `true` once this logical device has observed a fence timeout or `VK_ERROR_DEVICE_LOST`.
    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_loss.is_lost()
    }

    /// Waits until every frame in flight has finished.
    pub fn finish(&mut self) -> Result<(), FfiError> {
        (0..FRAMES_IN_FLIGHT).try_for_each(|k| self.wait_slot(k))
    }

    fn fence_timeout_ns(&self) -> u64 {
        fence_timeout_for_device_type(self.adapter.device_type)
    }

    /// How long the next acquire may wait. Once an image was missed, later frames only ask.
    /// Always bounded to `<= ACQUIRE_TIMEOUT_NS` (100 ms) even on CPU/software Vulkan adapters.
    fn acquire_timeout_ns(&self) -> u64 {
        let missed = self.swapchain.as_ref().map_or(0, |s| s.missed);
        acquire_timeout_for_missed(missed)
    }

    fn wait_device_idle_bounded(&mut self, d: &ash::Device) -> Result<(), FfiError> {
        let gate = self.device_loss.clone();
        gate.wait_idle_bounded(
            || self.finish(),
            || {
                // SAFETY: live device; `finish()` already drained every submitted frame fence.
                unsafe { d.device_wait_idle() }
            },
        )
    }

    fn wait_device_idle_for_teardown(&mut self, d: &ash::Device) -> TeardownIdleState {
        let gate = self.device_loss.clone();
        gate.wait_idle_for_teardown(
            || self.finish(),
            || {
                // SAFETY: live device; `finish()` already drained every submitted frame fence.
                unsafe { d.device_wait_idle() }
            },
        )
    }

    /// Waits for frame slot `k` (if it was submitted), resets its fence, and reads its timestamps.
    fn wait_slot(&mut self, k: usize) -> Result<(), FfiError> {
        if self.device_loss.is_lost() {
            return Err(vk_err("vkWaitForFences", vk::Result::ERROR_DEVICE_LOST));
        }
        let d = self.dev()?.clone();
        let Some(&Slot { fence, frame, .. }) = self.slots.get(k) else {
            return Ok(());
        };
        if frame == 0 {
            return Ok(());
        }
        let timeout = self.fence_timeout_ns();
        let hook = self.stage_hook.clone();
        // SAFETY: the slot's fence was submitted with its frame.
        let waited = morf_hal_core::with_hal_stage(
            hook.as_deref(),
            morf_hal_core::HalWatchdogStage::FenceWait,
            || unsafe { d.wait_for_fences(&[fence], true, timeout) },
        );
        self.device_loss.check_fence_wait(waited)?;
        // SAFETY: the fence is signalled and no longer in use.
        let reset = unsafe { d.reset_fences(&[fence]) };
        self.device_loss.check_vk_result("vkResetFences", reset)?;
        self.slots[k].frame = 0;
        self.slots[k].staging_use = StagingUse::None;
        // One queue: frames finish in submission order, so every frame up to `frame` is done.
        self.done = self.done.max(frame);
        while let Some(i) = self
            .graveyard
            .iter()
            .position(|&(last, _)| last <= self.done)
        {
            let (_, img) = self.graveyard.swap_remove(i);
            self.release(&d, img);
        }
        while let Some(i) = self
            .retired_buffers
            .iter()
            .position(|&(last, _)| last <= self.done)
        {
            let (_, buf) = self.retired_buffers.swap_remove(i);
            self.destroy_buffer(&d, buf);
        }
        let (pool, period, mask, last) = self.timer;
        let mut ticks = [0u64; 2];
        // SAFETY: the finished submit wrote the slot's two queries; `ticks` holds two 64-bit results.
        let ok = !pool.is_null()
            && unsafe {
                d.get_query_pool_results(
                    pool,
                    2 * k as u32,
                    &mut ticks,
                    vk::QueryResultFlags::TYPE_64,
                )
            }
            .is_ok();
        let span = (ticks[1] & mask).wrapping_sub(ticks[0] & mask) & mask;
        if ok && last.is_none_or(|(n, _)| n < frame) {
            self.timer.3 = Some((frame, (span as f64 * period).round() as u64));
        }
        Ok(())
    }

    /// Registered atlas images (for descriptor binding by the caller).
    #[must_use]
    pub fn atlases(&self) -> &[(AtlasTextureDesc, VulkanImage)] {
        &self.atlases
    }
    /// Whether `VK_KHR_surface` + `VK_KHR_swapchain` are enabled (surfaces can be attached).
    #[must_use]
    pub const fn supports_presentation(&self) -> bool {
        self.wsi.is_some() && self.sc.is_some()
    }
    /// Whether `VK_KHR_xcb_surface` + `VK_KHR_swapchain` are enabled.
    #[must_use]
    pub const fn supports_xcb_surface(&self) -> bool {
        self.wsi.is_some() && self.sc.is_some() && self.xcb.is_some()
    }
    /// Number of cached Vulkan 1.1 `VkRenderPass` handles on this device.
    #[must_use]
    pub fn cached_render_pass_count(&self) -> usize {
        self.rp_cache.borrow().pass_count()
    }
    /// Number of cached Vulkan 1.1 `VkFramebuffer` handles on this device.
    #[must_use]
    pub fn cached_framebuffer_count(&self) -> usize {
        self.rp_cache.borrow().framebuffer_count()
    }
    /// Queues a GPU glyph-atlas bake pass `(first_prim, count, clear_atlas)` for the next [`Self::execute`].
    pub fn set_glyph_bake(&mut self, bake: Option<(u32, u32, bool)>) {
        self.glyph_bake = bake;
    }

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
    pub fn set_present_config(&mut self, config: Option<PresentConfig>) {
        if self.config != config {
            self.ages.invalidate();
        }
        self.config = config;
    }

    fn builtin_spv(idx: usize) -> Result<&'static [u32], FfiError> {
        static BUILTIN_SPV: [std::sync::OnceLock<Result<Vec<u32>, FfiError>>; 6] =
            [const { std::sync::OnceLock::new() }; 6];
        BUILTIN_SPV[idx]
            .get_or_init(|| assemble_spirv(SPIRV_SHADERS[idx].1))
            .as_deref()
            .map_err(Clone::clone)
    }

    /// Lazily assembles (once per process) and creates the built-in `VkShaderModule` for `SPIRV_SHADERS[idx]`.
    fn builtin_module(&mut self, idx: usize) -> Result<vk::ShaderModule, FfiError> {
        if !self.modules[idx].is_null() {
            return Ok(self.modules[idx]);
        }
        let spv = Self::builtin_spv(idx)?;
        let d = self.dev()?;
        let ci = vk::ShaderModuleCreateInfo::default().code(spv);
        // SAFETY: `spv` is a static word-aligned SPIR-V module that outlives the call.
        let module = vk_res("vkCreateShaderModule", unsafe {
            d.create_shader_module(&ci, None)
        })?;
        self.modules[idx] = module;
        Ok(module)
    }

    /// Creates descriptor layouts, descriptor sets, pipeline layouts, and loads the on-disk `VkPipelineCache`.
    /// Built-in shader modules and graphics pipelines are compiled lazily on first use (ported from zgui's
    /// `Pipelines::new`, `crates/zgui-render-wgpu/src/pipeline/mod.rs:24-27`), so cold first-open only pays
    /// for the exact `(format, spec)` pipelines the first frame actually binds.
    fn create_pipelines(&mut self, d: &ash::Device) -> Result<(), FfiError> {
        let sci = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);
        // SAFETY: stack create-info (linear, clamp-to-edge, single mip) on live `d`.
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

        const F: u32 = FRAMES_IN_FLIGHT as u32;
        let sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count((3 * 2 + 7) * F),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count((6 * 2 + 3 * 7) * F),
        ];
        let pci = vk::DescriptorPoolCreateInfo::default()
            .max_sets(9 * F)
            .pool_sizes(&sizes);
        // SAFETY: `sizes` outlives the call on live `d`.
        self.pool_desc = vk_res("vkCreateDescriptorPool", unsafe {
            d.create_descriptor_pool(&pci, None)
        })?;

        let quad_layouts = [self.set_layout; 2 * FRAMES_IN_FLIGHT];
        let post_layouts = [self.post_set_layout; 7 * FRAMES_IN_FLIGHT];
        let quad_ai = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.pool_desc)
            .set_layouts(&quad_layouts);
        // SAFETY: the pool is sized for these exact sets.
        let quad_sets = vk_res("vkAllocateDescriptorSets", unsafe {
            d.allocate_descriptor_sets(&quad_ai)
        })?;
        let post_ai = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.pool_desc)
            .set_layouts(&post_layouts);
        // SAFETY: the pool is sized for these exact sets.
        let post_sets = vk_res("vkAllocateDescriptorSets", unsafe {
            d.allocate_descriptor_sets(&post_ai)
        })?;
        for ((slot, &[set, coverage_set]), post_chunk) in self
            .slots
            .iter_mut()
            .zip(quad_sets.as_chunks::<2>().0)
            .zip(post_sets.as_chunks::<7>().0)
        {
            (slot.set, slot.coverage_set, slot.post) = (set, coverage_set, *post_chunk);
        }

        let quad_set_layouts = [self.set_layout];
        let quad_push = [vk::PushConstantRange::default()
            .stage_flags(PUSH_STAGES)
            .offset(0)
            .size(32)]; // Strokes append layer origin and clamped window origin (8 u32 words).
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
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .filter(|b| b.len() <= (64 << 20))
            .unwrap_or_default();
        let create_cache = |data: &[u8]| {
            let mut pcci = vk::PipelineCacheCreateInfo::default();
            if !data.is_empty() {
                pcci = pcci.initial_data(data);
            }
            // SAFETY: stack create-info; `data` outlives the call and the driver validates its own header/UUID.
            unsafe { d.create_pipeline_cache(&pcci, None) }
        };
        let (cache, loaded_bytes) = if initial.is_empty() {
            (vk_res("vkCreatePipelineCache", create_cache(&[]))?, 0)
        } else {
            match create_cache(&initial) {
                Ok(c) => (c, initial.len()),
                Err(_) => {
                    // Corrupt or driver-rejected initial cache blob: fall back cleanly to an empty cache.
                    (vk_res("vkCreatePipelineCache", create_cache(&[]))?, 0)
                }
            }
        };
        self.pipeline_cache = cache;
        self.pipeline_cache_loaded_bytes = loaded_bytes;
        Ok(())
    }

    /// Number of graphics pipelines compiled on this device so far.
    #[must_use]
    pub fn compiled_pipeline_count(&self) -> usize {
        self.quad_pipes.len()
            + self.stroke_pipes.len()
            + usize::from(!self.stroke_cov_pipe.is_null())
            + self.post_pipes.iter().filter(|p| !p.is_null()).count()
            + usize::from(!self.glyph_bake_pipe.is_null())
            + self.post.present_pipes.len()
            + self.blended_pipes.len()
            + self.effect_shaders.len()
    }

    /// Bytes loaded from the on-disk `VkPipelineCache` at device startup (`0` on a cold cache).
    #[inline]
    #[must_use]
    pub const fn pipeline_cache_loaded_bytes(&self) -> usize {
        self.pipeline_cache_loaded_bytes
    }

    /// Current serialized size (bytes) of the live `VkPipelineCache`.
    #[must_use]
    pub fn pipeline_cache_bytes(&self) -> usize {
        if self.pipeline_cache.is_null() {
            return 0;
        }
        let Ok(d) = self.dev() else {
            return 0;
        };
        // SAFETY: live device & pipeline cache.
        unsafe { d.get_pipeline_cache_data(self.pipeline_cache) }.map_or(0, |v| v.len())
    }

    /// Pre-compiles custom fragment shaders into the `VkPipelineCache` and persists it to disk so the
    /// first frame using those shaders does not stall on PSO compilation.
    pub fn warm_shaders(&mut self, shaders: &[(u64, &[u32])]) -> Result<(), FfiError> {
        for &(id, words) in shaders {
            self.blend_pipe(
                Some((id, words)),
                TARGET_FORMAT,
                crate::BlendMode::SrcOver,
                false,
                false,
                false,
            )?;
        }
        if let Ok(d) = self.dev() {
            let d = d.clone();
            self.save_pipeline_cache(&d, false);
        }
        Ok(())
    }

    pub(super) fn mark_pipeline_cache_dirty(&self) {
        let mut tracker = self.pipeline_cache_tracker.get();
        tracker.mark_dirty();
        self.pipeline_cache_tracker.set(tracker);
    }

    fn save_pipeline_cache(&self, d: &ash::Device, force: bool) {
        if self.pipeline_cache.is_null() {
            return;
        }
        let mut tracker = self.pipeline_cache_tracker.get();
        let pending_gen = if force {
            tracker.pending_generation_force()
        } else {
            tracker.pending_generation()
        };
        let Some(generation) = pending_gen else {
            return;
        };
        let Some(path) = self.pipeline_cache_path.as_ref() else {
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
        self.pipeline_cache_tracker.set(tracker);
    }

    /// Custom effect pipelines (`post.vert` + user effect SPIR-V, `post_pipe_layout`, opaque), cached by shader id.
    fn effect_pipes(
        &mut self,
        shaders: &[GpuShader<'_>],
        out: &mut Vec<vk::Pipeline>,
    ) -> Result<(), FfiError> {
        out.clear();
        for sh in shaders {
            let (id, words) = (sh.id, sh.spirv);
            if let Some(&(_, _, pipe)) = self.effect_shaders.iter().find(|s| s.0 == id) {
                out.push(pipe);
                continue;
            }
            let d = self.dev()?.clone();
            let ci = vk::ShaderModuleCreateInfo::default().code(words);
            let bad = |_| FfiError::Backend("custom effect shader rejected by the driver");
            // SAFETY: `words` is a word-aligned SPIR-V module that outlives the call.
            let module = vk_res("vkCreateShaderModule", unsafe {
                d.create_shader_module(&ci, None)
            })
            .map_err(bad)?;
            let post_vert = self.builtin_module(2)?;
            let pipe = match self.graphics_pipeline(
                &d,
                [post_vert, module],
                self.post_pipe_layout,
                TARGET_FORMAT,
                None,
                0,
            ) {
                Ok(p) => p,
                Err(e) => {
                    // SAFETY: live unused module on this device.
                    unsafe { d.destroy_shader_module(module, None) };
                    return Err(bad(e));
                }
            };
            self.effect_shaders.push((id, module, pipe));
            out.push(pipe);
        }
        Ok(())
    }

    fn shader_module(&mut self, id: u64, words: &[u32]) -> Result<vk::ShaderModule, FfiError> {
        if let Some(&(_, m)) = self.shader_modules.iter().find(|s| s.0 == id) {
            return Ok(m);
        }
        let d = self.dev()?;
        let ci = vk::ShaderModuleCreateInfo::default().code(words);
        let bad = |_| FfiError::Backend("custom shader rejected by the driver");
        // SAFETY: `words` is a word-aligned SPIR-V module (morf-shade output) that outlives the call.
        let module = vk_res("vkCreateShaderModule", unsafe {
            d.create_shader_module(&ci, None)
        })
        .map_err(bad)?;
        self.shader_modules.push((id, module));
        Ok(module)
    }

    /// Pipeline cached by `(shader_id, format, BlendMode, uncovered_pass, clip)` (`shader == None` = built-in `quad.frag`).
    fn blend_pipe(
        &mut self,
        shader: Option<(u64, &[u32])>,
        format: vk::Format,
        blend: crate::BlendMode,
        uncovered: bool,
        ldr: bool,
        has_clip: bool,
    ) -> Result<vk::Pipeline, FfiError> {
        let shader_id = shader.map_or(0, |(id, _)| id);
        let clip = has_clip && shader.is_none();
        if shader.is_none() && blend == crate::BlendMode::SrcOver && !uncovered {
            return self.quad_pipe(format, u32::from(ldr) | (u32::from(clip) << 1));
        }
        if let Some(&(_, _, _, _, _, pipe)) = self.blended_pipes.iter().find(|p| {
            p.0 == shader_id && p.1 == format && p.2 == blend && p.3 == uncovered && p.4 == clip
        }) {
            return Ok(pipe);
        }
        let vert = self.builtin_module(0)?;
        let frag = match shader {
            Some((id, w)) => self.shader_module(id, w)?,
            None => self.builtin_module(1)?,
        };
        let d = self.dev()?.clone();
        let bad = |_| FfiError::Backend("custom shader rejected by the driver");
        let spec = if shader.is_none() {
            u32::from(ldr) | (u32::from(clip) << 1)
        } else {
            0
        };
        let pipe = self
            .graphics_pipeline_att(
                &d,
                [vert, frag],
                self.layout,
                format,
                blend_attachment(blend, uncovered),
                spec,
            )
            .map_err(bad)?;
        self.blended_pipes
            .push((shader_id, format, blend, uncovered, clip, pipe));
        Ok(pipe)
    }

    /// Prepares the default quad pipeline and every `(slot, BlendMode)` pipeline `stream` binds, keyed by
    /// `(shader_id, format, BlendMode)` (plus Visage's `kMultiplyUncovered` pass-2 pipeline for `Multiply`).
    fn prepare_frame_pipes(
        &mut self,
        first: vk::Pipeline,
        (format, ldr, has_clip): (vk::Format, bool, bool),
        stream: &crate::CommandStream<'_>,
        shaders: &[GpuShader<'_>],
        out: &mut Vec<vk::Pipeline>,
        out_blends: &mut Vec<morf_hal_core::BlendEntry<vk::Pipeline>>,
    ) -> Result<(), FfiError> {
        out.clear();
        out.push(first);
        morf_hal_core::prepare_blends(stream, shaders, out_blends, |shader, blend, uncovered| {
            self.blend_pipe(
                shader.map(|s| (s.id, s.spirv)),
                format,
                blend,
                uncovered,
                ldr,
                has_clip,
            )
        })
    }

    /// Pipeline over the vertex and fragment `modules` rendering to `format`; `blend` is `(src, dst, op)` for
    /// colour and alpha (`None` disables blending).
    /// `spec_flags` sets fragment specialization constants: bit 0 = `LDR` (dither), bit 1 = `CLIP` (clip chain + discard).
    fn graphics_pipeline(
        &self,
        d: &ash::Device,
        modules: [vk::ShaderModule; 2],
        layout: vk::PipelineLayout,
        format: vk::Format,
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
        self.graphics_pipeline_att(d, modules, layout, format, att, spec_flags)
    }

    fn graphics_pipeline_att(
        &self,
        d: &ash::Device,
        modules: [vk::ShaderModule; 2],
        layout: vk::PipelineLayout,
        format: vk::Format,
        att: vk::PipelineColorBlendAttachmentState,
        spec_flags: u32,
    ) -> Result<vk::Pipeline, FfiError> {
        let render_pass =
            self.rp_cache
                .borrow_mut()
                .get_or_create_pass(d, format, vk::AttachmentLoadOp::LOAD)?;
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

    /// Lazily ensures only the built-in pipelines this frame will actually bind, assembling missing SPIR-V
    /// modules and compiling ≥2 missing pipelines in parallel via `std::thread::scope` (fast path: 0 threads).
    #[allow(clippy::too_many_arguments)]
    fn ensure_frame_pipes(
        &mut self,
        format: vk::Format,
        quad_spec: u32,
        stroke_spec: u32,
        need_stroke: bool,
        need_stroke_cov: bool,
        need_glyph: bool,
        need_bloom: bool,
        need_fx: bool,
    ) -> Result<(vk::Pipeline, vk::Pipeline, vk::Pipeline), FfiError> {
        let mut first = self
            .quad_pipes
            .iter()
            .find(|&&(f, s, _)| f == format && s == quad_spec)
            .map_or(vk::Pipeline::null(), |&(_, _, p)| p);
        let mut stroke_direct = if need_stroke {
            self.stroke_pipes
                .iter()
                .find(|&&(f, s, _)| f == format && s == stroke_spec)
                .map_or(vk::Pipeline::null(), |&(_, _, p)| p)
        } else {
            vk::Pipeline::null()
        };
        let mut stroke_cov = if need_stroke_cov {
            self.stroke_cov_pipe
        } else {
            vk::Pipeline::null()
        };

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
            mods: [usize; 2],
            layout: vk::PipelineLayout,
            format: vk::Format,
            render_pass: vk::RenderPass,
            blend: Option<(vk::BlendFactor, vk::BlendFactor, vk::BlendOp)>,
            spec: u32,
        }

        const SRC_OVER: (vk::BlendFactor, vk::BlendFactor, vk::BlendOp) = (
            vk::BlendFactor::ONE,
            vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
            vk::BlendOp::ADD,
        );
        const ADDITIVE: (vk::BlendFactor, vk::BlendFactor, vk::BlendOp) =
            (vk::BlendFactor::ONE, vk::BlendFactor::ONE, vk::BlendOp::ADD);
        const MAX_BLEND: (vk::BlendFactor, vk::BlendFactor, vk::BlendOp) =
            (vk::BlendFactor::ONE, vk::BlendFactor::ONE, vk::BlendOp::MAX);

        let mut jobs = [None; 7];
        let mut n = 0usize;
        let mut push = |job: Job| {
            jobs[n] = Some(job);
            n += 1;
        };
        if first.is_null() {
            push(Job {
                kind: SlotKind::Quad,
                mods: [0, 1],
                layout: self.layout,
                format,
                render_pass: vk::RenderPass::null(),
                blend: Some(SRC_OVER),
                spec: quad_spec,
            });
        }
        if need_stroke && stroke_direct.is_null() {
            push(Job {
                kind: SlotKind::Stroke,
                mods: [4, 5],
                layout: self.layout,
                format,
                render_pass: vk::RenderPass::null(),
                blend: Some(SRC_OVER),
                spec: stroke_spec,
            });
        }
        if need_stroke_cov && stroke_cov.is_null() {
            push(Job {
                kind: SlotKind::StrokeCov,
                mods: [4, 5],
                layout: self.layout,
                format: TARGET_FORMAT,
                render_pass: vk::RenderPass::null(),
                blend: Some(MAX_BLEND),
                spec: 0,
            });
        }
        if need_glyph && self.glyph_bake_pipe.is_null() {
            push(Job {
                kind: SlotKind::GlyphBake,
                mods: [0, 1],
                layout: self.layout,
                format: GLYPH_ATLAS_FORMAT,
                render_pass: vk::RenderPass::null(),
                blend: None,
                spec: 0,
            });
        }
        if (need_bloom || need_fx) && self.post_pipes[0].is_null() {
            push(Job {
                kind: SlotKind::Post(0),
                mods: [2, 3],
                layout: self.post_pipe_layout,
                format: TARGET_FORMAT,
                render_pass: vk::RenderPass::null(),
                blend: None,
                spec: 0,
            });
        }
        if (need_bloom || need_fx) && self.post_pipes[1].is_null() {
            push(Job {
                kind: SlotKind::Post(1),
                mods: [2, 3],
                layout: self.post_pipe_layout,
                format: TARGET_FORMAT,
                render_pass: vk::RenderPass::null(),
                blend: Some(ADDITIVE),
                spec: 0,
            });
        }
        if need_fx && self.post_pipes[2].is_null() {
            push(Job {
                kind: SlotKind::Post(2),
                mods: [2, 3],
                layout: self.post_pipe_layout,
                format: TARGET_FORMAT,
                render_pass: vk::RenderPass::null(),
                blend: Some(SRC_OVER),
                spec: 0,
            });
        }
        if n == 0 {
            return Ok((first, stroke_direct, stroke_cov));
        }

        // Assemble any missing built-in SPIR-V modules in parallel, then create their VkShaderModules.
        let mut mod_mask = 0u8;
        for j in jobs[..n].iter().flatten() {
            mod_mask |= (1 << j.mods[0]) | (1 << j.mods[1]);
        }
        let mut missing_mods = [0usize; 6];
        let mut mn = 0usize;
        for (idx, module) in self.modules.iter().enumerate() {
            if (mod_mask & (1 << idx)) != 0 && module.is_null() {
                missing_mods[mn] = idx;
                mn += 1;
            }
        }
        if mn >= 2 {
            let mut spv_res: [Option<Result<&'static [u32], FfiError>>; 6] = [const { None }; 6];
            std::thread::scope(|s| {
                for (&idx, out) in missing_mods[..mn].iter().zip(&mut spv_res[..mn]) {
                    s.spawn(move || {
                        *out = Some(Self::builtin_spv(idx));
                    });
                }
            });
            for res in spv_res[..mn].iter().flatten() {
                let _ = res.as_ref().map_err(Clone::clone)?;
            }
        }
        for &idx in &missing_mods[..mn] {
            self.builtin_module(idx)?;
        }

        let d = self.dev()?.clone();
        // Resolve every compatible Vulkan 1.1 `VkRenderPass` on the calling thread before spawning workers.
        for job in jobs[..n].iter_mut().flatten() {
            job.render_pass = self.rp_cache.borrow_mut().get_or_create_pass(
                &d,
                job.format,
                vk::AttachmentLoadOp::LOAD,
            )?;
        }
        let d_ref = &d;
        let cache = self.pipeline_cache;
        let mods = self.modules;
        let mut results: [Option<Result<vk::Pipeline, FfiError>>; 7] = [const { None }; 7];
        let compile = |j: Job| -> Result<vk::Pipeline, FfiError> {
            let (src, dst, op) = j.blend.unwrap_or((
                vk::BlendFactor::ONE,
                vk::BlendFactor::ZERO,
                vk::BlendOp::ADD,
            ));
            let att = vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(j.blend.is_some())
                .src_color_blend_factor(src)
                .dst_color_blend_factor(dst)
                .color_blend_op(op)
                .src_alpha_blend_factor(src)
                .dst_alpha_blend_factor(dst)
                .alpha_blend_op(op)
                .color_write_mask(vk::ColorComponentFlags::RGBA);
            create_graphics_pipeline_raw(
                d_ref,
                cache,
                [mods[j.mods[0]], mods[j.mods[1]]],
                j.layout,
                j.render_pass,
                att,
                j.spec,
            )
        };
        if n == 1 {
            if let Some(job) = jobs[0] {
                results[0] = Some(compile(job));
            }
        } else {
            // Vulkan 1.1 §10.6: `vkCreateGraphicsPipelines` is thread-safe on `VkDevice` and on a
            // `VkPipelineCache` created with `flags == 0` (internally synchronized).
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
        let mut first_err = None;
        for res in results[..n].iter().flatten() {
            if let Err(e) = res
                && first_err.is_none()
            {
                first_err = Some(*e);
            }
        }
        if let Some(err) = first_err {
            for res in results[..n].iter().flatten() {
                if let Ok(p) = *res
                    && !p.is_null()
                {
                    // SAFETY: newly created pipeline on this device that is never exposed.
                    unsafe { d.destroy_pipeline(p, None) };
                }
            }
            return Err(err);
        }
        self.mark_pipeline_cache_dirty();
        for (&j, &res) in jobs[..n].iter().zip(&results[..n]) {
            let (Some(job), Some(Ok(pipe))) = (j, res) else {
                continue;
            };
            match job.kind {
                SlotKind::Quad => {
                    self.quad_pipes.push((format, quad_spec, pipe));
                    first = pipe;
                }
                SlotKind::Stroke => {
                    self.stroke_pipes.push((format, stroke_spec, pipe));
                    stroke_direct = pipe;
                }
                SlotKind::StrokeCov => {
                    self.stroke_cov_pipe = pipe;
                    stroke_cov = pipe;
                }
                SlotKind::GlyphBake => {
                    self.glyph_bake_pipe = pipe;
                }
                SlotKind::Post(i) => {
                    self.post_pipes[i] = pipe;
                }
            }
        }
        Ok((first, stroke_direct, stroke_cov))
    }

    fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Result<u32, FfiError> {
        (0..self.mem.memory_type_count.min(32))
            .find(|&i| {
                bits & (1 << i) != 0
                    && self.mem.memory_types[i as usize]
                        .property_flags
                        .contains(flags)
            })
            .ok_or(FfiError::Backend("no compatible Vulkan memory type"))
    }

    pub(super) fn allocate(
        &self,
        d: &ash::Device,
        req: vk::MemoryRequirements,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<vk::DeviceMemory, FfiError> {
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(self.memory_type(req.memory_type_bits, flags)?);
        // SAFETY: stack allocate-info on live `d`.
        vk_res("vkAllocateMemory", unsafe {
            d.allocate_memory(&info, None)
        })
    }

    pub(super) fn destroy_image(&self, d: &ash::Device, img: VulkanImage) {
        if !img.view.is_null() {
            self.rp_cache.borrow_mut().destroy_view_fbs(d, img.view);
        }
        // SAFETY: each non-null handle belongs to this device, is idle (callers drain the frames in flight
        // first), and is destroyed once.
        unsafe {
            if !img.view.is_null() {
                d.destroy_image_view(img.view, None);
            }
            if !img.image.is_null() {
                d.destroy_image(img.image, None);
            }
            if !img.memory.is_null() {
                d.free_memory(img.memory, None);
            }
        }
    }

    fn image_view(
        &self,
        d: &ash::Device,
        image: vk::Image,
        format: vk::Format,
    ) -> Result<vk::ImageView, FfiError> {
        let vci = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(COLOR_RANGE);
        // SAFETY: stack create-info for a live image of this device.
        vk_res("vkCreateImageView", unsafe {
            d.create_image_view(&vci, None)
        })
    }

    fn create_image(
        &self,
        d: &ash::Device,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
    ) -> Result<VulkanImage, FfiError> {
        self.create_image_in(d, width, height, format, usage, None)
    }

    /// [`Self::create_image`] with memory from the recycled blocks (see [`MemoryPool`]).
    fn create_pooled(
        &mut self,
        d: &ash::Device,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
    ) -> Result<VulkanImage, FfiError> {
        let mut pool = core::mem::take(&mut self.recycled);
        let img = self.create_image_in(d, width, height, format, usage, Some(&mut pool));
        self.recycled = pool;
        img
    }

    /// Destroys `img`; memory from the pool goes back to it (the oldest spare beyond [`SPARE_BLOCKS`] is freed).
    fn release(&mut self, d: &ash::Device, img: VulkanImage) {
        if !self.recycled.blocks.iter().any(|b| b.0 == img.memory) {
            return self.destroy_image(d, img);
        }
        self.destroy_image(
            d,
            VulkanImage {
                memory: vk::DeviceMemory::null(),
                ..img
            },
        );
        self.recycled.spare.push(img.memory);
        while self.recycled.spare.len() > SPARE_BLOCKS {
            let m = self.recycled.spare.remove(0);
            self.recycled.blocks.retain(|b| b.0 != m);
            // SAFETY: a spare block backs no image and no pending frame; it is freed once.
            unsafe { d.free_memory(m, None) };
        }
    }

    pub(super) fn validate_image_extent_2d(&self, width: u32, height: u32) -> Result<(), FfiError> {
        morf_hal_core::validate_texture_extent_2d(width, height, self.max_image_dimension2_d)
    }

    fn create_image_in(
        &self,
        d: &ash::Device,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        mut pool: Option<&mut MemoryPool>,
    ) -> Result<VulkanImage, FfiError> {
        self.validate_image_extent_2d(width, height)?;
        let mut img = VulkanImage::default();
        let mut build = || -> Result<(), FfiError> {
            let ci = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            // SAFETY: stack create-info on live `d`.
            img.image = vk_res("vkCreateImage", unsafe { d.create_image(&ci, None) })?;
            // SAFETY: live image handle on `d`.
            let req = unsafe { d.get_image_memory_requirements(img.image) };
            img.memory = match pool.as_deref_mut() {
                None => self.allocate(d, req, vk::MemoryPropertyFlags::DEVICE_LOCAL)?,
                Some(p) => {
                    // A spare block that fits without wasting more than half of itself, else a new one with headroom
                    // so a growing drag-resize keeps fitting.
                    let fits = |&&(m, size, ty): &&(vk::DeviceMemory, u64, u32)| {
                        p.spare.contains(&m)
                            && size >= req.size
                            && size / 2 <= req.size
                            && req.memory_type_bits & (1 << ty) != 0
                    };
                    match p.blocks.iter().find(fits).map(|b| b.0) {
                        Some(m) => {
                            p.spare.retain(|&s| s != m);
                            m
                        }
                        None => {
                            let ty = self.memory_type(
                                req.memory_type_bits,
                                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                            )?;
                            let size = req.size + req.size / 4;
                            let m = self.allocate(
                                d,
                                vk::MemoryRequirements {
                                    size,
                                    memory_type_bits: 1 << ty,
                                    ..req
                                },
                                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                            )?;
                            p.blocks.push((m, size, ty));
                            m
                        }
                    }
                }
            };
            // SAFETY: fresh image; the memory holds at least its required size at offset 0 and backs no other image.
            vk_res("vkBindImageMemory", unsafe {
                d.bind_image_memory(img.image, img.memory, 0)
            })?;
            img.view = self.image_view(d, img.image, format)?;
            Ok(())
        };
        match build() {
            Ok(()) => Ok(img),
            Err(e) => {
                if let Some(p) = pool
                    && p.blocks.iter().any(|b| b.0 == img.memory)
                {
                    p.spare.push(core::mem::take(&mut img.memory));
                }
                self.destroy_image(d, img);
                Err(e)
            }
        }
    }

    fn destroy_staging(&mut self, d: &ash::Device) {
        // SAFETY: buffer and memory belong to this device, are idle, and are destroyed once; freeing unmaps.
        unsafe {
            if !self.staging.buffer.is_null() {
                d.destroy_buffer(self.staging.buffer, None);
            }
            if !self.staging_memory.is_null() {
                d.free_memory(self.staging_memory, None);
            }
        }
        (self.staging, self.staging_memory) = (
            VulkanStaging {
                buffer: vk::Buffer::null(),
                ptr: null_mut(),
                ring_capacity: 0,
                atlas_offset: 0,
                capacity: 0,
            },
            vk::DeviceMemory::null(),
        );
        let ring = core::mem::take(&mut self.device_ring);
        self.destroy_buffer(d, ring);
    }

    pub(super) fn create_device_buffer(
        &self,
        d: &ash::Device,
        capacity: usize,
        usage: vk::BufferUsageFlags,
    ) -> Result<VulkanBuffer, FfiError> {
        let ci = vk::BufferCreateInfo::default()
            .size(capacity as u64)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: stack create-info on live `d`.
        let buffer = vk_res("vkCreateBuffer", unsafe { d.create_buffer(&ci, None) })?;
        // SAFETY: live buffer handle on `d`.
        let req = unsafe { d.get_buffer_memory_requirements(buffer) };
        let memory = match self.allocate(d, req, vk::MemoryPropertyFlags::DEVICE_LOCAL) {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: fresh buffer created above; freed on error before returning.
                unsafe { d.destroy_buffer(buffer, None) };
                return Err(e);
            }
        };
        // SAFETY: fresh buffer and DEVICE_LOCAL memory sized by its requirements.
        if let Err(e) = vk_res("vkBindBufferMemory", unsafe {
            d.bind_buffer_memory(buffer, memory, 0)
        }) {
            // SAFETY: fresh handles created above; destroyed once on bind failure.
            unsafe {
                d.destroy_buffer(buffer, None);
                d.free_memory(memory, None);
            }
            return Err(e);
        }
        Ok(VulkanBuffer {
            buffer,
            memory,
            capacity,
        })
    }

    pub(super) fn destroy_buffer(&self, d: &ash::Device, buf: VulkanBuffer) {
        // SAFETY: buffer and memory belong to this device, are idle, and are destroyed once.
        unsafe {
            if !buf.buffer.is_null() {
                d.destroy_buffer(buf.buffer, None);
            }
            if !buf.memory.is_null() {
                d.free_memory(buf.memory, None);
            }
        }
    }

    fn retire_buffer(&mut self, d: &ash::Device, buf: VulkanBuffer) {
        if buf.buffer.is_null() && buf.memory.is_null() {
            return;
        }
        if self.frames > self.done {
            self.retired_buffers.push((self.frames, buf));
        } else {
            self.destroy_buffer(d, buf);
        }
    }

    fn retire_staging(&mut self, d: &ash::Device) {
        let old_staging = VulkanBuffer {
            buffer: self.staging.buffer,
            memory: self.staging_memory,
            capacity: self.staging.capacity,
        };
        if !self.staging_memory.is_null() && !self.staging.ptr.is_null() {
            // Host unmap does not invalidate in-flight GPU `TRANSFER_SRC` reads from the backing memory.
            // SAFETY: `self.staging_memory` is mapped and not accessed by the CPU after this point.
            unsafe { d.unmap_memory(self.staging_memory) };
        }
        (self.staging, self.staging_memory) = (
            VulkanStaging {
                buffer: vk::Buffer::null(),
                ptr: null_mut(),
                ring_capacity: 0,
                atlas_offset: 0,
                capacity: 0,
            },
            vk::DeviceMemory::null(),
        );
        for slot in &mut self.slots {
            slot.staging_use = StagingUse::None;
        }
        self.retire_buffer(d, old_staging);
        let ring = core::mem::take(&mut self.device_ring);
        self.retire_buffer(d, ring);
    }

    /// Ensures a mapped staging buffer whose ring region holds `ring_len` bytes plus
    /// `FRAMES_IN_FLIGHT * atlas_slot_bytes` (one disjoint atlas staging slice per in-flight slot, at least
    /// `ATLAS_STAGING_BYTES` and grown dynamically in 2 MiB steps when larger atlas uploads arrive),
    /// and a matching `DEVICE_LOCAL` ring buffer (`device_ring`) that shaders read at bindings 0 and 1.
    pub(super) fn ensure_staging(
        &mut self,
        ring_len: usize,
        atlas_slot_len: usize,
    ) -> Result<(), FfiError> {
        let want_atlas = if atlas_slot_len > self.atlas_slot_bytes {
            atlas_slot_len
                .checked_next_multiple_of(2 << 20)
                .ok_or(FfiError::AtlasStagingFull {
                    required: atlas_slot_len,
                    capacity: self.atlas_slot_bytes,
                })?
        } else {
            self.atlas_slot_bytes.max(ATLAS_STAGING_BYTES)
        };
        if !self.staging.buffer.is_null()
            && self.staging.ring_capacity >= ring_len
            && self.atlas_slot_bytes >= want_atlas
        {
            return Ok(());
        }
        let d = self.dev()?.clone();
        let ring_capacity = ring_len
            .max(self.staging.ring_capacity)
            .checked_next_multiple_of(256)
            .ok_or(FfiError::AtlasStagingFull {
                required: usize::MAX,
                capacity: 0,
            })?;
        let device_ring_capacity =
            ring_capacity
                .checked_add(256)
                .ok_or(FfiError::AtlasStagingFull {
                    required: usize::MAX,
                    capacity: 0,
                })?;
        let atlas_total =
            want_atlas
                .checked_mul(FRAMES_IN_FLIGHT)
                .ok_or(FfiError::AtlasStagingFull {
                    required: usize::MAX,
                    capacity: 0,
                })?;
        let capacity =
            ring_capacity
                .checked_add(atlas_total)
                .ok_or(FfiError::AtlasStagingFull {
                    required: usize::MAX,
                    capacity: 0,
                })?;

        struct StagingAllocGuard<'a> {
            d: &'a ash::Device,
            buffer: vk::Buffer,
            memory: vk::DeviceMemory,
            mapped: bool,
        }
        impl Drop for StagingAllocGuard<'_> {
            fn drop(&mut self) {
                if self.mapped && !self.memory.is_null() {
                    // SAFETY: `self.memory` was mapped on `self.d` and never committed to `self`.
                    unsafe { self.d.unmap_memory(self.memory) };
                }
                if !self.buffer.is_null() {
                    // SAFETY: uncommitted buffer owned solely by this guard; no GPU commands reference it.
                    unsafe { self.d.destroy_buffer(self.buffer, None) };
                }
                if !self.memory.is_null() {
                    // SAFETY: uncommitted memory owned solely by this guard; buffer is already destroyed.
                    unsafe { self.d.free_memory(self.memory, None) };
                }
            }
        }

        let mut guard = StagingAllocGuard {
            d: &d,
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            mapped: false,
        };
        let ci = vk::BufferCreateInfo::default()
            .size(capacity as u64)
            .usage(
                vk::BufferUsageFlags::TRANSFER_SRC
                    | vk::BufferUsageFlags::TRANSFER_DST
                    | vk::BufferUsageFlags::STORAGE_BUFFER,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: stack create-info on live `d`.
        guard.buffer = vk_res("vkCreateBuffer", unsafe { d.create_buffer(&ci, None) })?;
        // SAFETY: live buffer handle on `d`.
        let req = unsafe { d.get_buffer_memory_requirements(guard.buffer) };
        guard.memory = self.allocate(
            &d,
            req,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )?;
        // SAFETY: fresh buffer and host-visible memory sized by its requirements.
        vk_res("vkBindBufferMemory", unsafe {
            d.bind_buffer_memory(guard.buffer, guard.memory, 0)
        })?;
        // SAFETY: host-visible allocation of at least `capacity` bytes, mapped once for its lifetime.
        let mapped = vk_res("vkMapMemory", unsafe {
            d.map_memory(
                guard.memory,
                0,
                capacity as u64,
                vk::MemoryMapFlags::empty(),
            )
        })?;
        if mapped.is_null() {
            return Err(FfiError::Backend("vkMapMemory returned null"));
        }
        guard.mapped = true;

        // Allocate the matching device-local ring before retiring the previous staging/ring pair
        // so any partial allocation failure leaves `self.staging` intact with zero leaked handles.
        // +256 bytes keeps empty-slice descriptor ranges (`range = 16`) in bounds even at `offset == ring_capacity`.
        let new_device_ring = self.create_device_buffer(
            &d,
            device_ring_capacity,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
        )?;

        let new_buffer = core::mem::replace(&mut guard.buffer, vk::Buffer::null());
        let new_memory = core::mem::replace(&mut guard.memory, vk::DeviceMemory::null());
        guard.mapped = false;

        // Non-blocking growth: retire the superseded staging and device-ring buffers into `retired_buffers`
        // so in-flight frames finish reading them asynchronously while the new buffers take over immediately.
        self.retire_staging(&d);
        self.atlas_slot_bytes = want_atlas;
        self.staging_memory = new_memory;
        self.staging = VulkanStaging {
            buffer: new_buffer,
            ptr: mapped.cast(),
            ring_capacity,
            atlas_offset: ring_capacity,
            capacity,
        };
        self.device_ring = new_device_ring;
        // `slots[k].post[0..7]` binds `device_ring.buffer` at binding 2; bump generation so every slot rebinds it.
        self.post.generation = self.post.generation.wrapping_add(1);
        if self.records_buf.buffer.is_null() {
            self.records_buf = self.create_device_buffer(
                &d,
                256,
                vk::BufferUsageFlags::TRANSFER_SRC
                    | vk::BufferUsageFlags::TRANSFER_DST
                    | vk::BufferUsageFlags::STORAGE_BUFFER,
            )?;
        }
        Ok(())
    }

    /// Returns a staging view whose `[atlas_offset, capacity)` slice belongs exclusively to `slot`.
    #[inline]
    fn slot_staging(&self, slot: usize) -> VulkanStaging {
        debug_assert!(slot < FRAMES_IN_FLIGHT);
        let base = self.staging.atlas_offset + slot * self.atlas_slot_bytes;
        VulkanStaging {
            atlas_offset: base,
            capacity: base + self.atlas_slot_bytes,
            ..self.staging
        }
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

    /// Ensures the persistent `DEVICE_LOCAL` record arena (binding 6) holds at least `needed_bytes`,
    /// queueing an asynchronous GPU copy into the next submitted command buffer without blocking on fences.
    fn ensure_records(&mut self, needed_bytes: usize) -> Result<(), FfiError> {
        if !self.records_buf.buffer.is_null() && self.records_buf.capacity >= needed_bytes {
            return Ok(());
        }
        let d = self.dev()?.clone();
        let new_cap = needed_bytes.max(192 * 1024).next_power_of_two();
        let new_buf = self.create_device_buffer(
            &d,
            new_cap,
            vk::BufferUsageFlags::TRANSFER_SRC
                | vk::BufferUsageFlags::TRANSFER_DST
                | vk::BufferUsageFlags::STORAGE_BUFFER,
        )?;
        let old = core::mem::replace(&mut self.records_buf, new_buf);
        if !old.buffer.is_null() {
            if self.records_used > 0 {
                self.pending_record_grows
                    .push((old, new_buf, self.records_used as u64));
            } else {
                self.retire_buffer(&d, old);
            }
        }
        Ok(())
    }

    /// Drains the frames in flight, then records with `record`, submits, and blocks until it finishes.
    pub(super) fn submit<R>(
        &mut self,
        sems: [vk::Semaphore; 2],
        record: impl FnOnce(&Self, &ash::Device, vk::CommandBuffer) -> Result<R, FfiError>,
    ) -> Result<R, FfiError> {
        self.finish()?;
        let d = self.dev()?.clone();
        let out = self.record_submit(
            self.cmd,
            self.fence,
            sems,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            record,
        )?;
        let timeout = self.fence_timeout_ns();
        let hook = self.stage_hook.clone();
        // SAFETY: the fence was just submitted.
        let waited = morf_hal_core::with_hal_stage(
            hook.as_deref(),
            morf_hal_core::HalWatchdogStage::FenceWait,
            || unsafe { d.wait_for_fences(&[self.fence], true, timeout) },
        );
        self.device_loss.check_fence_wait(waited)?;
        // SAFETY: the fence is signalled and no longer in use.
        let reset = unsafe { d.reset_fences(&[self.fence]) };
        self.device_loss.check_vk_result("vkResetFences", reset)?;
        Ok(out)
    }

    /// Records `cmd` with `record` and submits it with `fence` (waiting on `sems[0]` at `wait_stage` and
    /// signalling `sems[1]`, each when non-null). `cmd` must be idle; it always leaves the recording state.
    fn record_submit<R>(
        &self,
        cmd: vk::CommandBuffer,
        fence: vk::Fence,
        sems: [vk::Semaphore; 2],
        wait_stage: vk::PipelineStageFlags,
        record: impl FnOnce(&Self, &ash::Device, vk::CommandBuffer) -> Result<R, FfiError>,
    ) -> Result<R, FfiError> {
        if self.device_loss.is_lost() {
            return Err(vk_err("vkQueueSubmit", vk::Result::ERROR_DEVICE_LOST));
        }
        let d = self.dev()?;
        // SAFETY: the buffer is not pending (its fence was waited on).
        vk_res("vkResetCommandBuffer", unsafe {
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
        })?;
        let begin_info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: stack begin-info; ONE_TIME_SUBMIT.
        vk_res("vkBeginCommandBuffer", unsafe {
            d.begin_command_buffer(cmd, &begin_info)
        })?;
        let out = record(self, d, cmd);
        // SAFETY: the buffer is in the recording state.
        vk_res("vkEndCommandBuffer", unsafe { d.end_command_buffer(cmd) })?;
        let out = out?;
        let wait_sems = if sems[0].is_null() {
            &[][..]
        } else {
            core::slice::from_ref(&sems[0])
        };
        let wait_stages = if sems[0].is_null() {
            &[][..]
        } else {
            core::slice::from_ref(&wait_stage)
        };
        let sig_sems = if sems[1].is_null() {
            &[][..]
        } else {
            core::slice::from_ref(&sems[1])
        };
        let cmds = [cmd];
        let si = vk::SubmitInfo::default()
            .wait_semaphores(wait_sems)
            .wait_dst_stage_mask(wait_stages)
            .command_buffers(&cmds)
            .signal_semaphores(sig_sems);
        // SAFETY: executable command buffer, unsignalled fence, stack submit-info; semaphores are live.
        self.device_loss.check_vk_result("vkQueueSubmit", unsafe {
            d.queue_submit(self.queue, &[si], fence)
        })?;
        Ok(out)
    }

    /// Creates a zero-cleared sampled image (plus `usage` bits) resting in `SHADER_READ_ONLY_OPTIMAL`.
    fn cleared_image(
        &mut self,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
    ) -> Result<VulkanImage, FfiError> {
        let d = self.dev()?.clone();
        let img = self.create_image(
            &d,
            width,
            height,
            format,
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED | usage,
        )?;
        let zero_clear = vk::ClearColorValue { float32: [0.0; 4] };
        let cleared = self.submit([vk::Semaphore::null(); 2], |_, d, cmd| {
            image_barrier(
                d,
                cmd,
                img.image,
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
            // SAFETY: recording buffer; image in TRANSFER_DST layout; stack colour and range.
            unsafe {
                d.cmd_clear_color_image(
                    cmd,
                    img.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &zero_clear,
                    &[COLOR_RANGE],
                );
            }
            image_barrier(
                d,
                cmd,
                img.image,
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
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                ],
            );
            Ok(())
        });
        match cleared {
            Ok(()) => Ok(img),
            Err(e) => {
                self.destroy_image(&d, img);
                Err(e)
            }
        }
    }

    /// Creates (or replaces, by id) a zero-cleared sampled atlas image in `SHADER_READ_ONLY_OPTIMAL`.
    /// Only compute-designated atlases (`desc.storage == true`) add `VK_IMAGE_USAGE_STORAGE_BIT |
    /// VK_IMAGE_USAGE_TRANSFER_SRC_BIT`, preserving lossless GPU DCC/AFBC on regular UI atlases.
    pub fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
        let extra = if desc.storage && desc.format.supports_storage_image() {
            vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::STORAGE
        } else {
            vk::ImageUsageFlags::empty()
        };
        let img = self.cleared_image(desc.width, desc.height, vk_format(desc.format), extra)?;
        if let Some(i) = self.atlases.iter().position(|(a, _)| a.id == desc.id) {
            let (_, old) = self.atlases.swap_remove(i);
            self.retire(old);
        }
        self.atlases.push((desc, img));
        Ok(())
    }

    /// Grows the stroke coverage scratch to hold `need` (monotonic 64 px buckets).
    fn ensure_blur(&mut self, need: [u32; 2]) -> Result<(), FfiError> {
        let have = if self.blur.1.image.is_null() {
            [0; 2]
        } else {
            self.blur.0
        };
        let Some(extent) = grow_stroke_scratch_extent(have, need) else {
            return Ok(());
        };
        let img = self.cleared_image(
            extent[0],
            extent[1],
            TARGET_FORMAT,
            vk::ImageUsageFlags::COLOR_ATTACHMENT,
        )?;
        let old = core::mem::replace(&mut self.blur, (extent, img)).1;
        if !old.image.is_null() {
            self.retire(old);
        }
        Ok(())
    }

    /// Destroys `img` once no frame in flight can use it (now, if none can).
    fn retire(&mut self, img: VulkanImage) {
        if self.frames <= self.done {
            if let Ok(d) = self.dev().cloned() {
                self.release(&d, img);
            }
        } else {
            self.graveyard.push((self.frames, img));
        }
    }

    /// Whether a `viewport` frame draws over the last frame's pixels: once a target exists it keeps them
    /// across any resize (`Self::ensure_target`), so only the first frame owes every pixel.
    #[must_use]
    pub const fn keeps_target(&self, _viewport: [u32; 2]) -> bool {
        self.target.is_some()
    }

    /// Sizes the RGBA16F target for `extent`. A viewport that fits the target and covers at least a quarter of
    /// it, without bloom (which samples the whole target), only moves the target's edge. Otherwise a new target
    /// is made (whole 256 px steps past the viewport, or exactly it with bloom) and the next frame copies the old
    /// picture into it, or clears it when there is none; the old one is retired after that frame.
    fn ensure_target(
        &mut self,
        extent: [u32; 2],
        format: vk::Format,
        bloom: bool,
    ) -> Result<(), FfiError> {
        let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), extent.map(u64::from));
        let same = format == self.target_format;
        // Ported from zgui (Apache-2.0, crates/zgui-render-wgpu/src/target/scene_texture.rs `size_class`):
        // round capacity to 256 px steps so interactive resizes reuse the target in place unless bloom is active.
        let fits = same
            && vw <= cw
            && vh <= ch
            && 4 * vw * vh >= cw * ch
            && (!bloom || self.target_cap == extent);
        if let Some((e, _)) = self.target.as_mut()
            && fits
        {
            *e = extent;
            return Ok(());
        }
        let d = self.dev()?.clone();
        let cap = if bloom {
            extent
        } else {
            extent.map(|v| v.div_ceil(256).saturating_mul(256))
        };
        let img = self.create_pooled(
            &d,
            cap[0],
            cap[1],
            format,
            vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::COLOR_ATTACHMENT,
        )?;
        // A target of the other format (or one that was never rendered yet) holds no pixel to preserve.
        match self.target.replace((extent, img)) {
            Some(old) if same && !self.fresh_target => {
                if let Some((_, stale)) = self.grown_from.replace(old) {
                    self.retire(stale);
                }
            }
            Some((_, old)) => self.retire(old),
            None => {}
        }
        (
            self.target_cap,
            self.target_format,
            self.fresh_target,
            self.post.generation,
        ) = (cap, format, true, self.post.generation + 1);
        Ok(())
    }

    /// Points bindings 0/1 at the `(offset, len)` `DEVICE_LOCAL` primitive/style ring slices, 2/3 at `GLYPH_CURVES` /
    /// `COLOR_RAMP`, 4 at the backdrop scratch, 5 at `IMAGES`, and 6 at the persistent `DEVICE_LOCAL` record arena.
    fn update_descriptors(
        &self,
        set: vk::DescriptorSet,
        ssbo: [(usize, usize); 2],
        coverage: bool,
    ) -> Result<VulkanBindings, FfiError> {
        let d = self.dev()?;
        let ring_end = |(o, l): (usize, usize)| {
            o.checked_add(l)
                .is_some_and(|e| e <= self.staging.ring_capacity)
        };
        if let Some(&(offset, len)) = ssbo
            .iter()
            .find(|&&s| s.0 % morf_hal_core::COMPUTE_SSBO_OFFSET_ALIGN != 0 || !ring_end(s))
        {
            return Err(FfiError::UploadOutOfBounds {
                offset,
                len,
                capacity: self.staging.ring_capacity,
            });
        }
        // Empty slices still need a non-zero range; `device_ring` carries +256 bytes of slack past `ring_capacity`.
        let bufs = ssbo.map(|(offset, len)| {
            [vk::DescriptorBufferInfo::default()
                .buffer(self.device_ring.buffer)
                .offset(offset as u64)
                .range(len.max(16) as u64)]
        });
        let rec_buf = [vk::DescriptorBufferInfo::default()
            .buffer(self.records_buf.buffer)
            .offset(0)
            .range(self.records_buf.capacity as u64)];
        let atlas = |id: AtlasTextureId, dummy: VulkanImage| {
            self.atlases
                .iter()
                .find(|(a, _)| a.id == id)
                .map_or(dummy.view, |(_, img)| img.view)
        };
        let (curves, ramp) = (
            atlas(AtlasTextureId::GLYPH_CURVES, self.dummies[0]),
            atlas(AtlasTextureId::COLOR_RAMP, self.dummies[1]),
        );
        // Coverage draws write the stroke scratch or glyph atlas. A runtime shader
        // branch cannot exclude the corresponding sampled image from static use.
        let scratch = if coverage || self.blur.1.view.is_null() {
            self.dummies[1].view
        } else {
            self.blur.1.view
        };
        let gview = if coverage || self.glyph_atlas.view.is_null() {
            self.dummies[1].view
        } else {
            self.glyph_atlas.view
        };
        let images = [
            curves,
            ramp,
            scratch,
            atlas(AtlasTextureId::IMAGES, self.dummies[1]),
            gview,
            atlas(AtlasTextureId::SHADER_DATA, self.dummies[0]),
        ]
        .map(|image_view| {
            [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(image_view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]
        });
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&bufs[0]),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&bufs[1]),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&images[0]),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&images[1]),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&images[2]),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&images[3]),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(6)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&rec_buf),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(7)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&images[4]),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(8)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&images[5]),
        ];
        // SAFETY: the set's frame slot is idle (its fence was waited on); buffer/views/sampler are live; infos outlive the call.
        unsafe { d.update_descriptor_sets(&writes, &[]) };
        Ok(VulkanBindings {
            layout: self.layout,
            set,
        })
    }

    /// The persistently mapped ring region, at least `len` bytes (grown asynchronously when outgrown).
    /// Waits on any in-flight slot still reading the current staging buffer (conservative for callers
    /// that do not supply a `TripleRingBuffer` slot index).
    pub fn ring_mut(&mut self, len: usize) -> Result<&mut [u8], FfiError> {
        self.ring_mut_with_atlas(len, self.atlas_slot_bytes)
    }

    /// Like [`Self::ring_mut`], also ensuring each in-flight slot's atlas staging slice holds at least
    /// `atlas_slot_len` bytes before the caller writes SSBO data into the ring region.
    pub fn ring_mut_with_atlas(
        &mut self,
        len: usize,
        atlas_slot_len: usize,
    ) -> Result<&mut [u8], FfiError> {
        self.ensure_staging(len, atlas_slot_len)?;
        // Wait only on slots still reading the *current* staging buffer; if `ensure_staging`
        // reallocated, all slots have `StagingUse::None` and stay asynchronous.
        for k in 0..FRAMES_IN_FLIGHT {
            if self.slots[k].frame != 0 && self.slots[k].staging_use != StagingUse::None {
                self.wait_slot(k)?;
            }
        }
        self.staged_ring = StagingUse::WholeRing;
        // SAFETY: `ptr` maps `ring_capacity >= len` host-coherent bytes until the staging buffer is destroyed,
        // and no in-flight GPU slot reads the current staging buffer; `&mut self` keeps other CPU views out.
        Ok(unsafe { core::slice::from_raw_parts_mut(self.staging.ptr, len) })
    }

    /// Maps the staging ring for `TripleRingBuffer` slot `slot`, waiting on any in-flight Vulkan slot
    /// whose GPU copy still reads `slot` (or a whole-ring write) in the current staging buffer.
    pub fn ring_slot_mut_with_atlas(
        &mut self,
        len: usize,
        slot: usize,
        atlas_slot_len: usize,
    ) -> Result<&mut [u8], FfiError> {
        self.ensure_staging(len, atlas_slot_len)?;
        for k in 0..FRAMES_IN_FLIGHT {
            let conflicts = self.slots[k].frame != 0
                && matches!(
                    self.slots[k].staging_use,
                    StagingUse::WholeRing | StagingUse::RingSlot(_)
                        if self.slots[k].staging_use == StagingUse::WholeRing
                            || self.slots[k].staging_use == StagingUse::RingSlot(slot)
                );
            if conflicts {
                self.wait_slot(k)?;
            }
        }
        self.staged_ring = StagingUse::RingSlot(slot);
        // SAFETY: `ptr` maps `ring_capacity >= len` host-coherent bytes until the staging buffer is destroyed,
        // and every in-flight Vulkan slot reading `slot` (or the whole ring) from the current staging buffer
        // has finished its fence wait above.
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
    pub fn execute(
        &mut self,
        stream: &crate::CommandStream<'_>,
        ssbo: [(usize, usize); 2],
        record_copies: &[(usize, usize, usize)],
        atlas: &[AtlasUploadDesc<'_>],
        clear_color: Option<[f32; 4]>,
        viewport: [u32; 2],
        hdr_peak: f32,
        damage: Option<[u32; 4]>,
        shaders: &[GpuShader<'_>],
    ) -> Result<DispatchStats, FfiError> {
        self.execute_effects(
            stream,
            ssbo,
            record_copies,
            atlas,
            clear_color,
            viewport,
            hdr_peak,
            damage,
            shaders,
            &crate::GpuFrameEffects::EMPTY,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute_effects(
        &mut self,
        stream: &crate::CommandStream<'_>,
        ssbo: [(usize, usize); 2],
        record_copies: &[(usize, usize, usize)],
        atlas: &[AtlasUploadDesc<'_>],
        clear_color: Option<[f32; 4]>,
        viewport: [u32; 2],
        hdr_peak: f32,
        damage: Option<[u32; 4]>,
        shaders: &[GpuShader<'_>],
        fx_desc: &crate::GpuFrameEffects<'_>,
    ) -> Result<DispatchStats, FfiError> {
        let max_ring = ssbo
            .iter()
            .map(|&(o, l)| o + l)
            .chain(record_copies.iter().map(|&(s, _, l)| s + l))
            .max()
            .unwrap_or(0);
        let atlas_bytes = atlas_uploads_bytes(atlas);
        if !self.staging.buffer.is_null()
            && max_ring > 0
            && max_ring <= self.staging.ring_capacity
            && atlas_bytes > self.atlas_slot_bytes
        {
            // Preserve SSBO bytes already written via `ring_mut` if a direct caller did not pre-size atlas staging.
            // SAFETY: `self.staging.ptr` is mapped for at least `self.staging.ring_capacity >= max_ring` bytes.
            let saved = unsafe { core::slice::from_raw_parts(self.staging.ptr, max_ring) }.to_vec();
            self.ensure_staging(max_ring, atlas_bytes)?;
            // SAFETY: new staging buffer maps at least `max_ring` host-coherent bytes.
            unsafe { core::ptr::copy_nonoverlapping(saved.as_ptr(), self.staging.ptr, max_ring) };
        } else {
            self.ensure_staging(max_ring, atlas_bytes)?;
        }
        let max_records = record_copies
            .iter()
            .map(|&(_, d, l)| d + l)
            .max()
            .unwrap_or(0);
        self.ensure_records(max_records.max(256))?;
        let config = self
            .config
            .or_else(|| self.swapchain.is_some().then(PresentConfig::default));
        let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
        // Layers, backdrops, custom shaders, and non-SrcOver blend modes draw on the linear RGBA16F target.
        let has_fx = !fx_desc.is_empty()
            || stream.commands().iter().any(|c| {
                matches!(
                    c,
                    crate::GpuCommand::BackdropBlur(_) | crate::GpuCommand::PushLayer(_)
                )
            });
        let effects = !shaders.is_empty()
            || has_fx
            || stream
                .commands()
                .iter()
                .any(|c| matches!(c, crate::GpuCommand::BindShader(_, _)));
        if let Some(c) = clear_color {
            self.last_clear_color = c;
        }
        if damage.is_none() || clear_color.is_some() {
            self.opaque = clear_color.is_some_and(|c| c[3] >= 1.0);
        }
        // Reconcile any pending proactive swapchain rebuild BEFORE choosing `frame_format` so a
        // conservative fallback (`copy_dst = false`) is already reflected before locking in `ldr`.
        let mut swapchain_prepared = false;
        if config.is_some() && changed {
            self.prepare_swapchain_for_viewport(viewport)?;
            swapchain_prepared = true;
        }
        let hdr = self.needs_hdr(hdr_peak, effects);
        if hdr && changed {
            self.hdr_until = self.frames + HDR_HOLD;
        }
        let initial_format = self.frame_format(hdr, changed);
        let bloom = config.is_some_and(|c| c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold);
        if self.switches_target(hdr_peak, effects, damage) {
            return Err(FfiError::NeedsFullFrame);
        }
        let k = (self.frames % FRAMES_IN_FLIGHT as u64) as usize;
        self.wait_slot(k)?;
        let Slot {
            cmd,
            fence,
            set,
            coverage_set,
            post,
            ..
        } = self.slots[k];
        // Scan strokes once: direct-stroke draws need `stroke_direct`; union strokes also need `stroke_cov` and scratch.
        let stroke_req = scan_stroke_requirements(stream);
        let (has_stroke, blur_need) = (stroke_req.has_stroke, stroke_req.union_scratch_extent);
        if let Some(need) = blur_need {
            self.ensure_blur(need)?;
        }
        if has_fx || !self.fx_pools[k].targets.is_empty() {
            let d = self.dev()?.clone();
            let stale = self.fx_pools[k].reset_frame(&d, has_fx)?;
            for img in stale {
                self.destroy_image(&d, img);
            }
        }
        let frame_spec = core::mem::take(&mut self.frame_spec);
        let has_clip = (frame_spec & 2) != 0;
        let mut ldr_retry = false;
        let (
            ldr,
            stroke_direct,
            stroke_cov,
            pipelines,
            blend_pipes,
            eff_pipes,
            bindings,
            mut out,
            mut acquire_guard,
        ) = loop {
            let format = if ldr_retry {
                TARGET_FORMAT
            } else {
                initial_format
            };
            self.ensure_target(viewport, format, bloom)?;
            let ldr = format != TARGET_FORMAT;
            let quad_spec = u32::from(ldr) | (frame_spec & 2);
            let stroke_spec = u32::from(ldr) | (frame_spec & 6);
            let (first, stroke_direct, stroke_cov) = self.ensure_frame_pipes(
                format,
                quad_spec,
                stroke_spec,
                has_stroke,
                blur_need.is_some(),
                self.glyph_bake.is_some(),
                bloom,
                has_fx,
            )?;
            let mut pipelines = core::mem::take(&mut self.frame_pipes);
            let mut blend_pipes = core::mem::take(&mut self.frame_blend_pipes);
            let mut eff_pipes = core::mem::take(&mut self.frame_effect_pipes);
            let prep_res = (|| -> Result<VulkanBindings, FfiError> {
                self.prepare_frame_pipes(
                    first,
                    (format, ldr, has_clip),
                    stream,
                    shaders,
                    &mut pipelines,
                    &mut blend_pipes,
                )?;
                self.effect_pipes(fx_desc.effect_shaders, &mut eff_pipes)?;
                let bindings = self.update_descriptors(set, ssbo, false)?;
                if blur_need.is_some() || self.glyph_bake.is_some() {
                    self.update_descriptors(coverage_set, ssbo, true)?;
                }
                if config.is_some() && changed {
                    // Prepare offscreen post targets and descriptor sets BEFORE acquiring a swapchain
                    // image so fallible post-chain allocations or descriptor writes never leak an acquire.
                    self.ensure_post(viewport, bloom)?;
                    if self.slots[k].post_generation != self.post.generation {
                        self.write_post_sets(&post)?;
                        self.slots[k].post_generation = self.post.generation;
                    }
                }
                Ok(bindings)
            })();
            let bindings = match prep_res {
                Ok(b) => b,
                Err(e) => {
                    self.frame_pipes = pipelines;
                    self.frame_blend_pipes = blend_pipes;
                    self.frame_effect_pipes = eff_pipes;
                    return Err(e);
                }
            };
            if !(config.is_some() && changed) {
                break (
                    ldr,
                    stroke_direct,
                    stroke_cov,
                    pipelines,
                    blend_pipes,
                    eff_pipes,
                    bindings,
                    None,
                    None,
                );
            }
            match self.begin_present(viewport, k, bloom, ldr, !swapchain_prepared) {
                Ok(BeginPresentOutcome::Ready(o, g)) => {
                    break (
                        ldr,
                        stroke_direct,
                        stroke_cov,
                        pipelines,
                        blend_pipes,
                        eff_pipes,
                        bindings,
                        Some(o),
                        g,
                    );
                }
                Ok(BeginPresentOutcome::LdrIncompatible) => {
                    self.frame_pipes = pipelines;
                    self.frame_blend_pipes = blend_pipes;
                    self.frame_effect_pipes = eff_pipes;
                    if damage.is_some() {
                        // Partial damage cannot switch target formats mid-frame; let caller re-submit full.
                        return Err(FfiError::NeedsFullFrame);
                    }
                    if ldr_retry {
                        return Err(FfiError::Backend(
                            "swapchain incompatible with present path",
                        ));
                    }
                    // Full frame: re-prepare cleanly on `TARGET_FORMAT` and present via `record_post`.
                    ldr_retry = true;
                }
                Err(e) => {
                    self.reconcile_aborted_acquire();
                    self.frame_pipes = pipelines;
                    self.frame_blend_pipes = blend_pipes;
                    self.frame_effect_pipes = eff_pipes;
                    return Err(e);
                }
            }
        };
        // Drain and stage queued compute ops only after `begin_present` succeeds so a partial-frame
        // `NeedsFullFrame` early return on `LdrIncompatible` never drops `self.pending_compute`.
        let queued_compute = match self.prepare_slot_compute(k) {
            Ok(batch) => batch,
            Err(e) => {
                drop(acquire_guard);
                self.reconcile_aborted_acquire();
                self.frame_pipes = pipelines;
                self.frame_blend_pipes = blend_pipes;
                self.frame_effect_pipes = eff_pipes;
                return Err(e);
            }
        };
        let styles_info = vk::DescriptorBufferInfo::default()
            .buffer(self.device_ring.buffer)
            .offset(ssbo[1].0 as u64)
            .range(ssbo[1].1.max(16) as u64);
        let ramp_view = self
            .atlases
            .iter()
            .find(|(a, _)| a.id == AtlasTextureId::COLOR_RAMP)
            .map_or(self.dummies[1].view, |(_, img)| img.view);
        let mut copy_tiles: &[[u32; 4]] = &[];
        let mut copy_tiles_buf = [[0u32; 4]; 16];
        let damage_tiles_len = core::mem::take(&mut self.damage_tiles_len);
        let mut clear_tiles_buf = [[0u32; 4]; 16];
        let mut clear_tiles_len = 0usize;
        if !self.opaque
            && clear_color.is_none()
            && let Some(bbox) = damage
        {
            if has_fx && damage_tiles_len > 1 {
                if bbox[2] > 0 && bbox[3] > 0 {
                    clear_tiles_buf[0] = bbox;
                    clear_tiles_len = 1;
                }
            } else if damage_tiles_len > 0 {
                clear_tiles_buf[..damage_tiles_len]
                    .copy_from_slice(&self.damage_tiles[..damage_tiles_len]);
                clear_tiles_len = damage_tiles_len;
            } else if bbox[2] > 0 && bbox[3] > 0 {
                clear_tiles_buf[0] = bbox;
                clear_tiles_len = 1;
            }
        }
        let clear_tiles = &clear_tiles_buf[..clear_tiles_len];
        if let Some(o) = out.as_mut() {
            // Bloom spreads light past the damage, and a scaled present maps no rect 1:1: redraw everything.
            if bloom || o.extent != viewport {
                self.ages.invalidate();
            }
            let image = o
                .swap
                .map_or(self.ages.len().saturating_sub(1), |i| i as usize);
            let frame_rects: Option<&[[u32; 4]]> = if damage.is_some() && damage_tiles_len > 0 {
                Some(&self.damage_tiles[..damage_tiles_len])
            } else {
                damage.as_ref().map(core::slice::from_ref)
            };
            if o.extent == viewport {
                let present_dmg = self.ages.present_rects(image, frame_rects);
                o.area = present_dmg.bbox(o.extent);
                if ldr && !bloom {
                    let rects = present_dmg.rects();
                    if !rects.is_empty() && (o.swap.is_some() || self.post.presented) {
                        let n = rects.len().min(copy_tiles_buf.len());
                        copy_tiles_buf[..n].copy_from_slice(&rects[..n]);
                        copy_tiles = &copy_tiles_buf[..n];
                    }
                }
            } else {
                o.area = [0, 0, o.extent[0], o.extent[1]];
            }
        }
        let glyph_bake = self.glyph_bake.take();
        let (pool, q) = (self.timer.0, 2 * k as u32);
        let mut fx_pool = core::mem::take(&mut self.fx_pools[k]);
        let mut pending_grows = core::mem::take(&mut self.pending_record_grows);
        let wait_stage = swapchain_wait_stage_mask(ldr);
        let mut stats = self.record_submit(
            cmd,
            fence,
            out.map_or([vk::Semaphore::null(); 2], |o| o.sems),
            wait_stage,
            |dev, d, cmd| {
                let Some((extent, img)) = dev.target else {
                    return Err(FfiError::Backend("missing render target"));
                };
                let rp_ctx = RenderPassCtx {
                    device: d,
                    cache: &dev.rp_cache,
                };
                // A full frame with a clear colour clears the new target in its render pass already.
                if dev.fresh_target && damage.is_none() && clear_color.is_some() {
                    image_barrier(
                        d,
                        cmd,
                        img.image,
                        [
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        ],
                        [
                            vk::AccessFlags::empty(),
                            vk::AccessFlags::COLOR_ATTACHMENT_READ
                                | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                        ],
                        [
                            vk::PipelineStageFlags::TOP_OF_PIPE,
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        ],
                    );
                } else if dev.fresh_target
                    && let Some(([ow, oh], old)) = dev.grown_from
                {
                    // Ported from zgui (Apache-2.0, crates/zgui-render-wgpu/src/renderer/draw.rs `composed_survives_configure`):
                    // a target that outgrew its allocation keeps its picture; this frame's damage covers what is new.
                    image_barrier(
                        d,
                        cmd,
                        img.image,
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
                    image_barrier(
                        d,
                        cmd,
                        old.image,
                        [
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        ],
                        [
                            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                            vk::AccessFlags::TRANSFER_READ,
                        ],
                        [
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                            vk::PipelineStageFlags::TRANSFER,
                        ],
                    );
                    let copy_ext = vk::Extent3D {
                        width: ow.min(extent[0]),
                        height: oh.min(extent[1]),
                        depth: 1,
                    };
                    let region = vk::ImageCopy::default()
                        .src_subresource(COLOR_LAYERS)
                        .dst_subresource(COLOR_LAYERS)
                        .extent(copy_ext);
                    // SAFETY: recording buffer; `old` (TRANSFER_SRC) and the new target (TRANSFER_DST) are live and both at
                    // least `copy_ext` in size; the old target is retired only after this frame.
                    unsafe {
                        d.cmd_copy_image(
                            cmd,
                            old.image,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            img.image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &[region],
                        );
                    }
                    image_barrier(
                        d,
                        cmd,
                        img.image,
                        [
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        ],
                        [
                            vk::AccessFlags::TRANSFER_WRITE,
                            vk::AccessFlags::COLOR_ATTACHMENT_READ
                                | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                        ],
                        [
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        ],
                    );
                    image_barrier(
                        d,
                        cmd,
                        old.image,
                        [
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        ],
                        [vk::AccessFlags::TRANSFER_READ, vk::AccessFlags::empty()],
                        [
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        ],
                    );
                } else if dev.fresh_target {
                    image_barrier(
                        d,
                        cmd,
                        img.image,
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
                    let zero_clear = vk::ClearColorValue { float32: [0.0; 4] };
                    // SAFETY: recording buffer; the new target is in TRANSFER_DST layout.
                    unsafe {
                        d.cmd_clear_color_image(
                            cmd,
                            img.image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &zero_clear,
                            &[COLOR_RANGE],
                        );
                    }
                    image_barrier(
                        d,
                        cmd,
                        img.image,
                        [
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        ],
                        [
                            vk::AccessFlags::TRANSFER_WRITE,
                            vk::AccessFlags::COLOR_ATTACHMENT_READ
                                | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                        ],
                        [
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        ],
                    );
                }
                if !pool.is_null() {
                    // SAFETY: recording buffer; `pool` holds this slot's two timestamp queries at `q`.
                    unsafe {
                        d.cmd_reset_query_pool(cmd, pool, q, 2);
                        d.cmd_write_timestamp(cmd, vk::PipelineStageFlags::TOP_OF_PIPE, pool, q);
                    }
                }
                if let Some(batch) = queued_compute.as_ref() {
                    batch.record(d, cmd);
                }
                // SAFETY: `cmd` is recording; slot `k`'s atlas staging slice, atlases, target, and pipelines are live
                // resources of this device (`wait_slot(k)` guaranteed slot `k`'s previous GPU copy finished, while
                // other slots use disjoint atlas staging slices and same-queue barriers order atlas image writes).
                let mut exec = unsafe {
                    VulkanFfiExecutor::new(
                        cmd,
                        d,
                        &pipelines,
                        bindings,
                        dev.slot_staging(k),
                        &dev.atlases,
                        VulkanTarget {
                            image: img.image,
                            view: img.view,
                            extent,
                        },
                    )
                };
                exec.set_render_pass(rp_ctx, dev.target_format, dev.target_cap);
                exec.coverage_set = coverage_set;
                if !clear_tiles.is_empty() {
                    exec.set_clear_tiles(clear_tiles);
                }
                // SAFETY: stroke pipelines and scratch (if allocated) belong to this device and outlive the submit.
                unsafe {
                    exec.set_stroke(VulkanStroke {
                        direct: stroke_direct,
                        cov: stroke_cov,
                        scratch: dev.blur.1,
                        scratch_extent: dev.blur.0,
                    });
                }
                exec.set_blend_pipes(&blend_pipes);
                if let Some((first, count, clear)) = glyph_bake {
                    // SAFETY: `glyph_atlas` rests in SHADER_READ_ONLY_OPTIMAL and `glyph_bake_pipe` outlives the submit.
                    unsafe {
                        exec.set_glyph_bake((
                            dev.glyph_atlas,
                            dev.glyph_bake_pipe,
                            first,
                            count,
                            clear,
                        ));
                    }
                }
                if has_fx {
                    exec.set_fx(fx::VulkanFx {
                        device: d,
                        rp: rp_ctx,
                        pool: &mut fx_pool,
                        mem_props: &dev.mem,
                        max_image_dimension2_d: dev.max_image_dimension2_d,
                        post_pipes: dev.post_pipes,
                        post_set_layout: dev.post_set_layout,
                        post_layout: dev.post_pipe_layout,
                        effect_pipes: &eff_pipes,
                        sampler: dev.sampler,
                        styles_info,
                        ramp_view,
                        dummy_view: dev.dummies[1].view,
                        fx: *fx_desc,
                    });
                }
                // Execute any deferred async `records_buf` grow copies before overwriting `records_buf` with this frame's slices.
                for &(old_buf, dst_buf, used) in &pending_grows {
                    let grow_bar = vk::MemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(
                            vk::AccessFlags::TRANSFER_READ | vk::AccessFlags::TRANSFER_WRITE,
                        );
                    // SAFETY: recording buffer outside any render pass; stack memory barrier.
                    // Always run before every grow copy (including index 0) because a prior in-flight
                    // frame's `record_copies` only made TRANSFER_WRITE visible to shaders, not TRANSFER_READ.
                    unsafe {
                        d.cmd_pipeline_barrier(
                            cmd,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::DependencyFlags::empty(),
                            &[grow_bar],
                            &[],
                            &[],
                        );
                    }
                    let region = vk::BufferCopy {
                        src_offset: 0,
                        dst_offset: 0,
                        size: used,
                    };
                    // SAFETY: recording buffer outside any render pass; both buffers stay live until this frame's fence signals.
                    unsafe { d.cmd_copy_buffer(cmd, old_buf.buffer, dst_buf.buffer, &[region]) };
                }
                // Copy only the active SSBO slices and changed persistent record ranges from staging into DEVICE_LOCAL VRAM.
                let mut ring_copies = [vk::BufferCopy::default(); 2];
                let mut ring_n = 0usize;
                for (offset, len) in ssbo {
                    if len > 0 {
                        ring_copies[ring_n] = vk::BufferCopy {
                            src_offset: offset as u64,
                            dst_offset: offset as u64,
                            size: len as u64,
                        };
                        ring_n += 1;
                    }
                }
                let has_record_copies = record_copies.iter().any(|&(_, _, len)| len > 0);
                if ring_n > 0 || has_record_copies {
                    // Order any prior in-flight frame's vertex/fragment SSBO reads (WAR) and prior copies (WAW)
                    // before overwriting `device_ring` or `records_buf`.
                    let pre = vk::MemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
                    // SAFETY: recording buffer outside any render pass; stack memory barrier.
                    unsafe {
                        d.cmd_pipeline_barrier(
                            cmd,
                            vk::PipelineStageFlags::VERTEX_SHADER
                                | vk::PipelineStageFlags::FRAGMENT_SHADER
                                | vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::DependencyFlags::empty(),
                            &[pre],
                            &[],
                            &[],
                        );
                    }
                }
                if ring_n > 0 {
                    // SAFETY: recording buffer outside any render pass; ranges were checked against `ring_capacity` and `device_ring`.
                    unsafe {
                        d.cmd_copy_buffer(
                            cmd,
                            dev.staging.buffer,
                            dev.device_ring.buffer,
                            &ring_copies[..ring_n],
                        );
                    }
                }
                let mut copied_records = false;
                for chunk in record_copies.chunks(8) {
                    let mut regs = [vk::BufferCopy::default(); 8];
                    let mut n = 0usize;
                    for &(src, dst, len) in chunk {
                        if len > 0 {
                            regs[n] = vk::BufferCopy {
                                src_offset: src as u64,
                                dst_offset: dst as u64,
                                size: len as u64,
                            };
                            n += 1;
                        }
                    }
                    if n > 0 {
                        copied_records = true;
                        // SAFETY: recording buffer outside any render pass; `src+len <= ring_capacity` and `dst+len <= records_buf.capacity`.
                        unsafe {
                            d.cmd_copy_buffer(
                                cmd,
                                dev.staging.buffer,
                                dev.records_buf.buffer,
                                &regs[..n],
                            );
                        }
                    }
                }
                if !pending_grows.is_empty() || ring_n > 0 || copied_records {
                    let mb = vk::MemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::SHADER_READ);
                    // SAFETY: recording buffer outside any render pass; stack memory barrier.
                    unsafe {
                        d.cmd_pipeline_barrier(
                            cmd,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::VERTEX_SHADER
                                | vk::PipelineStageFlags::FRAGMENT_SHADER,
                            vk::DependencyFlags::empty(),
                            &[mb],
                            &[],
                            &[],
                        );
                    }
                }
                // SAFETY: the mapped ring holds `ring_capacity` bytes for the device's life; nothing writes it during the record.
                let ring = unsafe {
                    core::slice::from_raw_parts(dev.staging.ptr, dev.staging.ring_capacity)
                };
                let stats =
                    dispatch_stream(&mut exec, stream, ring, atlas, clear_color, SurfaceId(0))?;
                match (config, out) {
                    (Some(_), Some(out)) if ldr => {
                        dev.record_copy(d, cmd, viewport, out, copy_tiles)
                    }
                    (Some(cfg), Some(out)) => dev.record_post(d, cmd, cfg, bloom, out, &post)?,
                    _ => {}
                }
                if !pool.is_null() {
                    // SAFETY: as above.
                    unsafe {
                        d.cmd_write_timestamp(
                            cmd,
                            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                            pool,
                            q + 1,
                        );
                    }
                }
                Ok(stats)
            },
        );
        self.fx_pools[k] = fx_pool;
        self.frame_pipes = pipelines;
        self.frame_blend_pipes = blend_pipes;
        self.frame_effect_pipes = eff_pipes;
        match stats {
            Ok(_) => {
                self.frames += 1;
                for (old_buf, _, _) in pending_grows {
                    self.retired_buffers.push((self.frames, old_buf));
                }
                self.records_used = self.records_used.max(max_records);
                let reads_staging = ssbo.iter().any(|&(_, len)| len > 0)
                    || record_copies.iter().any(|&(_, _, len)| len > 0);
                let staged = core::mem::take(&mut self.staged_ring);
                let slot_staging_use = if reads_staging {
                    match staged {
                        StagingUse::None => StagingUse::WholeRing,
                        other => other,
                    }
                } else {
                    StagingUse::None
                };
                (
                    self.slots[k].frame,
                    self.slots[k].staging_use,
                    self.fresh_target,
                    self.direct,
                ) = (self.frames, slot_staging_use, false, ldr);
            }
            Err(_) => {
                if !pending_grows.is_empty() {
                    pending_grows.append(&mut self.pending_record_grows);
                    self.pending_record_grows = pending_grows;
                }
                self.ages.invalidate();
            }
        }
        if !self.fresh_target
            && let Some((_, old)) = self.grown_from.take()
        {
            self.retire(old);
        }
        match (out, &mut stats) {
            (
                Some(PresentOut {
                    swap: Some(index),
                    sems,
                    ..
                }),
                Ok(st),
            ) => {
                // `vkQueueSubmit` succeeded and took ownership of the acquire semaphore.
                if let Some(guard) = acquire_guard.as_mut() {
                    guard.disarm();
                }
                drop(acquire_guard);
                match self.queue_present(index, sems[1]) {
                    Ok(outcome) => {
                        st.present_outcome = outcome;
                    }
                    Err(e) => {
                        if let Some(s) = self.swapchain.as_mut() {
                            s.dirty = true;
                        }
                        self.ages.invalidate();
                        return Err(e);
                    }
                }
            }
            (Some(PresentOut { outcome, .. }), Ok(st)) => {
                if let Some(guard) = acquire_guard.as_mut() {
                    guard.disarm();
                }
                drop(acquire_guard);
                self.post.presented = true;
                st.present_outcome = outcome;
            }
            // Any error before queue submission leaves `acquire_guard` armed; dropping it sets
            // `acquire_aborted` and `reconcile_aborted_acquire()` dirties the swapchain + ages.
            _ => {
                drop(acquire_guard);
                self.reconcile_aborted_acquire();
            }
        }
        stats
    }

    /// Reconciles any aborted post-acquire frame latched by [`AcquiredImageGuard::drop`].
    fn reconcile_aborted_acquire(&mut self) {
        if self.acquire_aborted.swap(false, AtomicOrdering::AcqRel) {
            if let Some(s) = self.swapchain.as_mut() {
                s.dirty = true;
            }
            self.ages.invalidate();
        }
    }

    /// Marks the swapchain dirty so the next frame rebuilds it cleanly without retiring the device.
    pub fn invalidate_swapchain(&mut self) {
        if let Some(s) = self.swapchain.as_mut() {
            s.dirty = true;
        }
        self.ages.invalidate();
    }

    /// Evicts transient post-chain, blur-scratch, and layer-pool allocations under memory pressure
    /// (`VK_ERROR_OUT_OF_HOST_MEMORY` / `VK_ERROR_OUT_OF_DEVICE_MEMORY`) for bounded OOM recovery.
    pub fn shrink_caches_for_oom(&mut self) {
        if self.device_loss.should_leak_on_teardown() {
            return;
        }
        if self.finish().is_err() && !self.device_loss.is_driver_lost() {
            // Do not destroy potentially in-flight layer/post resources after a fence timeout (`VUID-05149`).
            return;
        }
        for img in core::mem::take(&mut self.post.bloom)
            .into_iter()
            .chain([core::mem::take(&mut self.post.output)])
        {
            if !img.image.is_null() {
                self.retire(img);
            }
        }
        self.post.extent = [0; 2];
        self.post.cap = [0; 2];
        self.post.presented = false;
        self.post.generation = self.post.generation.wrapping_add(1);
        let blur_img = core::mem::take(&mut self.blur.1);
        self.blur.0 = [0; 2];
        if !blur_img.image.is_null() {
            self.retire(blur_img);
        }
        if let Some((_, old)) = self.grown_from.take() {
            self.retire(old);
        }
        if let Ok(d) = self.dev().cloned() {
            for i in 0..self.fx_pools.len() {
                let mut pool = core::mem::take(&mut self.fx_pools[i]);
                pool.destroy(&d, |img| self.destroy_image(&d, img));
            }
        }
        self.ages.invalidate();
    }

    /// (Re)creates the offscreen output for `extent` (using 256 px size-class capacity when `!bloom` so
    /// resizes keep existing pixels without reallocating), and the bloom levels when `bloom` needs them.
    fn ensure_post(&mut self, extent: [u32; 2], bloom: bool) -> Result<(), FfiError> {
        let ([cw, ch], [vw, vh]) = (self.post.cap.map(u64::from), extent.map(u64::from));
        let fits = !self.post.output.image.is_null()
            && vw <= cw
            && vh <= ch
            && 4 * vw * vh >= cw * ch
            && (!bloom || self.post.cap == extent);
        if fits && (!bloom || (self.post.extent == extent && !self.post.bloom[0].image.is_null())) {
            if self.post.extent != extent {
                self.post.extent = extent;
                self.ages.set_extent(extent);
            }
            return Ok(());
        }
        let d = self.dev()?.clone();
        if !fits {
            for img in core::mem::take(&mut self.post.bloom)
                .into_iter()
                .chain([core::mem::take(&mut self.post.output)])
            {
                if !img.image.is_null() {
                    self.retire(img);
                }
            }
            let cap = if bloom {
                extent
            } else {
                extent.map(|v| v.div_ceil(256).saturating_mul(256))
            };
            self.post.output = self.create_pooled(
                &d,
                cap[0],
                cap[1],
                OUTPUT_FORMAT,
                vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::COLOR_ATTACHMENT,
            )?;
            (self.post.extent, self.post.cap, self.post.presented) = (extent, cap, false);
            self.post.output_recreates += 1;
            self.ages.reset(
                self.swapchain.as_ref().map_or(0, |s| s.images.len()) + 1,
                extent,
            );
        } else {
            for img in core::mem::take(&mut self.post.bloom) {
                if !img.image.is_null() {
                    self.retire(img);
                }
            }
            self.post.extent = extent;
            self.ages.set_extent(extent);
        }
        if bloom {
            for level in 0..3 {
                let [w, h] = bloom_extent(extent, level);
                self.post.bloom[level] = self.create_pooled(
                    &d,
                    w,
                    h,
                    TARGET_FORMAT,
                    vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::COLOR_ATTACHMENT,
                )?;
            }
        }
        self.post.generation += 1;
        Ok(())
    }

    /// Points a slot's seven post sets at the current target and bloom levels (1x1 stand-ins until bloom runs).
    fn write_post_sets(&self, sets: &[vk::DescriptorSet; 7]) -> Result<(), FfiError> {
        let d = self.dev()?;
        let Some((_, target)) = self.target else {
            return Err(FfiError::Backend("missing render target"));
        };
        let none = self.dummies[1].view;
        let [b0, b1, b2] = self
            .post
            .bloom
            .map(|i| if i.view.is_null() { none } else { i.view });
        let pairs = [
            [target.view, none],
            [b0, none],
            [b1, none],
            [b2, none],
            [b1, none],
            [target.view, b0],
            [target.view, none],
        ];
        let infos = pairs.map(|p| {
            p.map(|image_view| {
                vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(image_view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            })
        });
        let buf = [vk::DescriptorBufferInfo::default()
            .buffer(self.device_ring.buffer)
            .offset(0)
            .range(16)];
        let dummy = [vk::DescriptorImageInfo::default()
            .sampler(self.sampler)
            .image_view(none)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let mut writes = Vec::with_capacity(21);
        for i in 0..7 {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(sets[i])
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&infos[i]),
            );
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(sets[i])
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&buf),
            );
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(sets[i])
                    .dst_binding(3)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&dummy),
            );
        }
        // SAFETY: the slot is idle (its fence was waited on); views, buffer, and sampler are live; infos outlive the call.
        unsafe { d.update_descriptor_sets(&writes, &[]) };
        Ok(())
    }

    fn present_pipe(&mut self, format: vk::Format) -> Result<vk::Pipeline, FfiError> {
        if let Some(&(_, p)) = self.post.present_pipes.iter().find(|(f, _)| *f == format) {
            return Ok(p);
        }
        let (v, fg) = (self.builtin_module(2)?, self.builtin_module(3)?);
        let d = self.dev()?.clone();
        let pipe = self.graphics_pipeline(&d, [v, fg], self.post_pipe_layout, format, None, 0)?;
        self.post.present_pipes.push((format, pipe));
        Ok(pipe)
    }

    /// The quad pipeline for `(format, spec)`, created on first use (`LDR` / `CLIP` spec constants).
    fn quad_pipe(&mut self, format: vk::Format, spec: u32) -> Result<vk::Pipeline, FfiError> {
        if let Some(&(_, _, p)) = self
            .quad_pipes
            .iter()
            .find(|&&(f, s, _)| f == format && s == spec)
        {
            return Ok(p);
        }
        let (v, fg) = (self.builtin_module(0)?, self.builtin_module(1)?);
        let d = self.dev()?.clone();
        let pipe = self.graphics_pipeline(
            &d,
            [v, fg],
            self.layout,
            format,
            Some((
                vk::BlendFactor::ONE,
                vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
                vk::BlendOp::ADD,
            )),
            spec,
        )?;
        self.quad_pipes.push((format, spec, pipe));
        Ok(pipe)
    }

    /// The 8-bit sRGB target format whose bytes copy unchanged into this frame's image (the swapchain's channel
    /// order, else the offscreen output's), or `None` when the swapchain is pending rebuild (`dirty`/`surface_lost`)
    /// or cannot be a copy destination.
    fn ldr_format(&self) -> Option<vk::Format> {
        resolve_ldr_format(self.swapchain.as_ref().map(|s| {
            SwapchainLdrState::from_swapchain_flags(
                !s.handle.is_null(),
                s.dirty,
                s.surface_lost,
                s.recheck,
                s.copy_dst,
                s.format,
            )
        }))
    }

    /// Whether a frame needs the HDR target and the present pass: colours above 1, `effects` (a backdrop blur or a
    /// custom shader fill), or a present config that is not direct or that tone-maps (exposure) or blooms what this
    /// frame paints.
    fn needs_hdr(&self, hdr_peak: f32, effects: bool) -> bool {
        let config = self
            .config
            .or_else(|| self.swapchain.is_some().then(PresentConfig::default));
        hdr_peak > 1.0
            || effects
            || config.is_none_or(|c| {
                !c.direct
                    || c.exposure != 1.0
                    || (c.bloom_intensity > 0.0 && hdr_peak > c.bloom_threshold)
            })
    }

    /// The target format of a frame: direct (8-bit, copied) unless it needs the HDR path, the last full frame was
    /// not opaque, or HDR content was drawn in the last `HDR_HOLD` frames (content that flickers across the
    /// threshold must not switch targets, a full frame each way, every frame). A frame that changes nothing
    /// keeps the target it has.
    fn frame_format(&self, hdr: bool, changed: bool) -> vk::Format {
        if !changed && self.target.is_some() {
            return self.target_format;
        }
        match self.ldr_format() {
            Some(f) if !hdr && self.opaque && self.frames >= self.hdr_until => f,
            _ => TARGET_FORMAT,
        }
    }

    /// Whether a frame with `damage` (`None` = full) would switch between the 8-bit and HDR targets. The two share
    /// no pixels, so such a frame must be drawn in full: [`Self::execute`] refuses it with
    /// [`FfiError::NeedsFullFrame`].
    #[must_use]
    pub fn switches_target(&self, hdr_peak: f32, effects: bool, damage: Option<[u32; 4]>) -> bool {
        let changed = damage.is_none_or(|d| d[2] > 0 && d[3] > 0);
        damage.is_some()
            && self.target.is_some()
            && self.frame_format(self.needs_hdr(hdr_peak, effects), changed) != self.target_format
    }

    /// Whether the last frame drew into the 8-bit target and was copied instead of running the present pass.
    #[must_use]
    pub const fn direct(&self) -> bool {
        self.direct
    }

    /// Copies the stale rect of `out` from the 8-bit target: the present pass of a direct frame. The target holds
    /// sRGB-encoded bytes in the image's channel order, so the copy is the presented pixel.
    fn record_copy(
        &self,
        d: &ash::Device,
        cmd: vk::CommandBuffer,
        viewport: [u32; 2],
        out: PresentOut,
        tiles: &[[u32; 4]],
    ) {
        let Some((_, target)) = self.target else {
            return;
        };
        let full = record_copy_discards_swapchain(out.area, out.extent, tiles);
        let geom = compute_present_geometry(viewport, out.extent, self.target_cap);
        let rest = if out.swap.is_some() {
            vk::ImageLayout::PRESENT_SRC_KHR
        } else {
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
        };
        let mut regions = [vk::ImageCopy::default(); 16];
        let mut n = 0usize;
        let rects: &[[u32; 4]] = if !tiles.is_empty() {
            tiles
        } else {
            core::slice::from_ref(&out.area)
        };
        for &[x, y, rw, rh] in rects {
            let (w, h) = (
                rw.min(geom.scissor[2].saturating_sub(x)),
                rh.min(geom.scissor[3].saturating_sub(y)),
            );
            if w == 0 || h == 0 {
                continue;
            }
            let offset = vk::Offset3D {
                x: x as i32,
                y: y as i32,
                z: 0,
            };
            regions[n] = vk::ImageCopy {
                src_subresource: COLOR_LAYERS,
                src_offset: offset,
                dst_subresource: COLOR_LAYERS,
                dst_offset: offset,
                extent: vk::Extent3D {
                    width: w,
                    height: h,
                    depth: 1,
                },
            };
            n += 1;
            if n == regions.len() {
                break;
            }
        }
        let old = record_copy_old_layout(
            out.swap.is_some(),
            self.post.presented,
            out.area,
            out.extent,
            tiles,
        );
        let dst_src_access = if old == vk::ImageLayout::UNDEFINED || out.swap.is_some() {
            vk::AccessFlags::empty()
        } else {
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::TRANSFER_WRITE
        };
        if n == 0 {
            if full && geom.uncovered {
                image_barrier(
                    d,
                    cmd,
                    out.image,
                    [old, vk::ImageLayout::TRANSFER_DST_OPTIMAL],
                    [dst_src_access, vk::AccessFlags::TRANSFER_WRITE],
                    [
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                            | vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::TRANSFER,
                    ],
                );
                let clear_val = vk::ClearColorValue {
                    float32: encode_clear_for_output(
                        self.last_clear_color,
                        None,
                        out.srgb_hw,
                        false,
                    ),
                };
                // SAFETY: recording buffer; `out.image` is live with `TRANSFER_DST` usage and in `TRANSFER_DST_OPTIMAL`.
                unsafe {
                    d.cmd_clear_color_image(
                        cmd,
                        out.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &clear_val,
                        &[COLOR_RANGE],
                    );
                }
                image_barrier(
                    d,
                    cmd,
                    out.image,
                    [vk::ImageLayout::TRANSFER_DST_OPTIMAL, rest],
                    [vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::empty()],
                    [
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    ],
                );
            } else if out.swap.is_some() {
                if full {
                    image_barrier(
                        d,
                        cmd,
                        out.image,
                        [vk::ImageLayout::UNDEFINED, vk::ImageLayout::PRESENT_SRC_KHR],
                        [vk::AccessFlags::empty(), vk::AccessFlags::empty()],
                        [
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                                | vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        ],
                    );
                }
            } else if !self.post.presented {
                image_barrier(
                    d,
                    cmd,
                    out.image,
                    [
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    ],
                    [vk::AccessFlags::empty(), vk::AccessFlags::empty()],
                    [
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                            | vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    ],
                );
            }
            return;
        }
        image_barrier(
            d,
            cmd,
            target.image,
            [
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            ],
            [
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::AccessFlags::TRANSFER_READ,
            ],
            [
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::TRANSFER,
            ],
        );
        image_barrier(
            d,
            cmd,
            out.image,
            [old, vk::ImageLayout::TRANSFER_DST_OPTIMAL],
            [dst_src_access, vk::AccessFlags::TRANSFER_WRITE],
            [
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT | vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER,
            ],
        );
        if full && geom.uncovered {
            let clear_val = vk::ClearColorValue {
                float32: encode_clear_for_output(self.last_clear_color, None, out.srgb_hw, false),
            };
            // SAFETY: recording buffer; `out.image` is live with `TRANSFER_DST` usage and in `TRANSFER_DST_OPTIMAL`.
            unsafe {
                d.cmd_clear_color_image(
                    cmd,
                    out.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &clear_val,
                    &[COLOR_RANGE],
                );
            }
            image_barrier(
                d,
                cmd,
                out.image,
                [
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                ],
                [
                    vk::AccessFlags::TRANSFER_WRITE,
                    vk::AccessFlags::TRANSFER_WRITE,
                ],
                [
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::TRANSFER,
                ],
            );
        }
        // SAFETY: recording buffer; the target (TRANSFER_SRC) and `out` (TRANSFER_DST) are live, same-size-class
        // formats, and every region is clamped to `min(viewport, out.extent)` so it lies inside both images.
        unsafe {
            d.cmd_copy_image(
                cmd,
                target.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                out.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &regions[..n],
            );
        }
        image_barrier(
            d,
            cmd,
            out.image,
            [vk::ImageLayout::TRANSFER_DST_OPTIMAL, rest],
            [vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::empty()],
            [
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            ],
        );
        image_barrier(
            d,
            cmd,
            target.image,
            [
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ],
            [
                vk::AccessFlags::TRANSFER_READ,
                vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ],
            [
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            ],
        );
    }

    /// Reconciles any aborted acquire or pending proactive swapchain rebuild for `viewport`.
    ///
    /// Called before `frame_format` in `execute_effects` (and optionally at the start of
    /// `begin_present`) so `s.copy_dst` and `s.format` are up to date before selecting `ldr`.
    fn prepare_swapchain_for_viewport(&mut self, viewport: [u32; 2]) -> Result<(), FfiError> {
        self.reconcile_aborted_acquire();
        // A new viewport, suboptimal present, null minimized handle, or active fixed-extent recheck asks the
        // surface first: while a fixed-extent WSI surface has not applied a resize yet, keep a bounded recheck
        // budget so subsequent frames converge without rebuilding the same swapchain or spinning forever.
        if let (Some(wsi), Some(s)) = (self.wsi.clone(), self.swapchain.as_mut())
            && swapchain_needs_prepare(s, viewport)
        {
            seed_swapchain_prepare(s, viewport);
            let immediate = s.surface_lost || s.dirty || s.surface.is_null();
            let need_rebuild = if immediate {
                true
            } else {
                let s_ref = self
                    .swapchain
                    .as_ref()
                    .ok_or(FfiError::Backend("swapchain"))?;
                match self.surface_extent(&wsi, s_ref) {
                    Ok((caps, ext)) => {
                        let s_mut = self
                            .swapchain
                            .as_mut()
                            .ok_or(FfiError::Backend("swapchain"))?;
                        reconcile_swapchain_extent(s_mut, caps.current_extent.width, ext, viewport)
                    }
                    Err(FfiError::Vulkan {
                        result: VK_ERROR_SURFACE_LOST_KHR,
                        ..
                    }) => {
                        if let Some(s) = self.swapchain.as_mut() {
                            s.surface_lost = true;
                            s.dirty = true;
                        }
                        true
                    }
                    Err(e) if !is_fatal_vulkan_error(&e) => {
                        if let Some(s) = self.swapchain.as_mut() {
                            s.dirty = true;
                        }
                        true
                    }
                    Err(e) => return Err(e),
                }
            };
            if need_rebuild {
                if let Err(e) = self.rebuild_swapchain() {
                    if let Some(s) = self.swapchain.as_mut() {
                        s.dirty = true;
                    }
                    if is_fatal_vulkan_error(&e)
                        || matches!(e.classify(), GpuErrorClass::OutOfMemory)
                    {
                        return Err(e);
                    }
                } else if immediate
                    && let Some(s) = self.swapchain.as_mut()
                    && s.fixed_extent_mismatch
                {
                    s.recheck_frames = s.recheck_frames.saturating_sub(1);
                }
            }
        }
        Ok(())
    }

    /// Picks this frame's present destination: an acquired swapchain image (paired with an armed
    /// [`AcquiredImageGuard`]), else the offscreen output.
    /// Direct LDR frames present via `vkCmdCopyImage` (`record_copy`) and never compile a present pipeline.
    /// Fallible present pipelines are prepared BEFORE `vkAcquireNextImageKHR` so pipeline compilation
    /// errors never leak an acquired swapchain image.
    /// Recoverable WSI errors (`VK_ERROR_SURFACE_LOST_KHR`, `VK_ERROR_OUT_OF_DATE_KHR`) recreate `VkSurfaceKHR`
    /// and the swapchain (or render offscreen for this frame) without killing [`VulkanDevice`].
    fn begin_present(
        &mut self,
        viewport: [u32; 2],
        slot: usize,
        bloom: bool,
        ldr: bool,
        prepare_swapchain: bool,
    ) -> Result<BeginPresentOutcome, FfiError> {
        if prepare_swapchain {
            self.prepare_swapchain_for_viewport(viewport)?;
        } else {
            self.reconcile_aborted_acquire();
        }
        self.ensure_post(viewport, bloom)?;
        let mut fallback_outcome = if self.swapchain.is_some() {
            morf_hal_core::PresentOutcome::Retry
        } else {
            morf_hal_core::PresentOutcome::Shown
        };
        for attempt in 0..2 {
            let timeout = self.acquire_timeout_ns();
            let (sc_format, sc_copy_dst) = match self.swapchain.as_ref() {
                Some(s) if s.is_ready_for_acquire() && self.sc.is_some() => (s.format, s.copy_dst),
                Some(s) => {
                    if s.handle.is_null() && s.extent.contains(&0) {
                        fallback_outcome = morf_hal_core::PresentOutcome::Hidden;
                    }
                    break;
                }
                None => {
                    fallback_outcome = morf_hal_core::PresentOutcome::Shown;
                    break;
                }
            };
            // Never acquire or `vkCmdCopyImage` onto a swapchain that lost `TRANSFER_DST` or
            // changed channel order during a proactive/reactive rebuild.
            if !swapchain_compatible_with_ldr(ldr, self.target_format, sc_copy_dst, sc_format) {
                return Ok(BeginPresentOutcome::LdrIncompatible);
            }
            // Resolve the present pipeline BEFORE `vkAcquireNextImageKHR` so any pipeline
            // compilation / OOM error returns cleanly without leaking an acquired image.
            let pipe = if ldr {
                vk::Pipeline::null()
            } else {
                self.present_pipe(sc_format)?
            };
            let (Some(sc), Some(s)) = (self.sc.clone(), self.swapchain.as_mut()) else {
                break;
            };
            if !s.is_ready_for_acquire() {
                if s.handle.is_null() && s.extent.contains(&0) {
                    fallback_outcome = morf_hal_core::PresentOutcome::Hidden;
                }
                break;
            }
            let acquire_sem = s.acquire[slot];
            let hook = self.stage_hook.clone();
            // SAFETY: `is_ready_for_acquire()` guarantees a live swapchain and a non-null,
            // unsignalled acquire semaphore for this slot (`VUID-01780`).
            let r = morf_hal_core::with_hal_stage(
                hook.as_deref(),
                morf_hal_core::HalWatchdogStage::NextDrawable,
                || unsafe {
                    sc.acquire_next_image(s.handle, timeout, acquire_sem, vk::Fence::null())
                },
            );
            match apply_acquire_result(s, &self.device_loss, attempt, r)? {
                AcquireStep::Ready(index) => {
                    // Arm RAII guard IMMEDIATELY on acquire success so ANY subsequent `?` before
                    // `vkQueueSubmit` cleanly dirties the swapchain and invalidates ages.
                    let guard = AcquiredImageGuard::arm(index, Arc::clone(&self.acquire_aborted));
                    let &(image, view, done) = s
                        .images
                        .get(index as usize)
                        .ok_or(FfiError::Backend("swapchain image index"))?;
                    let (format, extent, srgb_hw, acquire) =
                        (s.format, s.extent, s.srgb_hw, s.acquire[slot]);
                    let premul = s.transparent
                        && matches!(
                            s.composite_alpha,
                            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED
                                | vk::CompositeAlphaFlagsKHR::INHERIT
                        );
                    return Ok(BeginPresentOutcome::Ready(
                        PresentOut {
                            image,
                            view,
                            format,
                            extent,
                            fb_extent: extent,
                            pipe,
                            srgb_hw,
                            premul,
                            swap: Some(index),
                            sems: [acquire, done],
                            area: [0, 0, extent[0], extent[1]],
                            outcome: morf_hal_core::PresentOutcome::Shown,
                        },
                        Some(guard),
                    ));
                }
                AcquireStep::RebuildAndRetry => {
                    if let Err(e) = self.rebuild_swapchain() {
                        if is_fatal_vulkan_error(&e) {
                            return Err(e);
                        }
                        break;
                    }
                }
                AcquireStep::Fallback(outcome) => {
                    fallback_outcome = outcome;
                    break;
                }
            }
        }
        if !swapchain_compatible_with_ldr(ldr, self.target_format, true, OUTPUT_FORMAT) {
            return Ok(BeginPresentOutcome::LdrIncompatible);
        }
        let o = self.post.output;
        let pipe = if ldr {
            vk::Pipeline::null()
        } else {
            self.present_pipe(OUTPUT_FORMAT)?
        };
        Ok(BeginPresentOutcome::Ready(
            PresentOut {
                image: o.image,
                view: o.view,
                format: OUTPUT_FORMAT,
                extent: viewport,
                fb_extent: self.post.cap,
                pipe,
                srgb_hw: false,
                premul: false,
                swap: None,
                sems: [vk::Semaphore::null(); 2],
                area: [0, 0, viewport[0], viewport[1]],
                outcome: fallback_outcome,
            },
            None,
        ))
    }

    /// Bloom (optional) and present passes; the present redraws only `out.area` and keeps the rest of the
    /// image (an offscreen output rests in `COLOR_ATTACHMENT_OPTIMAL`, a swapchain image in `PRESENT_SRC`).
    /// The target returns to `COLOR_ATTACHMENT_OPTIMAL`.
    #[allow(clippy::too_many_arguments)]
    fn record_post(
        &self,
        d: &ash::Device,
        cmd: vk::CommandBuffer,
        cfg: PresentConfig,
        bloom: bool,
        out: PresentOut,
        sets: &[vk::DescriptorSet; 7],
    ) -> Result<(), FfiError> {
        let Some((extent, target)) = self.target else {
            return Ok(());
        };
        let to_read = |image, from| {
            image_barrier(
                d,
                cmd,
                image,
                [from, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL],
                [
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    vk::AccessFlags::SHADER_READ,
                ],
                [
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                ],
            );
        };
        let to_write = |image, from, src_access, src_stage| {
            image_barrier(
                d,
                cmd,
                image,
                [from, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL],
                [
                    src_access,
                    vk::AccessFlags::COLOR_ATTACHMENT_READ
                        | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                ],
                [src_stage, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT],
            );
        };
        let push = |[w, h]: [u32; 2], mode: f32| {
            [
                1.0 / w as f32,
                1.0 / h as f32,
                mode,
                cfg.bloom_threshold,
                cfg.bloom_intensity,
                cfg.exposure,
                if cfg.dither { 1.0 / 255.0 } else { 0.0 },
                if out.srgb_hw { 0.0 } else { 1.0 },
            ]
        };
        to_read(target.image, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        if bloom {
            for (level, img) in self.post.bloom.iter().enumerate() {
                let e = bloom_extent(extent, level);
                to_write(
                    img.image,
                    vk::ImageLayout::UNDEFINED,
                    vk::AccessFlags::empty(),
                    vk::PipelineStageFlags::FRAGMENT_SHADER
                        | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                );
                self.post_pass(
                    d,
                    cmd,
                    (img.view, TARGET_FORMAT, e, e),
                    self.post_pipes[0],
                    sets[level],
                    push(e, if level == 0 { 0.0 } else { 1.0 }),
                    PostPassMode::DiscardFull,
                )?;
                to_read(img.image, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
            }
            for (level, set) in [(1, 3), (0, 4)] {
                let (img, e) = (self.post.bloom[level], bloom_extent(extent, level));
                to_write(
                    img.image,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    vk::AccessFlags::empty(),
                    vk::PipelineStageFlags::FRAGMENT_SHADER
                        | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                );
                let full_rect = [0, 0, e[0], e[1]];
                self.post_pass(
                    d,
                    cmd,
                    (img.view, TARGET_FORMAT, e, e),
                    self.post_pipes[1],
                    sets[set],
                    push(e, 2.0),
                    PostPassMode::Load {
                        render_area: full_rect,
                        scissor: full_rect,
                    },
                )?;
                to_read(img.image, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
            }
        }
        let full = out.area == [0, 0, out.extent[0], out.extent[1]];
        // A full redraw discards pixels, but reusing an offscreen image still
        // needs the previous render or transfer write in the source scope.
        let out_old = match out.swap {
            Some(_) if !full => vk::ImageLayout::PRESENT_SRC_KHR,
            None if self.post.presented => vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            _ => vk::ImageLayout::UNDEFINED,
        };
        let out_src_acc = if out_old == vk::ImageLayout::UNDEFINED || out.swap.is_some() {
            vk::AccessFlags::empty()
        } else {
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::TRANSFER_WRITE
        };
        to_write(
            out.image,
            out_old,
            out_src_acc,
            vk::PipelineStageFlags::FRAGMENT_SHADER
                | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                | vk::PipelineStageFlags::TRANSFER,
        );
        // Sample the target 1:1 via `1.0 / target_cap` so live-resize extent mismatches never stretch.
        let geom = compute_present_geometry(extent, out.extent, self.target_cap);
        let mut present = push(self.target_cap.map(max1), 3.0);
        present[0] = geom.inv_target_cap[0];
        present[1] = geom.inv_target_cap[1];
        present[3] = if out.premul { 1.0 } else { 0.0 };
        let pass_mode = if full && geom.uncovered {
            PostPassMode::ClearFull {
                clear: encode_clear_for_output(
                    self.last_clear_color,
                    Some(cfg),
                    out.srgb_hw,
                    out.premul,
                ),
                scissor: geom.scissor,
            }
        } else if full {
            PostPassMode::DiscardFull
        } else {
            let sc_x0 = out.area[0].min(geom.scissor[2]);
            let sc_y0 = out.area[1].min(geom.scissor[3]);
            let sc_x1 = out.area[0].saturating_add(out.area[2]).min(geom.scissor[2]);
            let sc_y1 = out.area[1].saturating_add(out.area[3]).min(geom.scissor[3]);
            PostPassMode::Load {
                render_area: out.area,
                scissor: [
                    sc_x0,
                    sc_y0,
                    sc_x1.saturating_sub(sc_x0),
                    sc_y1.saturating_sub(sc_y0),
                ],
            }
        };
        self.post_pass(
            d,
            cmd,
            (out.view, out.format, out.extent, out.fb_extent),
            out.pipe,
            sets[if bloom { 5 } else { 6 }],
            present,
            pass_mode,
        )?;
        if out.swap.is_some() {
            image_barrier(
                d,
                cmd,
                out.image,
                [
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    vk::ImageLayout::PRESENT_SRC_KHR,
                ],
                [
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    vk::AccessFlags::empty(),
                ],
                [
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                ],
            );
        }
        image_barrier(
            d,
            cmd,
            target.image,
            [
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ],
            [
                vk::AccessFlags::empty(),
                vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ],
            [
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            ],
        );
        Ok(())
    }

    /// One fullscreen-triangle Vulkan 1.1 render pass into `view` (resting in `COLOR_ATTACHMENT_OPTIMAL`):
    /// supports full discard, full clear + clamped scissor (for uncovered live-resize strips), and partial load.
    #[allow(clippy::too_many_arguments)]
    fn post_pass(
        &self,
        d: &ash::Device,
        cmd: vk::CommandBuffer,
        (view, format, [w, h], fb_extent): (vk::ImageView, vk::Format, [u32; 2], [u32; 2]),
        pipe: vk::Pipeline,
        set: vk::DescriptorSet,
        push: [f32; 8],
        mode: PostPassMode,
    ) -> Result<(), FfiError> {
        let (render_area_arr, scissor_arr, load_op, clear_val) = match mode {
            PostPassMode::DiscardFull => (
                [0, 0, w, h],
                [0, 0, w, h],
                vk::AttachmentLoadOp::DONT_CARE,
                [0.0; 4],
            ),
            PostPassMode::ClearFull { clear, scissor } => {
                ([0, 0, w, h], scissor, vk::AttachmentLoadOp::CLEAR, clear)
            }
            PostPassMode::Load {
                render_area,
                scissor,
            } => (render_area, scissor, vk::AttachmentLoadOp::LOAD, [0.0; 4]),
        };
        let [rx, ry, rw, rh] = render_area_arr;
        if rw == 0 || rh == 0 {
            return Ok(());
        }
        // The rect lies inside the image (`PresentAges` clamps it), far below i32::MAX.
        let render_area = vk::Rect2D {
            offset: vk::Offset2D {
                x: rx as i32,
                y: ry as i32,
            },
            extent: vk::Extent2D {
                width: rw,
                height: rh,
            },
        };
        let [sx, sy, sw, sh] = scissor_arr;
        let scissor = vk::Rect2D {
            offset: vk::Offset2D {
                x: sx as i32,
                y: sy as i32,
            },
            extent: vk::Extent2D {
                width: sw,
                height: sh,
            },
        };
        let vp = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: w as f32,
            height: h as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let rp = RenderPassCtx {
            device: d,
            cache: &self.rp_cache,
        };
        let push_bytes = f32x8_to_bytes(push);
        rp.begin(
            cmd,
            view,
            format,
            fb_extent,
            render_area,
            load_op,
            clear_val,
        )?;
        if sw > 0 && sh > 0 {
            // SAFETY: recording buffer of this device inside the live render pass; pipeline, post layout and set are live;
            // the 32-byte push matches the post layout's fragment range; stack structs outlive the calls.
            unsafe {
                d.cmd_set_viewport(cmd, 0, &[vp]);
                d.cmd_set_scissor(cmd, 0, &[scissor]);
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.post_pipe_layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_push_constants(
                    cmd,
                    self.post_pipe_layout,
                    vk::ShaderStageFlags::FRAGMENT,
                    0,
                    &push_bytes,
                );
                d.cmd_draw(cmd, 3, 1, 0, 0);
            }
        }
        rp.end(cmd);
        Ok(())
    }

    fn create_vk_surface(&self, source: VulkanSurfaceSource) -> Result<vk::SurfaceKHR, FfiError> {
        let created = match source {
            VulkanSurfaceSource::Native(NativeSurface::Xlib { display, window })
                if display != 0 && window != 0 =>
            {
                if let Some(x) = self.xlib.as_ref() {
                    let ci = vk::XlibSurfaceCreateInfoKHR::default()
                        .dpy(ptr::with_exposed_provenance_mut(display))
                        .window(window as vk::Window);
                    // SAFETY: caller-owned live Display* and Window (NativeSurface contract); stack create-info.
                    Some(unsafe { x.create_xlib_surface(&ci, None) })
                } else if let Some(xcb) = self.xcb.as_ref() {
                    // Fallback when a driver exposes `VK_KHR_xcb_surface` without `VK_KHR_xlib_surface`.
                    let conn = xlib_display_to_xcb_connection(display)?;
                    let win = u32::try_from(window)
                        .map_err(|_| FfiError::Backend("X11 window id exceeds xcb_window_t"))?;
                    let ci = vk::XcbSurfaceCreateInfoKHR::default()
                        .connection(conn)
                        .window(win);
                    // SAFETY: caller-owned Display* owns `conn` (`XGetXCBConnection`); stack create-info.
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
                    // SAFETY: caller-owned live wl_display* and wl_surface* (NativeSurface contract); stack create-info.
                    unsafe { wl.create_wayland_surface(&ci, None) }
                })
            }
            _ => None,
        };
        let res = created.ok_or(FfiError::Backend("null or unsupported native surface"))?;
        vk_res("vkCreate*SurfaceKHR", res)
    }

    fn attach_surface_source(
        &mut self,
        source: VulkanSurfaceSource,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(), FfiError> {
        self.detach_surface();
        let (Some(wsi), true) = (self.wsi.clone(), self.sc.is_some()) else {
            return Err(FfiError::Backend(
                "VK_KHR_surface / VK_KHR_swapchain unavailable",
            ));
        };
        let handle = self.create_vk_surface(source)?;
        self.swapchain = Some(Swapchain {
            source: Some(source),
            surface: handle,
            requested: [width, height],
            transparent,
            recheck_frames: FIXED_EXTENT_RECHECK_BUDGET,
            ..Swapchain::default()
        });
        // SAFETY: live physical device, queue family index and surface.
        let supported =
            unsafe { wsi.get_physical_device_surface_support(self.phys, self.family, handle) };
        let built = match supported {
            Ok(true) => self.rebuild_swapchain(),
            _ => Err(FfiError::Backend(
                "queue family cannot present to this surface",
            )),
        };
        if built.is_err() {
            self.detach_surface();
        }
        built
    }

    /// Creates a surface for `surface` and a swapchain sized `width` x `height` (or the window's extent).
    /// Null handles, platforms without a loaded `VK_KHR_*_surface`, and queues that cannot present are errors.
    pub fn attach_surface(
        &mut self,
        surface: NativeSurface,
        width: u32,
        height: u32,
    ) -> Result<(), FfiError> {
        self.attach_surface_with_alpha(surface, width, height, false)
    }

    /// Like [`Self::attach_surface`], selecting transparent `composite_alpha` when `transparent` is `true`.
    pub fn attach_surface_with_alpha(
        &mut self,
        surface: NativeSurface,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(), FfiError> {
        self.attach_surface_source(
            VulkanSurfaceSource::Native(surface),
            width,
            height,
            transparent,
        )
    }

    /// Attaches a `VK_KHR_xcb_surface` from a caller-owned `xcb_connection_t*` and `xcb_window_t`.
    pub fn attach_xcb_surface(
        &mut self,
        connection: usize,
        window: u32,
        width: u32,
        height: u32,
    ) -> Result<(), FfiError> {
        self.attach_xcb_surface_with_alpha(connection, window, width, height, false)
    }

    /// Like [`Self::attach_xcb_surface`], selecting transparent `composite_alpha` when `transparent` is `true`.
    pub fn attach_xcb_surface_with_alpha(
        &mut self,
        connection: usize,
        window: u32,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(), FfiError> {
        if width == 0 || height == 0 {
            return Err(FfiError::InvalidDimensions { width, height });
        }
        self.attach_surface_source(
            VulkanSurfaceSource::Xcb { connection, window },
            width,
            height,
            transparent,
        )
    }

    /// Toggles transparent swapchain compositing on an attached surface (rebuilds on next frame).
    pub fn set_surface_transparent(&mut self, transparent: bool) -> Result<(), FfiError> {
        if let Some(s) = self.swapchain.as_mut()
            && s.transparent != transparent
        {
            s.transparent = transparent;
            s.dirty = true;
            self.ages.invalidate();
        }
        Ok(())
    }

    /// Destroys the swapchain and surface; later frames render offscreen.
    /// If a fence timed out without driver-confirmed device loss, deliberately leaks the swapchain
    /// and surface handles rather than destroying potentially in-use objects (`VUID-05149`) or
    /// deferring destruction past native X11/Wayland display teardown.
    pub fn detach_surface(&mut self) {
        let (Some(mut s), Some(sc), Some(wsi), Ok(d)) = (
            self.swapchain.take(),
            self.sc.clone(),
            self.wsi.clone(),
            self.dev().cloned(),
        ) else {
            return;
        };
        let idle_state = self.wait_device_idle_for_teardown(&d);
        self.ages.reset(1, self.post.extent);
        if idle_state == TeardownIdleState::TimedOutInFlight {
            return;
        }
        self.release_swapchain_images(&d, &mut s);
        // SAFETY: both handles belong to this device / instance, are idle (or driver confirmed lost),
        // and are destroyed once (swapchain first).
        unsafe {
            if !s.handle.is_null() {
                sc.destroy_swapchain(s.handle, None);
            }
            if !s.surface.is_null() {
                wsi.destroy_surface(s.surface, None);
            }
        }
    }

    /// Whether a frame has bloomed (bloom levels are created on the first blooming frame).
    #[must_use]
    pub fn bloom_allocated(&self) -> bool {
        !self.post.bloom[0].image.is_null()
    }
    /// How many times the offscreen output image was created, its size-classed capacity, and the post-set generation.
    #[must_use]
    pub const fn post_output_recreates(&self) -> u64 {
        self.post.output_recreates
    }
    #[must_use]
    pub const fn post_output_cap(&self) -> [u32; 2] {
        self.post.cap
    }
    #[must_use]
    pub const fn post_generation(&self) -> u64 {
        self.post.generation
    }

    /// Takes every free swapchain image and keeps it, as a compositor does for a hidden window.
    /// The images come back with the next swapchain rebuild. For tests only.
    #[doc(hidden)]
    pub fn hold_swapchain_images(&mut self) -> Result<u32, FfiError> {
        self.finish()?;
        let d = self.dev()?.clone();
        let (Some(sc), Some(s)) = (self.sc.clone(), self.swapchain.as_ref()) else {
            return Ok(0);
        };
        // SAFETY: stack create-info on the live device.
        let fence = vk_res("vkCreateFence", unsafe {
            d.create_fence(&vk::FenceCreateInfo::default(), None)
        })?;
        let timeout = self.fence_timeout_ns();
        let mut held = 0;
        // SAFETY: live swapchain; `fence` is unsignalled before each acquire and waited on after it.
        unsafe {
            while sc
                .acquire_next_image(s.handle, 50_000_000, vk::Semaphore::null(), fence)
                .is_ok()
            {
                held += 1;
                if self
                    .device_loss
                    .check_fence_wait(d.wait_for_fences(&[fence], true, timeout))
                    .is_err()
                {
                    break;
                }
                let _ = d.reset_fences(&[fence]);
            }
            d.destroy_fence(fence, None);
        }
        Ok(held)
    }

    #[must_use]
    pub fn swapchain_status(&self) -> Option<SwapchainStatus> {
        self.swapchain.as_ref().map(|s| SwapchainStatus {
            extent: s.extent,
            format: s.format.as_raw() as u32,
            image_count: s.images.len(),
            presents: s.presents,
            rebuilds: s.rebuilds,
        })
    }

    fn release_swapchain_images(&self, d: &ash::Device, s: &mut Swapchain) {
        let mut cache = self.rp_cache.borrow_mut();
        // SAFETY: views and semaphores belong to this device, are idle (callers wait idle), and are destroyed once.
        unsafe {
            for (_, view, sem) in s.images.drain(..) {
                cache.destroy_view_fbs(d, view);
                d.destroy_image_view(view, None);
                if !sem.is_null() {
                    d.destroy_semaphore(sem, None);
                }
            }
            for a in s.acquire {
                if !a.is_null() {
                    d.destroy_semaphore(a, None);
                }
            }
        }
        s.acquire = [vk::Semaphore::null(); FRAMES_IN_FLIGHT];
    }

    fn semaphore(&self, d: &ash::Device) -> Result<vk::Semaphore, FfiError> {
        let sci = vk::SemaphoreCreateInfo::default();
        // SAFETY: stack create-info on live `d`.
        vk_res("vkCreateSemaphore", unsafe {
            d.create_semaphore(&sci, None)
        })
    }

    /// Destroys the lost swapchain and `VkSurfaceKHR` (in Vulkan spec order) and recreates a fresh
    /// `VkSurfaceKHR` from the retained native window handle without tearing down [`VulkanDevice`].
    fn recreate_surface(
        &mut self,
        d: &ash::Device,
        wsi: &ash::khr::surface::Instance,
        sc: &ash::khr::swapchain::Device,
        s: &mut Swapchain,
    ) -> Result<(), FfiError> {
        self.wait_device_idle_bounded(d)?;
        self.release_swapchain_images(d, s);
        let old_sc = core::mem::take(&mut s.handle);
        let old_surf = core::mem::take(&mut s.surface);
        // SAFETY: swapchain is destroyed before its surface (VUID-vkDestroySurfaceKHR-surface-01266).
        unsafe {
            if !old_sc.is_null() {
                sc.destroy_swapchain(old_sc, None);
            }
            if !old_surf.is_null() {
                wsi.destroy_surface(old_surf, None);
            }
        }
        let source = s.source.ok_or(FfiError::Backend(
            "missing native surface handle for recovery",
        ))?;
        let new_surface = self.create_vk_surface(source)?;
        // SAFETY: live physical device, queue family, and newly created surface.
        let r =
            unsafe { wsi.get_physical_device_surface_support(self.phys, self.family, new_surface) };
        match r {
            Ok(true) => {
                s.surface = new_surface;
                s.surface_lost = false;
                Ok(())
            }
            Ok(false) => {
                // SAFETY: fresh surface has no child swapchain; destroy on validation failure.
                unsafe { wsi.destroy_surface(new_surface, None) };
                Err(FfiError::Backend(
                    "queue family cannot present to recreated surface",
                ))
            }
            Err(res) => {
                // SAFETY: fresh surface has no child swapchain; destroy on validation failure.
                unsafe { wsi.destroy_surface(new_surface, None) };
                Err(self
                    .device_loss
                    .record_vk_err("vkGetPhysicalDeviceSurfaceSupportKHR", res))
            }
        }
    }

    fn rebuild_swapchain(&mut self) -> Result<(), FfiError> {
        let (Some(wsi), Some(sc), Some(mut s)) =
            (self.wsi.clone(), self.sc.clone(), self.swapchain.take())
        else {
            return Ok(());
        };
        let built = self.build_swapchain(&wsi, &sc, &mut s);
        self.ages.reset(s.images.len() + 1, self.post.extent);
        self.swapchain = Some(s);
        built
    }

    /// The surface's capabilities and the extent a swapchain built now gets: the window's, or `requested` clamped
    /// when the surface leaves it to the swapchain.
    fn surface_extent(
        &self,
        wsi: &ash::khr::surface::Instance,
        s: &Swapchain,
    ) -> Result<(vk::SurfaceCapabilitiesKHR, [u32; 2]), FfiError> {
        // SAFETY: live physical device and surface.
        let caps = self
            .device_loss
            .check_vk_result("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", unsafe {
                wsi.get_physical_device_surface_capabilities(self.phys, s.surface)
            })?;
        let (cur, lo, hi) = (
            caps.current_extent,
            caps.min_image_extent,
            caps.max_image_extent,
        );
        let extent = if cur.width == u32::MAX {
            [
                s.requested[0].clamp(lo.width, hi.width.max(lo.width)),
                s.requested[1].clamp(lo.height, hi.height.max(lo.height)),
            ]
        } else {
            [cur.width, cur.height]
        };
        Ok((caps, extent))
    }

    /// Recreates the swapchain transactionally from the surface capabilities: UNORM BGRA/RGBA when
    /// offered, MAILBOX else FIFO, the window's extent (or `requested`). A zero extent (minimised)
    /// leaves no swapchain. Images are not clipped: a partial present keeps every pixel it does not
    /// redraw, covered or not.
    ///
    /// Fallible surface/format queries run BEFORE releasing old image views/semaphores so a failed
    /// query leaves an existing swapchain intact. Once `oldSwapchain` is retired, the replacement
    /// swapchain + acquire semaphores + image views + render-done semaphores are constructed into a
    /// staged bundle and only committed once complete (cleaning up any partial allocations and
    /// leaving `s.handle = VK_NULL_HANDLE` on error so `vkAcquireNextImageKHR` can never observe
    /// null semaphores / `VUID-01780`).
    fn build_swapchain(
        &mut self,
        wsi: &ash::khr::surface::Instance,
        sc: &ash::khr::swapchain::Device,
        s: &mut Swapchain,
    ) -> Result<(), FfiError> {
        let d = self.dev()?.clone();
        for attempt in 0..2 {
            if s.surface_lost || s.surface.is_null() {
                self.recreate_surface(&d, wsi, sc, s)?;
            }
            let (caps, extent) = match self.surface_extent(wsi, s) {
                Ok(v) => v,
                Err(FfiError::Vulkan {
                    result: VK_ERROR_SURFACE_LOST_KHR,
                    ..
                }) if attempt == 0 => {
                    s.surface_lost = true;
                    continue;
                }
                Err(e) => return Err(e),
            };
            // SAFETY: live physical device and surface.
            let formats = unsafe { wsi.get_physical_device_surface_formats(self.phys, s.surface) }
                .unwrap_or_default();
            // SAFETY: live physical device and surface.
            let modes =
                unsafe { wsi.get_physical_device_surface_present_modes(self.phys, s.surface) }
                    .unwrap_or_default();
            let fmt = formats
                .iter()
                .find(|f| {
                    matches!(
                        f.format,
                        vk::Format::B8G8R8A8_UNORM | vk::Format::R8G8B8A8_UNORM
                    ) && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
                })
                .or(formats.first())
                .copied()
                .ok_or(FfiError::Backend("surface reports no formats"))?;
            // All fallible surface/format queries succeeded; now drain the device and retire the
            // old generation atomically before invoking `vkCreateSwapchainKHR`.
            self.wait_device_idle_bounded(&d)?;
            self.release_swapchain_images(&d, s);
            let mut old = core::mem::take(&mut s.handle);
            s.extent = extent;
            let composite_alpha =
                pick_composite_alpha(caps.supported_composite_alpha, s.transparent);
            let mut cfg = choose_swapchain_config(&caps, &modes, false);
            let created = if extent.contains(&0) {
                Ok(vk::SwapchainKHR::null())
            } else {
                let make_ci = |c: SwapchainCreateConfig, old_sc: vk::SwapchainKHR| {
                    vk::SwapchainCreateInfoKHR::default()
                        .surface(s.surface)
                        .min_image_count(c.min_image_count)
                        .image_format(fmt.format)
                        .image_color_space(fmt.color_space)
                        .image_extent(vk::Extent2D {
                            width: extent[0],
                            height: extent[1],
                        })
                        .image_array_layers(1)
                        .image_usage(c.image_usage)
                        .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .pre_transform(caps.current_transform)
                        .composite_alpha(composite_alpha)
                        .present_mode(c.present_mode)
                        .clipped(c.clipped)
                        .old_swapchain(old_sc)
                };
                let ci = make_ci(cfg, old);
                // SAFETY: stack create-info naming the live surface and the retired swapchain.
                let first = unsafe { sc.create_swapchain(&ci, None) };
                if !old.is_null() {
                    // SAFETY: `vkCreateSwapchainKHR` retires `old` even on failure; device is idle.
                    unsafe { sc.destroy_swapchain(old, None) };
                    old = vk::SwapchainKHR::null();
                }
                match first {
                    Err(vk::Result::ERROR_INITIALIZATION_FAILED) => {
                        cfg = choose_swapchain_config(&caps, &modes, true);
                        let retry_ci = make_ci(cfg, vk::SwapchainKHR::null());
                        // SAFETY: stack create-info naming the live surface; retired `old` was already destroyed.
                        unsafe { sc.create_swapchain(&retry_ci, None) }
                    }
                    other => other,
                }
            };
            if !old.is_null() {
                // SAFETY: the retired swapchain is idle (device waited) and destroyed once.
                unsafe { sc.destroy_swapchain(old, None) };
            }
            let handle = match created {
                Ok(h) => h,
                Err(r) => match classify_swapchain_create_error(r, attempt) {
                    SwapchainCreateRecovery::RetryRecreateSurface => {
                        s.surface_lost = true;
                        s.dirty = true;
                        continue;
                    }
                    SwapchainCreateRecovery::RetryRequeryCapabilities => {
                        s.dirty = true;
                        continue;
                    }
                    SwapchainCreateRecovery::Fail => {
                        s.dirty = true;
                        return Err(self.device_loss.record_vk_err("vkCreateSwapchainKHR", r));
                    }
                },
            };
            if handle.is_null() {
                s.dirty = false;
                apply_built_swapchain_extent(s, caps.current_extent.width, extent);
                return Ok(());
            }
            // Stage every semaphore, image, and image view BEFORE publishing `s.handle` so any
            // allocation error rolls back cleanly and leaves `s.handle == VK_NULL_HANDLE`.
            let mut staged_acquire = [vk::Semaphore::null(); FRAMES_IN_FLIGHT];
            let mut staged_images: Vec<(vk::Image, vk::ImageView, vk::Semaphore)> = Vec::new();
            let staged_res = (|| -> Result<(), FfiError> {
                for a in &mut staged_acquire {
                    *a = self.semaphore(&d)?;
                }
                // SAFETY: `handle` is a newly created live swapchain on `d`.
                let images = self
                    .device_loss
                    .check_vk_result("vkGetSwapchainImagesKHR", unsafe {
                        sc.get_swapchain_images(handle)
                    })?;
                if images.is_empty() {
                    return Err(FfiError::Backend("swapchain returned no images"));
                }
                staged_images.reserve(images.len());
                for image in images {
                    let view = self.image_view(&d, image, fmt.format)?;
                    let done = match self.semaphore(&d) {
                        Ok(sem) => sem,
                        Err(e) => {
                            // SAFETY: `view` was just created on `d` and never used.
                            unsafe { d.destroy_image_view(view, None) };
                            return Err(e);
                        }
                    };
                    staged_images.push((image, view, done));
                }
                Ok(())
            })();
            if let Err(e) = staged_res {
                // Roll back all partial allocations and destroy `handle`; `s.handle` stays null.
                // SAFETY: staged handles belong to `d` and were never submitted to any queue.
                unsafe {
                    for (_, view, sem) in staged_images.drain(..) {
                        if !view.is_null() {
                            d.destroy_image_view(view, None);
                        }
                        if !sem.is_null() {
                            d.destroy_semaphore(sem, None);
                        }
                    }
                    for a in staged_acquire {
                        if !a.is_null() {
                            d.destroy_semaphore(a, None);
                        }
                    }
                    sc.destroy_swapchain(handle, None);
                }
                s.handle = vk::SwapchainKHR::null();
                s.dirty = true;
                return Err(e);
            }
            // Commit the complete, validated generation atomically.
            s.handle = handle;
            s.format = fmt.format;
            s.srgb_hw = matches!(
                fmt.format,
                vk::Format::R8G8B8A8_SRGB | vk::Format::B8G8R8A8_SRGB
            );
            s.copy_dst = cfg.copy_dst();
            s.composite_alpha = composite_alpha;
            s.present_mode = cfg.present_mode;
            s.rebuilds += 1;
            s.acquire = staged_acquire;
            s.images = staged_images;
            s.dirty = false;
            apply_built_swapchain_extent(s, caps.current_extent.width, extent);
            return Ok(());
        }
        Err(vk_err(
            "vkCreateSwapchainKHR",
            vk::Result::ERROR_SURFACE_LOST_KHR,
        ))
    }

    fn queue_present(
        &mut self,
        index: u32,
        wait: vk::Semaphore,
    ) -> Result<morf_hal_core::PresentOutcome, FfiError> {
        let (Some(sc), Some(s)) = (self.sc.as_ref(), self.swapchain.as_mut()) else {
            return Ok(morf_hal_core::PresentOutcome::Shown);
        };
        let wait_sems = [wait];
        let swapchains = [s.handle];
        let indices = [index];
        let info = vk::PresentInfoKHR::default()
            .wait_semaphores(&wait_sems)
            .swapchains(&swapchains)
            .image_indices(&indices);
        let hook = self.stage_hook.clone();
        // SAFETY: `index` was acquired this frame and `wait` is signalled by the completed submit; stack info.
        let res = morf_hal_core::with_hal_stage(
            hook.as_deref(),
            morf_hal_core::HalWatchdogStage::Present,
            || unsafe { sc.queue_present(self.queue, &info) },
        );
        apply_queue_present_result(s, &self.device_loss, res)
    }

    /// Copies `image` (resting in `COLOR_ATTACHMENT_OPTIMAL`) back as `bpp`-byte texels, row-major.
    fn read_image(
        &mut self,
        image: vk::Image,
        [w, h]: [u32; 2],
        bpp: usize,
    ) -> Result<Vec<u8>, FfiError> {
        self.finish()?;
        let len = (w as usize).saturating_mul(h as usize).saturating_mul(bpp);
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
                image,
                [
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                ],
                [
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    vk::AccessFlags::TRANSFER_READ,
                ],
                [
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::TRANSFER,
                ],
            );
            let region = vk::BufferImageCopy::default()
                .buffer_offset(st.atlas_offset as u64)
                .image_subresource(COLOR_LAYERS)
                .image_extent(vk::Extent3D {
                    width: w,
                    height: h,
                    depth: 1,
                });
            // SAFETY: recording buffer; image in TRANSFER_SRC layout; `len` bytes fit after `atlas_offset` (checked).
            unsafe {
                d.cmd_copy_image_to_buffer(
                    cmd,
                    image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    st.buffer,
                    &[region],
                );
            }
            let host = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ);
            // SAFETY: recording buffer; one stack memory barrier making the copy host-visible.
            unsafe {
                d.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::HOST,
                    vk::DependencyFlags::empty(),
                    &[host],
                    &[],
                    &[],
                );
            }
            image_barrier(
                d,
                cmd,
                image,
                [
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                ],
                [
                    vk::AccessFlags::TRANSFER_READ,
                    vk::AccessFlags::COLOR_ATTACHMENT_READ
                        | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                ],
                [
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                ],
            );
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
        let Some((extent, img)) = self.target else {
            return Err(FfiError::Backend("no render target yet"));
        };
        if self.fresh_target {
            return Err(FfiError::Backend("render target has not been rendered yet"));
        }
        if self.target_format == TARGET_FORMAT {
            return Ok(self
                .read_image(img.image, extent, 8)?
                .as_chunks::<8>()
                .0
                .iter()
                .map(|t| {
                    [0, 1, 2, 3].map(|i| f16_to_f32(u16::from_le_bytes([t[2 * i], t[2 * i + 1]])))
                })
                .collect());
        }
        // The sRGB format stores the encoded linear premultiplied colour; alpha is stored linearly.
        let lut: [f32; 256] = core::array::from_fn(|b| {
            let c = b as f32 / 255.0;
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        let order = if self.target_format == vk::Format::B8G8R8A8_SRGB {
            [2, 1, 0]
        } else {
            [0, 1, 2]
        };
        Ok(self
            .read_image(img.image, extent, 4)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|t| {
                let [r, g, b] = order.map(|i| lut[usize::from(t[i])]);
                [r, g, b, f32::from(t[3]) / 255.0]
            })
            .collect())
    }

    /// Copies the last offscreen present output back as RGBA8 (sRGB-encoded, straight alpha).
    pub fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
        if !self.post.presented {
            return Err(FfiError::Backend(
                "no offscreen present since the last resize",
            ));
        }
        self.read_image(self.post.output.image, self.post.extent, 4)
    }
}

impl morf_hal_core::GpuDevice for VulkanDevice {
    morf_hal_core::forward_device_methods!();

    fn limits(&self) -> morf_hal_core::GpuLimits {
        morf_hal_core::GpuLimits {
            max_texture_dim_2d: self.max_image_dimension2_d,
        }
    }

    fn set_stage_hook(&mut self, hook: Option<Arc<dyn morf_hal_core::HalStageHook>>) {
        self.stage_hook = hook;
    }

    fn warm_shaders(&mut self, shaders: &[GpuShader<'_>]) -> Result<(), FfiError> {
        let pairs: Vec<(u64, &[u32])> = shaders
            .iter()
            .filter(|s| !s.spirv.is_empty())
            .map(|s| (s.id, s.spirv))
            .collect();
        Self::warm_shaders(self, &pairs)
    }

    fn ring_slot_mut(
        &mut self,
        len: usize,
        slot: usize,
        atlas_bytes: usize,
    ) -> Result<&mut [u8], FfiError> {
        Self::ring_slot_mut_with_atlas(self, len, slot, atlas_bytes)
    }

    fn execute_frame(
        &mut self,
        frame: &morf_hal_core::FrameExecDesc<'_, '_>,
    ) -> Result<DispatchStats, FfiError> {
        Self::execute_effects(
            self,
            frame.stream,
            frame.ssbo,
            frame.record_copies,
            frame.atlas,
            frame.clear_color,
            frame.viewport,
            frame.hdr_peak,
            frame.damage,
            frame.shaders,
            frame.fx,
        )
    }

    fn read_target_linear(&mut self, _viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
        Self::read_target_linear(self)
    }

    fn register_compute_pipeline(
        &mut self,
        desc: morf_hal_core::ComputePipelineDesc,
    ) -> Result<(), FfiError> {
        if desc.spirv.is_empty() {
            return Err(FfiError::Backend("compute pipeline missing SPIR-V payload"));
        }
        Self::register_compute_pipeline(self, desc)
    }

    fn queue_compute_op(&mut self, op: morf_hal_core::ComputeOp) -> Result<(), FfiError> {
        if let morf_hal_core::ComputeOp::RegisterPipeline(ref desc) = op
            && desc.spirv.is_empty()
        {
            return Err(FfiError::Backend("compute pipeline missing SPIR-V payload"));
        }
        Self::queue_compute_op(self, op)
    }

    fn execute_compute_ops(
        &mut self,
        ops: Vec<morf_hal_core::ComputeOp>,
    ) -> Result<Option<u64>, FfiError> {
        for op in &ops {
            if let morf_hal_core::ComputeOp::RegisterPipeline(desc) = op
                && desc.spirv.is_empty()
            {
                return Err(FfiError::Backend("compute pipeline missing SPIR-V payload"));
            }
        }
        Self::execute_compute_ops(self, ops)
    }
}

impl Drop for VulkanDevice {
    fn drop(&mut self) {
        self.detach_surface();
        // Drain any remaining offscreen in-flight fences with a bounded timeout before taking
        // `self.device`. If a fence timed out without driver-confirmed `VK_ERROR_DEVICE_LOST`,
        // deliberately leak this retired Vulkan generation (device, instance, swapchain/surface,
        // and `libvulkan`) so in-use GPU objects are never destroyed (`VUID-05149`) and no
        // background thread can outlive native display teardown or plugin `.so` unload.
        if !self.device_loss.is_lost() {
            let _ = self.finish();
        }
        if self.device_loss.should_leak_on_teardown() {
            eprintln!(
                "[morf-hal-vulkan] fence timed out without driver-confirmed DEVICE_LOST; \
                 retaining retired Vulkan generation to avoid destroying in-flight GPU resources"
            );
            core::mem::forget(self._entry.take());
            return;
        }
        if let Some(d) = self.device.take() {
            let pipes = [
                self.glyph_bake_pipe,
                self.stroke_cov_pipe,
                self.post_pipes[0],
                self.post_pipes[1],
                self.post_pipes[2],
            ]
            .into_iter()
            .chain(self.post.present_pipes.iter().map(|&(_, p)| p))
            .chain(
                self.quad_pipes
                    .iter()
                    .chain(&self.stroke_pipes)
                    .map(|&(_, _, p)| p),
            )
            .chain(self.blended_pipes.iter().map(|s| s.5))
            .chain(self.effect_shaders.iter().map(|s| s.2));
            if !self.device_loss.is_lost() {
                self.save_pipeline_cache(&d, true);
                // SAFETY: every handle below was created on `d`, is destroyed exactly once, and the device is idle.
                unsafe {
                    let _ = self
                        .device_loss
                        .check_vk_result("vkDeviceWaitIdle", d.device_wait_idle());
                }
            }
            if let Some(mut comp) = self.compute.take() {
                comp.destroy(self, &d);
            }
            #[cfg(feature = "scene3d")]
            if let Some(mut s3d) = self.scene3d.take() {
                s3d.destroy(self, &d);
            }
            // SAFETY: every handle below was created on `d`, is destroyed exactly once, and the device is idle (or driver confirmed lost).
            unsafe {
                for p in pipes {
                    if !p.is_null() {
                        d.destroy_pipeline(p, None);
                    }
                }
                if !self.pipeline_cache.is_null() {
                    d.destroy_pipeline_cache(self.pipeline_cache, None);
                }
                for l in [self.layout, self.post_pipe_layout] {
                    if !l.is_null() {
                        d.destroy_pipeline_layout(l, None);
                    }
                }
                for m in self
                    .modules
                    .into_iter()
                    .chain(self.shader_modules.iter().map(|s| s.1))
                    .chain(self.effect_shaders.iter().map(|s| s.1))
                {
                    if !m.is_null() {
                        d.destroy_shader_module(m, None);
                    }
                }
                if !self.pool_desc.is_null() {
                    d.destroy_descriptor_pool(self.pool_desc, None);
                }
                for l in [self.set_layout, self.post_set_layout] {
                    if !l.is_null() {
                        d.destroy_descriptor_set_layout(l, None);
                    }
                }
                if !self.sampler.is_null() {
                    d.destroy_sampler(self.sampler, None);
                }
            }
            let mut fx_pools = core::mem::take(&mut self.fx_pools);
            for pool in &mut fx_pools {
                pool.destroy(&d, |img| self.destroy_image(&d, img));
            }
            let post = self.post.bloom.into_iter().chain([
                self.post.output,
                self.blur.1,
                self.glyph_atlas,
            ]);
            for img in self.dummies.into_iter().chain(post) {
                self.destroy_image(&d, img);
            }
            for img in core::mem::take(&mut self.atlases)
                .into_iter()
                .map(|a| a.1)
                .chain(
                    core::mem::take(&mut self.graveyard)
                        .into_iter()
                        .map(|g| g.1),
                )
            {
                self.destroy_image(&d, img);
            }
            if let Some((_, img)) = self.target.take() {
                self.destroy_image(&d, img);
            }
            if let Some((_, img)) = self.grown_from.take() {
                self.destroy_image(&d, img);
            }
            self.rp_cache.borrow_mut().destroy_all(&d);
            for m in core::mem::take(&mut self.recycled.spare) {
                // SAFETY: spare blocks back no image (in-use pooled images freed theirs above); each is freed once.
                unsafe { d.free_memory(m, None) };
            }
            self.destroy_staging(&d);
            for (_, buf) in core::mem::take(&mut self.retired_buffers) {
                self.destroy_buffer(&d, buf);
            }
            for (old_buf, _, _) in core::mem::take(&mut self.pending_record_grows) {
                self.destroy_buffer(&d, old_buf);
            }
            let recs = core::mem::take(&mut self.records_buf);
            self.destroy_buffer(&d, recs);
            // SAFETY: as above; destroying the pool frees its command buffers.
            unsafe {
                for fence in [self.fence]
                    .into_iter()
                    .chain(self.slots.iter().map(|s| s.fence))
                {
                    if !fence.is_null() {
                        d.destroy_fence(fence, None);
                    }
                }
                if !self.timer.0.is_null() {
                    d.destroy_query_pool(self.timer.0, None);
                }
                if !self.pool.is_null() {
                    d.destroy_command_pool(self.pool, None);
                }
                // SAFETY: the device has no live children left; the instance outlives it and is destroyed last.
                d.destroy_device(None);
            }
        }
        // SAFETY: the instance was created by `self._entry` and all its children are gone.
        // `_entry` drops right after `Drop::drop` returns, unloading `libvulkan.so.1` last.
        unsafe { self.instance.destroy_instance(None) };
    }
}

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: core::ffi::c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> core::ffi::c_int;
}

const DLOPEN_RTLD_NOW_LOCAL: core::ffi::c_int = 0x2; // Linux glibc: RTLD_NOW (0x2) | RTLD_LOCAL (0x0)

fn xlib_display_to_xcb_connection(display: usize) -> Result<*mut vk::xcb_connection_t, FfiError> {
    // SAFETY: loads system libX11-xcb with RTLD_NOW | RTLD_LOCAL to query `XGetXCBConnection` for a live `Display*`.
    let lib = unsafe { dlopen(c"libX11-xcb.so.1".as_ptr(), DLOPEN_RTLD_NOW_LOCAL) };
    if lib.is_null() {
        return Err(FfiError::Backend(
            "libX11-xcb.so.1 unavailable for VK_KHR_xcb_surface fallback",
        ));
    }
    // SAFETY: `lib` is a live dlopen handle; constant symbol name.
    let sym = unsafe { dlsym(lib, c"XGetXCBConnection".as_ptr()) };
    if sym.is_null() {
        // SAFETY: `lib` came from dlopen above and is closed once.
        unsafe {
            let _ = dlclose(lib);
        }
        return Err(FfiError::Backend("XGetXCBConnection missing"));
    }
    // SAFETY: `XGetXCBConnection` takes `Display*` and returns its owned `xcb_connection_t*`.
    let conn = unsafe {
        let f: unsafe extern "C" fn(*mut c_void) -> *mut vk::xcb_connection_t =
            core::mem::transmute(sym);
        f(ptr::with_exposed_provenance_mut(display))
    };
    // SAFETY: `lib` refcount balances the `dlopen` above; `conn` is owned by the caller's live `Display*`.
    unsafe {
        let _ = dlclose(lib);
    }
    if conn.is_null() {
        Err(FfiError::Backend("XGetXCBConnection returned null"))
    } else {
        Ok(conn)
    }
}

/// Records MORF commands into a Vulkan command buffer: Vulkan 1.1 `VkRenderPass` into the target,
/// ring uploads into the mapped staging buffer, and atlas rects via `vkCmdCopyBufferToImage`.
pub struct VulkanFfiExecutor<'a> {
    cmd: vk::CommandBuffer,
    device: &'a ash::Device,
    rp: Option<RenderPassCtx<'a>>,
    pipelines: &'a [vk::Pipeline],
    blend_pipes: &'a [morf_hal_core::BlendEntry<vk::Pipeline>],
    bindings: VulkanBindings,
    staging: VulkanStaging,
    atlases: &'a [(AtlasTextureDesc, VulkanImage)],
    target: VulkanTarget,
    target_format: vk::Format,
    target_fb_extent: [u32; 2],
    atlas_cursor: usize,
    pass_extent: [u32; 2],
    in_pass: bool,
    bound: bool,
    /// Currently bound pipeline in `cmd`, active quad/shader pipeline, and optional 2nd-pass Multiply pipeline.
    cur_pipe: vk::Pipeline,
    active_pipe: vk::Pipeline,
    multiply_pass2: vk::Pipeline,
    set_bound: vk::DescriptorSet,
    coverage_set: vk::DescriptorSet,
    /// Active target origin in root framebuffer pixels (`ZERO` on main target, layer rect origin inside a nested layer).
    origin: LayerOrigin,
    /// The last scissor set (layers, backdrops, and union strokes restore it after their passes); scratch resources.
    scissor: vk::Rect2D,
    stroke: Option<VulkanStroke>,
    glyph_bake: Option<(VulkanImage, vk::Pipeline, u32, u32, bool)>,
    /// Active pooled layer stack: `(pool_idx, descriptor, saved_parent)`.
    layers: Vec<(usize, crate::GpuLayer, fx::SavedTarget)>,
    /// Borrowed per-frame pooled layer & effect runner.
    vfx: Option<fx::VulkanFx<'a>>,
    /// Dirty tile rects to clear to transparent `[0, 0, 0, 0]` via `vkCmdClearAttachments` on `LOAD_OP_LOAD` passes.
    clear_tiles: &'a [[u32; 4]],
}

impl core::fmt::Debug for VulkanFfiExecutor<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VulkanFfiExecutor")
            .field("cmd", &self.cmd)
            .field("target", &self.target)
            .field("pass_extent", &self.pass_extent)
            .field("in_pass", &self.in_pass)
            .field("bound", &self.bound)
            .finish_non_exhaustive()
    }
}

impl<'a> VulkanFfiExecutor<'a> {
    /// # Safety
    /// `cmd` must be recording on `device` owning every handle passed; `staging.ptr` must map
    /// `staging.capacity` writable bytes; `bindings` must hold the pipelines' layout and a set updated
    /// for this frame; atlas images must rest in `SHADER_READ_ONLY_OPTIMAL` and the target in
    /// `COLOR_ATTACHMENT_OPTIMAL`.
    #[must_use]
    pub unsafe fn new(
        cmd: vk::CommandBuffer,
        device: &'a ash::Device,
        pipelines: &'a [vk::Pipeline],
        bindings: VulkanBindings,
        staging: VulkanStaging,
        atlases: &'a [(AtlasTextureDesc, VulkanImage)],
        target: VulkanTarget,
    ) -> Self {
        Self {
            cmd,
            device,
            rp: None,
            pipelines,
            blend_pipes: &[],
            bindings,
            staging,
            atlases,
            target,
            target_format: TARGET_FORMAT,
            target_fb_extent: target.extent,
            atlas_cursor: staging.atlas_offset,
            pass_extent: [0; 2],
            in_pass: false,
            bound: false,
            cur_pipe: vk::Pipeline::null(),
            active_pipe: vk::Pipeline::null(),
            multiply_pass2: vk::Pipeline::null(),
            set_bound: vk::DescriptorSet::null(),
            coverage_set: bindings.set,
            origin: LayerOrigin::ZERO,
            scissor: vk::Rect2D::default(),
            stroke: None,
            glyph_bake: None,
            layers: Vec::new(),
            vfx: None,
            clear_tiles: &[],
        }
    }

    fn set_render_pass(
        &mut self,
        rp: RenderPassCtx<'a>,
        target_format: vk::Format,
        target_fb_extent: [u32; 2],
    ) {
        (self.rp, self.target_format, self.target_fb_extent) =
            (Some(rp), target_format, target_fb_extent);
    }
    pub fn set_blend_pipes(&mut self, blend_pipes: &'a [morf_hal_core::BlendEntry<vk::Pipeline>]) {
        self.blend_pipes = blend_pipes;
    }
    pub fn set_clear_tiles(&mut self, tiles: &'a [[u32; 4]]) {
        self.clear_tiles = tiles;
    }

    /// Queues a pre-pass GPU glyph-atlas bake `(atlas, pipe, first_prim, count, clear)` before the main pass.
    /// # Safety
    /// `atlas` must rest in `SHADER_READ_ONLY_OPTIMAL` and `pipe` must outlive `cmd`'s submit.
    pub unsafe fn set_glyph_bake(&mut self, bake: (VulkanImage, vk::Pipeline, u32, u32, bool)) {
        self.glyph_bake = Some(bake);
    }

    fn set_fx(&mut self, vfx: fx::VulkanFx<'a>) {
        self.vfx = Some(vfx);
    }

    /// Enables [`FfiExecutor::draw_stroke`].
    ///
    /// # Safety
    /// Every handle in `stroke` must be live on the device recording `cmd`; for union strokes, `scratch`
    /// must rest in `SHADER_READ_ONLY_OPTIMAL`, cover the stroke window, and be bound at quad binding 4.
    pub unsafe fn set_stroke(&mut self, stroke: VulkanStroke) {
        self.stroke = Some(stroke);
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_pass_raw(
        &self,
        view: vk::ImageView,
        format: vk::Format,
        fb_extent: [u32; 2],
        area: vk::Rect2D,
        load_op: vk::AttachmentLoadOp,
        clear_color: [f32; 4],
    ) -> Result<(), FfiError> {
        if let Some(rp) = self.rp {
            rp.begin(
                self.cmd,
                view,
                format,
                fb_extent,
                area,
                load_op,
                clear_color,
            )
        } else {
            let att = [vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(load_op)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue {
                    color: vk::ClearColorValue {
                        float32: clear_color,
                    },
                })];
            let info = vk::RenderingInfo::default()
                .render_area(area)
                .layer_count(1)
                .color_attachments(&att);
            // SAFETY: mock/external `ash::Device` without `RenderPassCtx`; stack structs outlive the call.
            unsafe { self.device.cmd_begin_rendering(self.cmd, &info) };
            Ok(())
        }
    }

    fn end_pass_raw(&self) {
        if let Some(rp) = self.rp {
            rp.end(self.cmd);
        } else {
            // SAFETY: mock/external `ash::Device` without `RenderPassCtx`.
            unsafe { self.device.cmd_end_rendering(self.cmd) };
        }
    }

    #[inline]
    fn root_extent(&self) -> [u32; 2] {
        self.layers
            .first()
            .map_or(self.pass_extent, |l| l.2.pass_extent)
    }

    fn bind_raw<const N: usize>(&mut self, pipe: vk::Pipeline, push: [u32; N]) {
        self.bind_with_set(pipe, self.bindings.set, push);
    }

    fn bind_with_set<const N: usize>(
        &mut self,
        pipe: vk::Pipeline,
        set: vk::DescriptorSet,
        push: [u32; N],
    ) {
        let b = self.bindings;
        let bytes = push.map(u32::to_ne_bytes);
        // SAFETY: recording buffer inside an active render pass; pipeline and set use the quad layout; the push
        // data fits the layout's 32-byte vertex+fragment range.
        unsafe {
            if self.cur_pipe != pipe {
                self.device
                    .cmd_bind_pipeline(self.cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
                self.cur_pipe = pipe;
            }
            if self.set_bound != set {
                self.device.cmd_bind_descriptor_sets(
                    self.cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    b.layout,
                    0,
                    &[set],
                    &[],
                );
                self.set_bound = set;
            }
            self.device.cmd_push_constants(
                self.cmd,
                b.layout,
                PUSH_STAGES,
                0,
                bytes.as_flattened(),
            );
        }
    }

    /// Binds quad pipeline `pipe` with push constants `[w, h, origin_x, origin_y]`.
    fn bind_quad(&mut self, pipe: vk::Pipeline) {
        let [w, h] = self.pass_extent;
        self.bind_raw(
            pipe,
            [
                (w as f32).to_bits(),
                (h as f32).to_bits(),
                (self.origin.x as f32).to_bits(),
                (self.origin.y as f32).to_bits(),
            ],
        );
    }

    fn reopen_parent_pass(&mut self, parent: fx::SavedTarget) -> Result<(), FfiError> {
        let full = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: parent.pass_extent[0],
                height: parent.pass_extent[1],
            },
        };
        let vp = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: parent.pass_extent[0] as f32,
            height: parent.pass_extent[1] as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        self.begin_pass_raw(
            parent.target.view,
            parent.format,
            parent.fb_extent,
            full,
            vk::AttachmentLoadOp::LOAD,
            [0.0; 4],
        )?;
        // SAFETY: recording buffer inside the reopened render pass; parent target is in COLOR_ATTACHMENT_OPTIMAL.
        unsafe {
            self.device.cmd_set_viewport(self.cmd, 0, &[vp]);
            self.device.cmd_set_scissor(self.cmd, 0, &[parent.scissor]);
        }
        self.target = parent.target;
        self.target_format = parent.format;
        self.target_fb_extent = parent.fb_extent;
        self.pass_extent = parent.pass_extent;
        self.origin = LayerOrigin::new(parent.origin[0], parent.origin[1]);
        self.scissor = parent.scissor;
        (self.cur_pipe, self.set_bound, self.multiply_pass2) = (
            vk::Pipeline::null(),
            vk::DescriptorSet::null(),
            vk::Pipeline::null(),
        );
        let first = *self
            .pipelines
            .first()
            .ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
        self.active_pipe = first;
        self.bind_quad(first);
        self.bound = true;
        Ok(())
    }
}

impl FfiExecutor for VulkanFfiExecutor<'_> {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        validate_pass_dims(desc)?;
        if self.in_pass {
            return Err(FfiError::NestedRenderPass);
        }
        if desc.width > self.target.extent[0] || desc.height > self.target.extent[1] {
            return Err(FfiError::InvalidDimensions {
                width: desc.width,
                height: desc.height,
            });
        }
        if let Some((atlas, pipe, first, count, clear)) = self.glyph_bake.take() {
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            image_barrier(
                self.device,
                self.cmd,
                atlas.image,
                [
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                ],
                [
                    vk::AccessFlags::SHADER_READ,
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                ],
                [
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                ],
            );
            let area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D {
                    width: side,
                    height: side,
                },
            };
            let vp = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: side as f32,
                height: side as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            let load_op = if clear {
                vk::AttachmentLoadOp::CLEAR
            } else {
                vk::AttachmentLoadOp::LOAD
            };
            self.begin_pass_raw(
                atlas.view,
                GLYPH_ATLAS_FORMAT,
                [side, side],
                area,
                load_op,
                [0.0; 4],
            )?;
            // SAFETY: recording buffer inside the glyph-atlas render pass.
            unsafe {
                self.device.cmd_set_viewport(self.cmd, 0, &[vp]);
                self.device.cmd_set_scissor(self.cmd, 0, &[area]);
            }
            self.bind_with_set(
                pipe,
                self.coverage_set,
                [
                    (side as f32).to_bits(),
                    (side as f32).to_bits(),
                    (-1.0f32).to_bits(),
                    0,
                ],
            );
            // SAFETY: recording buffer inside glyph-atlas render pass with `pipe` and quad set bound.
            unsafe {
                self.device.cmd_draw(self.cmd, 6, count, 0, first);
            }
            self.end_pass_raw();
            image_barrier(
                self.device,
                self.cmd,
                atlas.image,
                [
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                ],
                [
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    vk::AccessFlags::SHADER_READ,
                ],
                [
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                ],
            );
            self.cur_pipe = vk::Pipeline::null();
        }
        image_barrier(
            self.device,
            self.cmd,
            self.target.image,
            [
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ],
            [
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ],
            [
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            ],
        );
        let render_area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: desc.width,
                height: desc.height,
            },
        };
        let vp = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: desc.width as f32,
            height: desc.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let load_op = if desc.clear_color.is_some() {
            vk::AttachmentLoadOp::CLEAR
        } else {
            vk::AttachmentLoadOp::LOAD
        };
        self.begin_pass_raw(
            self.target.view,
            self.target_format,
            self.target_fb_extent,
            render_area,
            load_op,
            desc.clear_color.unwrap_or([0.0; 4]),
        )?;
        // SAFETY: recording buffer (constructor contract) inside active render pass; stack viewport.
        unsafe { self.device.cmd_set_viewport(self.cmd, 0, &[vp]) };
        if desc.clear_color.is_none() && !self.clear_tiles.is_empty() {
            let clear_att = vk::ClearAttachment::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .color_attachment(0)
                .clear_value(vk::ClearValue {
                    color: vk::ClearColorValue { float32: [0.0; 4] },
                });
            let mut rects = [vk::ClearRect::default(); 16];
            let mut n = 0usize;
            for &[x, y, w, h] in self.clear_tiles {
                if n >= rects.len() {
                    break;
                }
                let (x0, y0) = (x.min(desc.width), y.min(desc.height));
                let (x1, y1) = (
                    x.saturating_add(w).min(desc.width),
                    y.saturating_add(h).min(desc.height),
                );
                if x1 > x0 && y1 > y0 {
                    rects[n] = vk::ClearRect {
                        rect: vk::Rect2D {
                            offset: vk::Offset2D {
                                x: x0 as i32,
                                y: y0 as i32,
                            },
                            extent: vk::Extent2D {
                                width: x1 - x0,
                                height: y1 - y0,
                            },
                        },
                        base_array_layer: 0,
                        layer_count: 1,
                    };
                    n += 1;
                }
            }
            if n > 0 {
                // SAFETY: recording buffer inside render pass with 1 color attachment; every rect is clamped
                // inside `[0..desc.width, 0..desc.height]` with `base_array_layer = 0, layer_count = 1`.
                unsafe {
                    self.device
                        .cmd_clear_attachments(self.cmd, &[clear_att], &rects[..n]);
                }
            }
        }
        (
            self.pass_extent,
            self.in_pass,
            self.bound,
            self.cur_pipe,
            self.active_pipe,
            self.set_bound,
        ) = (
            [desc.width, desc.height],
            true,
            false,
            vk::Pipeline::null(),
            vk::Pipeline::null(),
            vk::DescriptorSet::null(),
        );
        Ok(())
    }

    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
        let vk_pipe = *self
            .pipelines
            .get(pipeline.0 as usize)
            .ok_or(FfiError::UnknownPipeline(pipeline))?;
        self.active_pipe = vk_pipe;
        self.bind_quad(vk_pipe);
        (self.multiply_pass2, self.bound) = (vk::Pipeline::null(), true);
        Ok(())
    }

    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
        let (x, y, right, bottom) = validate_scissor_i32(rect)?;
        let [pw, ph] = self.pass_extent;
        if !self.in_pass || right as u32 > pw || bottom as u32 > ph {
            return Err(FfiError::ScissorOutOfBounds {
                rect,
                pass_w: pw,
                pass_h: ph,
            });
        }
        let vk_rect = vk::Rect2D {
            offset: vk::Offset2D { x, y },
            extent: vk::Extent2D {
                width: rect.width,
                height: rect.height,
            },
        };
        // SAFETY: recording buffer; stack rect inside the render area.
        unsafe { self.device.cmd_set_scissor(self.cmd, 0, &[vk_rect]) };
        self.scissor = vk_rect;
        Ok(())
    }

    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
        // Bytes written in place through `VulkanDevice::ring_mut` are already where the GPU reads them.
        if self.staging.ptr.wrapping_add(offset).cast_const() == bytes.as_ptr()
            && offset + bytes.len() <= self.staging.ring_capacity
        {
            return Ok(0);
        }
        copy_staging(self.staging.ptr, self.staging.ring_capacity, offset, bytes)
            .map(|()| bytes.len())
    }

    fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
        if self.in_pass {
            return Err(FfiError::UploadInsideRenderPass);
        }
        let &(desc, img) = self
            .atlases
            .iter()
            .find(|(d, _)| d.id == up.texture)
            .ok_or(FfiError::UnknownAtlas(up.texture))?;
        let row_bytes = up.validate(&desc)?;
        let offset = self.atlas_cursor.next_multiple_of(16);
        self.atlas_cursor = offset
            + stage_atlas_rows(
                self.staging.ptr,
                self.staging.capacity,
                offset,
                row_bytes,
                &up,
                &desc,
            )?;
        image_barrier(
            self.device,
            self.cmd,
            img.image,
            [
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            ],
            [
                vk::AccessFlags::SHADER_READ,
                vk::AccessFlags::TRANSFER_WRITE,
            ],
            [
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::TRANSFER,
            ],
        );
        // Rect origin < texture extent, which Vulkan caps far below i32::MAX.
        let region = vk::BufferImageCopy::default()
            .buffer_offset(offset as u64)
            .image_subresource(COLOR_LAYERS)
            .image_offset(vk::Offset3D {
                x: up.rect.x as i32,
                y: up.rect.y as i32,
                z: 0,
            })
            .image_extent(vk::Extent3D {
                width: up.rect.width,
                height: up.rect.height,
                depth: 1,
            });
        // SAFETY: recording buffer; image in TRANSFER_DST layout; the staged rows lie inside the buffer (checked).
        unsafe {
            self.device.cmd_copy_buffer_to_image(
                self.cmd,
                self.staging.buffer,
                img.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
        }
        image_barrier(
            self.device,
            self.cmd,
            img.image,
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
                vk::PipelineStageFlags::FRAGMENT_SHADER,
            ],
        );
        Ok(())
    }

    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("DrawInstanced"));
        }
        if !self.bound {
            return Err(FfiError::NoPipelineBound);
        }
        if self.cur_pipe != self.active_pipe {
            self.bind_quad(self.active_pipe);
        }
        if !self.multiply_pass2.is_null() {
            // Visage 2-pass premultiplied Multiply: per instance, draw Multiply then kMultiplyUncovered so
            // overlapping translucent primitives each complete their exact uncovered-destination term.
            for k in 0..draw.instance_count {
                let first = draw.first_instance + k;
                // SAFETY: recording buffer inside render pass; both pipelines share `self.bindings.layout`.
                unsafe {
                    self.device
                        .cmd_draw(self.cmd, draw.vertex_count, 1, draw.first_vertex, first);
                    self.device.cmd_bind_pipeline(
                        self.cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        self.multiply_pass2,
                    );
                    self.device
                        .cmd_draw(self.cmd, draw.vertex_count, 1, draw.first_vertex, first);
                    self.device.cmd_bind_pipeline(
                        self.cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        self.active_pipe,
                    );
                }
            }
            return Ok(());
        }
        // SAFETY: recording buffer inside render pass with a bound pipeline.
        unsafe {
            self.device.cmd_draw(
                self.cmd,
                draw.vertex_count,
                draw.instance_count,
                draw.first_vertex,
                draw.first_instance,
            );
        }
        Ok(())
    }

    fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("DrawStroke"));
        }
        if !self.bound {
            return Err(FfiError::NoPipelineBound);
        }
        let st = self
            .stroke
            .ok_or(FfiError::Backend("stroke draw without stroke pipelines"))?;
        let [pw, ph] = self.pass_extent;
        if !stroke.union {
            self.bind_raw(
                st.direct,
                [
                    (pw as f32).to_bits(),
                    (ph as f32).to_bits(),
                    stroke.target,
                    if stroke.batch { 3 } else { 0 },
                    self.origin.x,
                    self.origin.y,
                    0,
                    0,
                ],
            );
            // SAFETY: recording buffer inside render pass with stroke pipeline bound.
            unsafe { self.device.cmd_draw(self.cmd, 6, stroke.segs, 0, 0) };
            return Ok(());
        }
        let scratch_extent = st.validated_scratch_extent();
        let win = validate_stroke_window(stroke.window, self.root_extent(), scratch_extent)?;
        if stroke.segs == 0 {
            return Ok(());
        }
        let (d, cmd, target, scratch, ww, wh) = (
            self.device,
            self.cmd,
            self.target,
            st.scratch,
            win.width,
            win.height,
        );
        let blur_ext = scratch_extent;
        self.end_pass_raw();
        image_barrier(
            d,
            cmd,
            scratch.image,
            [
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ],
            [
                vk::AccessFlags::empty(),
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ],
            [
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            ],
        );
        let area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: ww,
                height: wh,
            },
        };
        let vp = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: ww as f32,
            height: wh as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        self.begin_pass_raw(
            scratch.view,
            TARGET_FORMAT,
            blur_ext,
            area,
            vk::AttachmentLoadOp::CLEAR,
            [0.0; 4],
        )?;
        // SAFETY: recording buffer inside scratch render pass; scratch covers `ww` x `wh`.
        unsafe {
            d.cmd_set_viewport(cmd, 0, &[vp]);
            d.cmd_set_scissor(cmd, 0, &[area]);
        }
        self.bind_with_set(
            st.cov,
            self.coverage_set,
            [
                (ww as f32).to_bits(),
                (wh as f32).to_bits(),
                stroke.prim,
                1,
                0,
                0,
                win.origin.x,
                win.origin.y,
            ],
        );
        // SAFETY: recording buffer inside scratch render pass with `st.cov` bound.
        unsafe { d.cmd_draw(cmd, 6, stroke.segs, 0, 0) };
        self.end_pass_raw();
        image_barrier(
            d,
            cmd,
            scratch.image,
            [
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ],
            [
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::AccessFlags::SHADER_READ,
            ],
            [
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
            ],
        );
        let full = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: pw,
                height: ph,
            },
        };
        let vp = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: pw as f32,
            height: ph as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        self.begin_pass_raw(
            target.view,
            self.target_format,
            self.target_fb_extent,
            full,
            vk::AttachmentLoadOp::LOAD,
            [0.0; 4],
        )?;
        // SAFETY: target rests in COLOR_ATTACHMENT_OPTIMAL; stack structs outlive the calls.
        unsafe {
            d.cmd_set_viewport(cmd, 0, &[vp]);
            d.cmd_set_scissor(cmd, 0, &[self.scissor]);
        }
        self.bind_raw(
            st.direct,
            [
                (pw as f32).to_bits(),
                (ph as f32).to_bits(),
                stroke.prim,
                2,
                self.origin.x,
                self.origin.y,
                win.origin.x,
                win.origin.y,
            ],
        );
        // SAFETY: recording buffer inside target render pass with `st.direct` bound.
        unsafe { d.cmd_draw(cmd, 6, 1, 0, 0) };
        Ok(())
    }

    fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("BackdropBlur"));
        }
        if !self.bound {
            return Err(FfiError::NoPipelineBound);
        }
        let parent = fx::SavedTarget {
            target: self.target,
            format: self.target_format,
            fb_extent: self.target_fb_extent,
            pass_extent: self.pass_extent,
            origin: self.origin.as_array(),
            scissor: self.scissor,
        };
        let cmd = self.cmd;
        let bd = {
            let vfx = self
                .vfx
                .as_ref()
                .ok_or(FfiError::Backend("backdrop effect without VulkanFx"))?;
            *vfx.fx
                .backdrops
                .iter()
                .find(|b| b.prim == barrier.prim)
                .ok_or(FfiError::Backend("missing GpuBackdrop for barrier"))?
        };
        self.end_pass_raw();
        self.vfx
            .as_mut()
            .ok_or(FfiError::Backend("backdrop effect without VulkanFx"))?
            .backdrop_effect(cmd, bd, parent)?;
        self.reopen_parent_pass(parent)
    }

    fn bind_shader(&mut self, slot: Option<u32>, blend: crate::BlendMode) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("BindShader"));
        }
        let &(_, _, pipe, pass2) = self
            .blend_pipes
            .iter()
            .find(|e| e.0 == slot && e.1 == blend)
            .ok_or(FfiError::Backend("shader/blend pipeline missing"))?;
        self.active_pipe = pipe;
        self.bind_quad(pipe);
        (self.multiply_pass2, self.bound) = (pass2.unwrap_or(vk::Pipeline::null()), true);
        Ok(())
    }

    fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("PushLayer"));
        }
        let parent = fx::SavedTarget {
            target: self.target,
            format: self.target_format,
            fb_extent: self.target_fb_extent,
            pass_extent: self.pass_extent,
            origin: self.origin.as_array(),
            scissor: self.scissor,
        };
        let cmd = self.cmd;
        let layer = {
            let vfx = self
                .vfx
                .as_ref()
                .ok_or(FfiError::Backend("PushLayer without VulkanFx"))?;
            *vfx.fx
                .layers
                .get(layer_id as usize)
                .ok_or(FfiError::Backend("layer index out of range"))?
        };
        self.end_pass_raw();
        let (pool_idx, target, fb_extent) = self
            .vfx
            .as_mut()
            .ok_or(FfiError::Backend("PushLayer without VulkanFx"))?
            .push_layer(cmd, layer)?;
        self.layers.push((pool_idx, layer, parent));
        self.target = target;
        self.target_format = TARGET_FORMAT;
        self.target_fb_extent = fb_extent;
        self.pass_extent = target.extent;
        self.origin = LayerOrigin::new(layer.rect[0], layer.rect[1]);
        self.scissor = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: target.extent[0],
                height: target.extent[1],
            },
        };
        (self.cur_pipe, self.set_bound, self.multiply_pass2) = (
            vk::Pipeline::null(),
            vk::DescriptorSet::null(),
            vk::Pipeline::null(),
        );
        let first = *self
            .pipelines
            .first()
            .ok_or(FfiError::UnknownPipeline(PipelineId(0)))?;
        self.active_pipe = first;
        self.bind_quad(first);
        self.bound = true;
        Ok(())
    }

    fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::CommandOutsideRenderPass("PopLayer"));
        }
        let (pool_idx, layer, parent) = self
            .layers
            .pop()
            .ok_or(FfiError::Backend("PopLayer without matching PushLayer"))?;
        let cmd = self.cmd;
        self.end_pass_raw();
        self.vfx
            .as_mut()
            .ok_or(FfiError::Backend("PopLayer without VulkanFx"))?
            .pop_layer(cmd, pool_idx, layer, parent)?;
        self.reopen_parent_pass(parent)
    }

    fn end_render_pass(&mut self) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::NoActiveRenderPass);
        }
        self.end_pass_raw();
        (self.in_pass, self.bound) = (false, false);
        Ok(())
    }

    /// Offscreen target: presentation to a swapchain is the caller's job.
    fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> {
        if self.in_pass {
            Err(FfiError::PresentInsideRenderPass)
        } else {
            Ok(())
        }
    }

    fn finish(&mut self) -> Result<(), FfiError> {
        if self.in_pass {
            Err(FfiError::UnclosedRenderPass)
        } else {
            Ok(())
        }
    }
}

/// Hardware Vulkan color blend attachment matching Visage's `blendModeValue` + `kMultiplyUncovered` + `Screen`.
fn blend_attachment(
    blend: crate::BlendMode,
    uncovered: bool,
) -> vk::PipelineColorBlendAttachmentState {
    use crate::BlendMode as B;
    use vk::{BlendFactor as F, BlendOp as O, ColorComponentFlags as C};
    let (en, sc, dc, oc, sa, da, oa, mask) = if uncovered {
        (
            true,
            F::ONE_MINUS_DST_ALPHA,
            F::ONE,
            O::ADD,
            F::ONE_MINUS_DST_ALPHA,
            F::ONE,
            O::ADD,
            C::RGBA,
        )
    } else {
        match blend {
            B::SrcOver | B::Overlay => (
                true,
                F::ONE,
                F::ONE_MINUS_SRC_ALPHA,
                O::ADD,
                F::ONE,
                F::ONE_MINUS_SRC_ALPHA,
                O::ADD,
                C::RGBA,
            ),
            B::Opaque => (
                false,
                F::ONE,
                F::ZERO,
                O::ADD,
                F::ONE,
                F::ZERO,
                O::ADD,
                C::RGBA,
            ),
            B::Add => (
                true,
                F::ONE,
                F::ONE,
                O::ADD,
                F::ONE,
                F::ONE,
                O::ADD,
                C::RGBA,
            ),
            B::Sub => (
                true,
                F::ONE,
                F::ONE,
                O::REVERSE_SUBTRACT,
                F::ZERO,
                F::ONE,
                O::ADD,
                C::RGBA,
            ),
            B::Multiply => (
                true,
                F::DST_COLOR,
                F::ONE_MINUS_SRC_ALPHA,
                O::ADD,
                F::ZERO,
                F::ONE,
                O::ADD,
                C::RGBA,
            ),
            B::Screen => (
                true,
                F::ONE,
                F::ONE_MINUS_SRC_COLOR,
                O::ADD,
                F::ONE,
                F::ONE_MINUS_SRC_ALPHA,
                O::ADD,
                C::RGBA,
            ),
            B::MaskAdd => (
                true,
                F::ONE,
                F::ONE_MINUS_SRC_ALPHA,
                O::ADD,
                F::ONE,
                F::ONE_MINUS_SRC_ALPHA,
                O::ADD,
                C::A,
            ),
            B::MaskRemove => (
                true,
                F::ONE,
                F::ONE,
                O::REVERSE_SUBTRACT,
                F::ONE,
                F::ONE,
                O::REVERSE_SUBTRACT,
                C::A,
            ),
            B::MaskMult => (
                true,
                F::ZERO,
                F::SRC_ALPHA,
                O::ADD,
                F::ZERO,
                F::SRC_ALPHA,
                O::ADD,
                C::RGBA,
            ),
        }
    };
    vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(en)
        .src_color_blend_factor(sc)
        .dst_color_blend_factor(dc)
        .color_blend_op(oc)
        .src_alpha_blend_factor(sa)
        .dst_alpha_blend_factor(da)
        .alpha_blend_op(oa)
        .color_write_mask(mask)
}

#[test]
fn atlas_budget_skips_zero_limit_heaps_and_tolerates_missing_reports() {
    let local = vk::MemoryHeap::default().flags(vk::MemoryHeapFlags::DEVICE_LOCAL);
    let heaps = [local, vk::MemoryHeap::default(), local];
    let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    assert_eq!(local_heap_headroom(&heaps, &budget), None);
    budget.heap_budget[..3].copy_from_slice(&[100, 1000, 150]);
    budget.heap_usage[..3].copy_from_slice(&[20, 0, 40]);
    assert_eq!(local_heap_headroom(&heaps, &budget), Some(110));
    budget.heap_usage[2] = 180;
    assert_eq!(local_heap_headroom(&heaps, &budget), Some(80));
    budget.heap_usage[0] = 100;
    assert_eq!(local_heap_headroom(&heaps, &budget), Some(0));
    // A zero-limit local heap must be skipped rather than hiding headroom on another heap.
    budget.heap_budget[0] = 0;
    budget.heap_usage[2] = 40;
    assert_eq!(local_heap_headroom(&heaps, &budget), Some(110));
    budget.heap_budget[2] = 0;
    assert_eq!(local_heap_headroom(&heaps, &budget), None);
}

#[cfg(test)]
mod composite_alpha_tests {
    use super::*;

    #[test]
    fn pick_composite_alpha_prefers_premultiplied_when_transparent_and_opaque_otherwise() {
        use vk::CompositeAlphaFlagsKHR as CA;
        // Wayland Mesa WSI typical mask: OPAQUE | PRE_MULTIPLIED
        assert_eq!(
            pick_composite_alpha(CA::OPAQUE | CA::PRE_MULTIPLIED, false).as_raw(),
            CA::OPAQUE.as_raw()
        );
        assert_eq!(
            pick_composite_alpha(CA::OPAQUE | CA::PRE_MULTIPLIED, true).as_raw(),
            CA::PRE_MULTIPLIED.as_raw()
        );
        // X11 typical mask: OPAQUE | INHERIT
        assert_eq!(
            pick_composite_alpha(CA::OPAQUE | CA::INHERIT, false).as_raw(),
            CA::OPAQUE.as_raw()
        );
        assert_eq!(
            pick_composite_alpha(CA::OPAQUE | CA::INHERIT, true).as_raw(),
            CA::INHERIT.as_raw()
        );
        // All bits supported
        let all = CA::OPAQUE | CA::PRE_MULTIPLIED | CA::POST_MULTIPLIED | CA::INHERIT;
        assert_eq!(
            pick_composite_alpha(all, false).as_raw(),
            CA::OPAQUE.as_raw()
        );
        assert_eq!(
            pick_composite_alpha(all, true).as_raw(),
            CA::PRE_MULTIPLIED.as_raw()
        );
        // Only POST_MULTIPLIED + OPAQUE
        assert_eq!(
            pick_composite_alpha(CA::OPAQUE | CA::POST_MULTIPLIED, true).as_raw(),
            CA::POST_MULTIPLIED.as_raw()
        );
        assert_eq!(
            pick_composite_alpha(CA::OPAQUE | CA::POST_MULTIPLIED, false).as_raw(),
            CA::OPAQUE.as_raw()
        );
        // Only OPAQUE supported or empty mask fallback
        assert_eq!(
            pick_composite_alpha(CA::OPAQUE, true).as_raw(),
            CA::OPAQUE.as_raw()
        );
        assert_eq!(
            pick_composite_alpha(CA::empty(), true).as_raw(),
            CA::OPAQUE.as_raw()
        );
        assert_eq!(
            pick_composite_alpha(CA::empty(), false).as_raw(),
            CA::OPAQUE.as_raw()
        );
    }

    #[test]
    fn choose_swapchain_config_primary_and_conservative_preserve_invariants() {
        let caps = vk::SurfaceCapabilitiesKHR {
            min_image_count: 2,
            max_image_count: 8,
            supported_usage_flags: vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::TRANSFER_SRC,
            ..Default::default()
        };
        let modes = [vk::PresentModeKHR::FIFO, vk::PresentModeKHR::MAILBOX];

        let primary = choose_swapchain_config(&caps, &modes, false);
        assert_eq!(
            primary.present_mode.as_raw(),
            vk::PresentModeKHR::MAILBOX.as_raw()
        );
        assert_eq!(primary.min_image_count, 3);
        assert_eq!(
            primary.image_usage.as_raw(),
            (vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST).as_raw()
        );
        assert!(primary.copy_dst());
        assert!(!primary.clipped);

        let conservative = choose_swapchain_config(&caps, &modes, true);
        assert_eq!(
            conservative.present_mode.as_raw(),
            vk::PresentModeKHR::FIFO.as_raw()
        );
        assert_eq!(conservative.min_image_count, 2);
        assert_eq!(
            conservative.image_usage.as_raw(),
            vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw()
        );
        assert!(
            !conservative.copy_dst(),
            "conservative fallback drops TRANSFER_DST so s.copy_dst must be false"
        );
        assert!(
            !conservative.clipped,
            "conservative fallback must keep clipped=false for partial-present pixel preservation"
        );

        // Primary falls back to FIFO when MAILBOX is unavailable, clamps max_image_count,
        // and clears copy_dst when TRANSFER_DST is unsupported.
        let bounded_caps = vk::SurfaceCapabilitiesKHR {
            min_image_count: 3,
            max_image_count: 3,
            supported_usage_flags: vk::ImageUsageFlags::COLOR_ATTACHMENT,
            ..Default::default()
        };
        let fifo_only = choose_swapchain_config(&bounded_caps, &[vk::PresentModeKHR::FIFO], false);
        assert_eq!(
            fifo_only.present_mode.as_raw(),
            vk::PresentModeKHR::FIFO.as_raw()
        );
        assert_eq!(fifo_only.min_image_count, 3);
        assert_eq!(
            fifo_only.image_usage.as_raw(),
            vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw()
        );
        assert!(!fifo_only.copy_dst());
        assert!(!fifo_only.clipped);

        // Unbounded max_image_count (0) allows min_image_count + 1 in primary mode.
        let unbounded_caps = vk::SurfaceCapabilitiesKHR {
            min_image_count: 3,
            max_image_count: 0,
            supported_usage_flags: vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_DST,
            ..Default::default()
        };
        let unbounded_primary = choose_swapchain_config(&unbounded_caps, &modes, false);
        assert_eq!(unbounded_primary.min_image_count, 4);
        assert!(unbounded_primary.copy_dst());
        assert!(!unbounded_primary.clipped);
    }

    #[test]
    fn ldr_format_and_compatibility_guard_block_copy_dst_downgrade_and_pending_rebuilds() {
        let caps = vk::SurfaceCapabilitiesKHR {
            min_image_count: 2,
            max_image_count: 4,
            supported_usage_flags: vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_DST,
            ..Default::default()
        };
        let modes = [vk::PresentModeKHR::FIFO, vk::PresentModeKHR::MAILBOX];

        // Pure offscreen presentation (no swapchain attached) uses R8G8B8A8_SRGB direct copy.
        assert_eq!(
            resolve_ldr_format(None).map(vk::Format::as_raw),
            Some(vk::Format::R8G8B8A8_SRGB.as_raw())
        );

        // Live primary swapchain (copy_dst == true, clean) selects matching channel order.
        let primary_cfg = choose_swapchain_config(&caps, &modes, false);
        let live_bgra = SwapchainLdrState::from_swapchain_flags(
            true,
            false,
            false,
            false,
            primary_cfg.copy_dst(),
            vk::Format::B8G8R8A8_UNORM,
        );
        let primary_ldr_fmt = resolve_ldr_format(Some(live_bgra)).expect("primary allows LDR");
        assert_eq!(primary_ldr_fmt.as_raw(), vk::Format::B8G8R8A8_SRGB.as_raw());
        assert!(swapchain_compatible_with_ldr(
            true,
            primary_ldr_fmt,
            primary_cfg.copy_dst(),
            vk::Format::B8G8R8A8_UNORM
        ));

        // Persistent VK_SUBOPTIMAL_KHR (`recheck = true` alone) must NOT disable LDR / force full redraws.
        let suboptimal_recheck = SwapchainLdrState::from_swapchain_flags(
            true,
            false,
            false,
            true,
            primary_cfg.copy_dst(),
            vk::Format::B8G8R8A8_UNORM,
        );
        assert_eq!(
            resolve_ldr_format(Some(suboptimal_recheck)).map(vk::Format::as_raw),
            Some(vk::Format::B8G8R8A8_SRGB.as_raw()),
            "recheck alone must preserve direct LDR format so partial frames are not forced full"
        );

        // Null handle or pending rebuild (dirty/surface_lost) must NOT speculatively enable LDR.
        assert!(
            resolve_ldr_format(Some(SwapchainLdrState::from_swapchain_flags(
                false,
                false,
                false,
                false,
                primary_cfg.copy_dst(),
                vk::Format::B8G8R8A8_UNORM,
            )))
            .is_none(),
            "null swapchain handle must return None instead of falling through to offscreen LDR"
        );
        assert!(
            resolve_ldr_format(Some(SwapchainLdrState::from_swapchain_flags(
                true,
                true,
                false,
                false,
                primary_cfg.copy_dst(),
                vk::Format::B8G8R8A8_UNORM,
            )))
            .is_none(),
            "dirty swapchain must return None until rebuild resolves actual copy_dst"
        );
        assert!(
            resolve_ldr_format(Some(SwapchainLdrState::from_swapchain_flags(
                true,
                false,
                true,
                false,
                primary_cfg.copy_dst(),
                vk::Format::B8G8R8A8_UNORM,
            )))
            .is_none(),
            "surface_lost swapchain must return None until rebuild resolves actual copy_dst"
        );

        // Reactive conservative downgrade (copy_dst: true -> false) disables both resolve_ldr_format
        // and swapchain_compatible_with_ldr(ldr=true), while keeping non-LDR (record_post) valid.
        let conservative_cfg = choose_swapchain_config(&caps, &modes, true);
        let downgraded = SwapchainLdrState {
            copy_dst: conservative_cfg.copy_dst(),
            ..live_bgra
        };
        assert!(
            resolve_ldr_format(Some(downgraded)).is_none(),
            "conservative swapchain without TRANSFER_DST must not select direct LDR format"
        );
        assert!(
            !swapchain_compatible_with_ldr(
                true,
                primary_ldr_fmt,
                conservative_cfg.copy_dst(),
                vk::Format::B8G8R8A8_UNORM
            ),
            "direct LDR frame must be rejected when reactive rebuild drops TRANSFER_DST"
        );
        assert!(
            swapchain_compatible_with_ldr(
                false,
                TARGET_FORMAT,
                conservative_cfg.copy_dst(),
                vk::Format::B8G8R8A8_UNORM
            ),
            "non-LDR record_post path must stay compatible with COLOR_ATTACHMENT-only swapchain"
        );

        // Channel-order mismatch (e.g. BGRA target falling back to RGBA offscreen OUTPUT_FORMAT)
        // must also be rejected for direct LDR copy so R/B channels are never silently swapped.
        assert!(!swapchain_compatible_with_ldr(
            true,
            vk::Format::B8G8R8A8_SRGB,
            true,
            OUTPUT_FORMAT
        ));
        assert!(swapchain_compatible_with_ldr(
            true,
            vk::Format::R8G8B8A8_SRGB,
            true,
            OUTPUT_FORMAT
        ));
    }

    #[test]
    fn syncval_wait_stage_mask_includes_transfer_bit_for_direct_ldr_copy() {
        let direct = swapchain_wait_stage_mask(true);
        assert!(
            direct.contains(vk::PipelineStageFlags::TRANSFER),
            "direct LDR vkCmdCopyImage must wait on VK_PIPELINE_STAGE_TRANSFER_BIT"
        );
        assert!(
            direct.contains(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT),
            "direct mask must also cover VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT"
        );
        assert_eq!(
            direct.as_raw(),
            (vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT | vk::PipelineStageFlags::TRANSFER)
                .as_raw()
        );

        let hdr_post = swapchain_wait_stage_mask(false);
        assert_eq!(
            hdr_post.as_raw(),
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT.as_raw()
        );
    }

    #[test]
    fn surface_lost_and_out_of_date_are_recoverable_never_device_lost() {
        assert!(is_recoverable_surface_error(VK_ERROR_SURFACE_LOST_KHR));
        assert!(is_recoverable_surface_error(VK_ERROR_OUT_OF_DATE_KHR));
        assert!(is_recoverable_surface_error(
            VK_ERROR_NATIVE_WINDOW_IN_USE_KHR
        ));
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
    fn ash_device_loads_without_vulkan_1_3_dynamic_rendering_symbols() {
        unsafe extern "system" fn dummy_fn() {}
        // Mock a strict Vulkan 1.1 driver that returns NULL for vkCmdBeginRendering / vkCmdEndRendering.
        // SAFETY: dummy function pointer is never invoked; only table resolution is tested.
        let dev = unsafe {
            ash::Device::load_with(
                |name| {
                    if name == c"vkCmdBeginRendering" || name == c"vkCmdEndRendering" {
                        ptr::null()
                    } else {
                        dummy_fn as *const c_void
                    }
                },
                vk::Device::null(),
            )
        };
        assert_eq!(dev.handle(), vk::Device::null());
    }

    #[test]
    fn vulkan_1_1_renderpass_framebuffer_lifecycle_and_xcb_guards_on_real_gpu() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU=1 set but no Vulkan 1.1+ adapter"
            );
            return;
        };
        assert_eq!(dev.cached_render_pass_count(), 0);
        assert_eq!(dev.cached_framebuffer_count(), 0);

        // XCB surface guards: null handles or zero dimensions fail cleanly without touching device state.
        assert!(matches!(
            dev.attach_xcb_surface(0, 1, 64, 64),
            Err(FfiError::Backend(_))
        ));
        assert!(matches!(
            dev.attach_xcb_surface(1, 0, 64, 64),
            Err(FfiError::Backend(_))
        ));
        assert!(matches!(
            dev.attach_xcb_surface(1, 1, 0, 64),
            Err(FfiError::InvalidDimensions { .. })
        ));

        // Render two frames across a target resize so VkRenderPass + VkFramebuffer caching and
        // framebuffer eviction on target retirement are both exercised on real Vulkan hardware.
        dev.set_present_config(Some(PresentConfig {
            direct: false,
            ..PresentConfig::default()
        }));
        let mut enc = crate::CommandEncoder::with_capacity(16);
        let ring = dev.ring_mut(1024).expect("ring");
        ring[..64].fill(0);
        let slices = [
            crate::RingSlice {
                epoch: 1,
                slot_index: 0,
                offset_bytes: 0,
                len_bytes: 32,
                element_count: 1,
            },
            crate::RingSlice {
                epoch: 1,
                slot_index: 0,
                offset_bytes: 256,
                len_bytes: 48,
                element_count: 1,
            },
        ];
        let stream1 = enc
            .encode_frame(1, [64, 64], &crate::FrameDamage::Full, &slices, 0, 0, &[])
            .expect("encode 1");
        dev.execute(
            &stream1,
            [(0, 32), (256, 48)],
            &[],
            &[],
            Some([0.1, 0.2, 0.3, 1.0]),
            [64, 64],
            0.5,
            None,
            &[],
        )
        .expect("exec 1");
        assert!(
            dev.cached_render_pass_count() >= 2,
            "expected cached VkRenderPass for target + output formats"
        );
        let fbs_before = dev.cached_framebuffer_count();
        assert!(
            fbs_before >= 2,
            "expected cached VkFramebuffer for target + offscreen output"
        );

        // Growing past the 256px size-class triggers target + output reallocation and retires old framebuffers.
        let stream2 = enc
            .encode_frame(2, [320, 320], &crate::FrameDamage::Full, &slices, 0, 0, &[])
            .expect("encode 2");
        dev.execute(
            &stream2,
            [(0, 32), (256, 48)],
            &[],
            &[],
            Some([0.2, 0.3, 0.4, 1.0]),
            [320, 320],
            0.5,
            None,
            &[],
        )
        .expect("exec 2");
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
                source: Some(VulkanSurfaceSource::Native(NativeSurface::Xlib {
                    display: 0,
                    window: 0,
                })),
                surface: vk::SurfaceKHR::null(),
                handle: vk::SwapchainKHR::null(),
                requested: [320, 320],
                dirty: true,
                surface_lost: true,
                ..Swapchain::default()
            });
            let stream3 = enc
                .encode_frame(3, [320, 320], &crate::FrameDamage::Full, &slices, 0, 0, &[])
                .expect("encode 3");
            dev.execute(
                &stream3,
                [(0, 32), (256, 48)],
                &[],
                &[],
                Some([0.3, 0.4, 0.5, 1.0]),
                [320, 320],
                0.5,
                None,
                &[],
            )
            .expect("surface-lost recovery failure must not kill VulkanDevice");
            dev.finish()
                .expect("device still healthy after surface-lost frame");
            dev.swapchain = None;
        }
    }

    #[test]
    fn vulkan_error_classification_separates_recoverable_oom_and_fatal_classes() {
        assert_eq!(
            classify_vulkan_result(VK_ERROR_OUT_OF_DATE_KHR),
            GpuErrorClass::SwapchainOutOfDate
        );
        assert_eq!(
            classify_vulkan_result(VK_SUBOPTIMAL_KHR),
            GpuErrorClass::SwapchainOutOfDate
        );
        assert_eq!(
            classify_vulkan_result(VK_ERROR_SURFACE_LOST_KHR),
            GpuErrorClass::SurfaceLost
        );
        assert_eq!(
            classify_vulkan_result(VK_ERROR_NATIVE_WINDOW_IN_USE_KHR),
            GpuErrorClass::SurfaceLost
        );
        assert_eq!(
            classify_vulkan_result(VK_ERROR_OUT_OF_HOST_MEMORY),
            GpuErrorClass::OutOfMemory
        );
        assert_eq!(
            classify_vulkan_result(VK_ERROR_OUT_OF_DEVICE_MEMORY),
            GpuErrorClass::OutOfMemory
        );
        assert_eq!(
            classify_vulkan_result(VK_ERROR_DEVICE_LOST),
            GpuErrorClass::DeviceLost
        );
        assert_eq!(
            classify_vulkan_result(vk::Result::NOT_READY.as_raw()),
            GpuErrorClass::TransientBackend
        );
        assert_eq!(
            classify_vulkan_result(vk::Result::TIMEOUT.as_raw()),
            GpuErrorClass::TransientBackend
        );

        // Recoverable classes and OOM must NOT be classified as immediately fatal.
        for code in [
            VK_ERROR_OUT_OF_DATE_KHR,
            VK_SUBOPTIMAL_KHR,
            VK_ERROR_SURFACE_LOST_KHR,
            VK_ERROR_NATIVE_WINDOW_IN_USE_KHR,
            VK_ERROR_OUT_OF_HOST_MEMORY,
            VK_ERROR_OUT_OF_DEVICE_MEMORY,
        ] {
            let err = FfiError::Vulkan {
                call: "vkAcquireNextImageKHR",
                result: code,
            };
            assert!(
                !is_fatal_vulkan_error(&err),
                "VkResult {code} must not be fatal"
            );
            assert!(classify_vulkan_error(&err).is_recoverable());
        }
        let lost = FfiError::Vulkan {
            call: "vkQueueSubmit",
            result: VK_ERROR_DEVICE_LOST,
        };
        assert!(is_fatal_vulkan_error(&lost));
        assert!(!classify_vulkan_error(&lost).is_recoverable());
    }

    #[test]
    fn acquired_image_guard_cleans_up_every_fallible_boundary_between_acquire_and_submit() {
        // 1. Pre-acquire failure (e.g., present_pipe compilation error) never arms guard -> clean.
        let aborted = Arc::new(AtomicBool::new(false));
        let pre_acquire_err: Result<(), FfiError> = (|| {
            Err(FfiError::Backend("present_pipe compile failed"))?;
            let mut g = AcquiredImageGuard::arm(0, Arc::clone(&aborted));
            g.disarm();
            Ok(())
        })();
        assert!(pre_acquire_err.is_err());
        assert!(
            !aborted.load(AtomicOrdering::Acquire),
            "pre-acquire error must not mark swapchain aborted"
        );

        // 2..5. Post-acquire early `?` boundaries BEFORE `vkQueueSubmit`:
        // invalid swapchain image index, write_post_sets failure, command recording/dispatch failure,
        // and vkQueueSubmit failure MUST all trigger RAII guard drop -> aborted = true.
        let failure_boundaries: [(&str, FfiError); 4] = [
            (
                "swapchain_image_index",
                FfiError::Backend("swapchain image index"),
            ),
            (
                "write_post_sets",
                FfiError::Vulkan {
                    call: "vkUpdateDescriptorSets",
                    result: VK_ERROR_OUT_OF_HOST_MEMORY,
                },
            ),
            (
                "record_or_dispatch",
                FfiError::Backend("dispatch_stream failed"),
            ),
            (
                "vkQueueSubmit",
                FfiError::Vulkan {
                    call: "vkQueueSubmit",
                    result: VK_ERROR_OUT_OF_DEVICE_MEMORY,
                },
            ),
        ];
        for (stage, err) in failure_boundaries {
            aborted.store(false, AtomicOrdering::Release);
            let res: Result<(), FfiError> = run_acquired_frame_boundary(&aborted, 2, |guard| {
                assert!(guard.is_armed());
                assert_eq!(guard.image_index(), 2);
                Err(err)?;
                guard.disarm();
                Ok(())
            });
            assert_eq!(res, Err(err), "boundary {stage} must propagate error");
            assert!(
                aborted.load(AtomicOrdering::Acquire),
                "boundary {stage} must trip AcquiredImageGuard on early `?` before submit"
            );
        }

        // 6. Panic unwind between acquire and submit must ALSO trip the RAII guard.
        aborted.store(false, AtomicOrdering::Release);
        let unwind_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = run_acquired_frame_boundary(&aborted, 1, |_guard| -> Result<(), FfiError> {
                panic!("simulated post-acquire unwind");
            });
        }));
        assert!(unwind_res.is_err());
        assert!(
            aborted.load(AtomicOrdering::Acquire),
            "panic unwind after acquire must trip AcquiredImageGuard"
        );

        // 7. Successful `vkQueueSubmit` disarms the guard -> swapchain stays clean on drop.
        aborted.store(false, AtomicOrdering::Release);
        let ok_res: Result<u32, FfiError> = run_acquired_frame_boundary(&aborted, 3, |guard| {
            let idx = guard.image_index();
            guard.disarm();
            assert!(!guard.is_armed());
            Ok(idx)
        });
        assert_eq!(ok_res, Ok(3));
        assert!(
            !aborted.load(AtomicOrdering::Acquire),
            "disarmed guard after vkQueueSubmit must not dirty swapchain"
        );
    }

    #[test]
    fn reconcile_aborted_acquire_dirties_swapchain_and_invalidates_ages_on_live_device() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            return;
        };
        dev.ages.reset(2, [128, 128]);
        let _ = dev.ages.present(0, Some([0, 0, 128, 128]));
        // Image 0 is now clean for empty damage until invalidated.
        assert_eq!(dev.ages.present(0, Some([0, 0, 0, 0])), [0, 0, 0, 0]);
        dev.swapchain = Some(Swapchain {
            dirty: false,
            ..Swapchain::default()
        });
        // Simulate an armed guard dropping before submit.
        {
            let _guard = AcquiredImageGuard::arm(0, Arc::clone(&dev.acquire_aborted));
        }
        assert!(dev.acquire_aborted.load(AtomicOrdering::Acquire));
        dev.reconcile_aborted_acquire();
        assert!(!dev.acquire_aborted.load(AtomicOrdering::Acquire));
        assert!(
            dev.swapchain.as_ref().is_some_and(|s| s.dirty),
            "reconcile_aborted_acquire must mark swapchain dirty"
        );
        assert_eq!(
            dev.ages.present(0, Some([0, 0, 0, 0])),
            [0, 0, 128, 128],
            "reconcile_aborted_acquire must invalidate frame ages"
        );
        dev.swapchain = None;

        // Exercise OOM cache shrinking on live device: must succeed without killing device.
        dev.shrink_caches_for_oom();
        dev.finish()
            .expect("device must stay healthy after shrink_caches_for_oom");
    }

    #[test]
    fn probe_driver_fingerprint_reports_real_nonzero_ids_on_live_vulkan() {
        let probe = probe_driver_fingerprint();
        assert_eq!(probe.backend, "vulkan");
        if let Ok(dev) = VulkanDevice::new(&AdapterFilter::default()) {
            assert!(
                probe.has_hw_adapter,
                "live Vulkan host must report has_hw_adapter = true"
            );
            assert!(
                probe.fingerprint.is_hardware_identified(),
                "live Vulkan DriverFingerprint must have non-zero vendor/device IDs: {:?}",
                probe.fingerprint
            );
            let (vid, did) = dev.adapter_pci_ids();
            assert_eq!(probe.fingerprint.vendor_id, vid);
            assert_eq!(probe.fingerprint.device_id, did);
            assert!(!probe.fingerprint.driver_version.is_empty());
        }
    }

    #[test]
    fn vulkan_executor_direct_set_stroke_validates_33x9_window_without_private_set_render_pass() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            return;
        };
        dev.ensure_blur([33, 9]).expect("ensure_blur");
        let (scratch_extent, scratch) = dev.blur;
        let d = dev.dev().expect("live device");
        // SAFETY: handles belong to `dev`; we only invoke `draw_stroke` with `segs: 0` so no GPU commands are recorded.
        let mut exec = unsafe {
            VulkanFfiExecutor::new(
                dev.cmd,
                d,
                &[],
                VulkanBindings::default(),
                dev.slot_staging(0),
                &[],
                VulkanTarget {
                    image: scratch.image,
                    view: scratch.view,
                    extent: [160, 120],
                },
            )
        };
        exec.in_pass = true;
        exec.bound = true;
        exec.pass_extent = [160, 120];
        // SAFETY: `scratch` is live on `dev`.
        unsafe {
            exec.set_stroke(VulkanStroke {
                direct: vk::Pipeline::null(),
                cov: vk::Pipeline::null(),
                scratch,
                scratch_extent,
            });
        }
        let res = exec.draw_stroke(crate::StrokeDraw {
            prim: 0,
            end_prim: 1,
            target: 0,
            segs: 0,
            union: true,
            batch: false,
            window: [10, 10, 43, 19],
        });
        assert_eq!(
            res,
            Ok(()),
            "33x9 union stroke with live scratch must validate without private set_render_pass"
        );
        // Null scratch must still be rejected with the exact 33x9 dimensions even if scratch_extent is non-zero.
        // SAFETY: null handles are rejected before recording any GPU command.
        unsafe {
            exec.set_stroke(VulkanStroke {
                direct: vk::Pipeline::null(),
                cov: vk::Pipeline::null(),
                scratch: VulkanImage::default(),
                scratch_extent: [64, 64],
            });
        }
        assert_eq!(
            exec.draw_stroke(crate::StrokeDraw {
                prim: 0,
                end_prim: 1,
                target: 0,
                segs: 0,
                union: true,
                batch: false,
                window: [10, 10, 43, 19],
            }),
            Err(FfiError::InvalidDimensions {
                width: 33,
                height: 9,
            })
        );
    }

    #[test]
    fn vulkan_union_stroke_33x9_survives_first_frame_resize_nested_layer_oom_and_aspect_flip() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            return;
        };
        let mut enc = crate::CommandEncoder::with_capacity(32);
        let ring = dev.ring_mut(1024).expect("ring");
        ring[..512].fill(0);
        let slices = [
            crate::RingSlice {
                epoch: 1,
                slot_index: 0,
                offset_bytes: 0,
                len_bytes: 64,
                element_count: 2,
            },
            crate::RingSlice {
                epoch: 1,
                slot_index: 0,
                offset_bytes: 256,
                len_bytes: 192,
                element_count: 4,
            },
        ];

        // 1. First frame: unallocated scratch must allocate 64x64 and execute a 33x9 union stroke cleanly.
        let split_33x9 = [crate::Split::Stroke(crate::StrokeDraw {
            prim: 0,
            end_prim: 1,
            target: 0,
            segs: 1,
            union: true,
            batch: false,
            window: [10, 10, 43, 19],
        })];
        let s1 = enc
            .encode_frame(
                1,
                [160, 120],
                &crate::FrameDamage::Full,
                &slices,
                0,
                1,
                &split_33x9,
            )
            .expect("encode 1");
        dev.execute(
            &s1,
            [(0, 64), (256, 192)],
            &[],
            &[],
            Some([0.0; 4]),
            [160, 120],
            0.5,
            None,
            &[],
        )
        .expect("first-frame 33x9 union stroke");
        assert_eq!(dev.blur.0, [64, 64]);

        // 2. Viewport resize / DPR scale change (160x120 -> 320x240) + nested layer smaller than root coords.
        let layer = crate::GpuLayer {
            rect: [80, 60, 64, 48],
            opacity: 1.0,
            blend: crate::BlendMode::SrcOver,
            tail_matrix_vec4: None,
            mask_vec4: None,
            effects_start: 0,
            effects_len: 0,
            clip: None,
        };
        let layer_splits = [
            crate::Split::PushLayer { prim: 0, layer: 0 },
            crate::Split::Stroke(crate::StrokeDraw {
                prim: 0,
                end_prim: 1,
                target: 0,
                segs: 1,
                union: true,
                batch: false,
                window: [90, 70, 123, 79],
            }),
            crate::Split::PopLayer { prim: 1, layer: 0 },
        ];
        let fx = crate::GpuFrameEffects {
            layers: core::slice::from_ref(&layer),
            ..crate::GpuFrameEffects::EMPTY
        };
        let s2 = enc
            .encode_frame(
                2,
                [320, 240],
                &crate::FrameDamage::Full,
                &slices,
                0,
                1,
                &layer_splits,
            )
            .expect("encode 2");
        dev.execute_effects(
            &s2,
            [(0, 64), (256, 192)],
            &[],
            &[],
            Some([0.0; 4]),
            [320, 240],
            0.5,
            None,
            &[],
            &fx,
        )
        .expect("resized nested-layer 33x9 union stroke");

        // 3. OOM cache shrink evicts blur scratch to [0, 0]; next 33x9 union stroke must self-heal.
        dev.shrink_caches_for_oom();
        assert_eq!(dev.blur.0, [0, 0]);
        assert!(dev.blur.1.image.is_null());
        let s3 = enc
            .encode_frame(
                3,
                [140, 100],
                &crate::FrameDamage::Full,
                &slices,
                0,
                1,
                &split_33x9,
            )
            .expect("encode 3");
        dev.execute(
            &s3,
            [(0, 64), (256, 192)],
            &[],
            &[],
            Some([0.0; 4]),
            [140, 100],
            0.5,
            None,
            &[],
        )
        .expect("post-OOM 33x9 union stroke");
        assert_eq!(dev.blur.0, [64, 64]);

        // 4. Alternating wide-short (200x9) then narrow-tall (33x150) grows monotonically without shrinking.
        let wide = [crate::Split::Stroke(crate::StrokeDraw {
            prim: 0,
            end_prim: 1,
            target: 0,
            segs: 1,
            union: true,
            batch: false,
            window: [10, 10, 210, 19],
        })];
        let s4 = enc
            .encode_frame(
                4,
                [320, 240],
                &crate::FrameDamage::Full,
                &slices,
                0,
                1,
                &wide,
            )
            .expect("encode 4");
        dev.execute(
            &s4,
            [(0, 64), (256, 192)],
            &[],
            &[],
            Some([0.0; 4]),
            [320, 240],
            0.5,
            None,
            &[],
        )
        .expect("wide union stroke");
        assert_eq!(dev.blur.0, [256, 64]);

        let tall = [crate::Split::Stroke(crate::StrokeDraw {
            prim: 0,
            end_prim: 1,
            target: 0,
            segs: 1,
            union: true,
            batch: false,
            window: [10, 10, 43, 160],
        })];
        let s5 = enc
            .encode_frame(
                5,
                [320, 240],
                &crate::FrameDamage::Full,
                &slices,
                0,
                1,
                &tall,
            )
            .expect("encode 5");
        dev.execute(
            &s5,
            [(0, 64), (256, 192)],
            &[],
            &[],
            Some([0.0; 4]),
            [320, 240],
            0.5,
            None,
            &[],
        )
        .expect("tall union stroke");
        assert_eq!(dev.blur.0, [256, 192]);
        dev.finish().expect("finish");
    }

    #[test]
    fn dynamic_buffer_growth_retires_async_without_blocking_fence_waits() {
        let Ok(mut dev) = VulkanDevice::new(&crate::AdapterFilter::default()) else {
            // silent-skip-ok: no Vulkan 1.3 adapter on this host.
            return;
        };
        let mut encoder = CommandEncoder::with_capacity(64);
        // Frame 1: allocate initial small staging + device_ring + records_buf with live record data.
        let mut prims = [0u8; 32];
        prims[0..4].copy_from_slice(&0.0f32.to_le_bytes());
        prims[4..8].copy_from_slice(&0.0f32.to_le_bytes());
        prims[8..12].copy_from_slice(&64.0f32.to_le_bytes());
        prims[12..16].copy_from_slice(&64.0f32.to_le_bytes());
        let init_rec = [0x42u8; 256];
        let s1 = dev.ring_mut_with_atlas(512, 0).expect("initial staging");
        s1[..32].copy_from_slice(&prims);
        s1[256..512].copy_from_slice(&init_rec);
        let st1 = encoder
            .encode_frame(
                1,
                [64, 64],
                &crate::FrameDamage::Full,
                &[
                    crate::RingSlice {
                        slot_index: 0,
                        epoch: 1,
                        offset_bytes: 0,
                        len_bytes: 32,
                        element_count: 1,
                    },
                    crate::RingSlice {
                        slot_index: 0,
                        epoch: 1,
                        offset_bytes: 256,
                        len_bytes: 256,
                        element_count: 5,
                    },
                ],
                0,
                1,
                &[],
            )
            .expect("encode 1");
        dev.execute_effects(
            &st1,
            [(0, 32), (256, 256)],
            &[(256, 0, 256)],
            &[],
            Some([0.0, 0.0, 0.0, 1.0]),
            [64, 64],
            0.5,
            None,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        )
        .expect("exec 1");
        // Frame 1 is in flight (we did NOT call dev.finish()).
        assert!(dev.frames > dev.done);

        // Grow staging + device_ring and records_buf without waiting on frame 1's fence.
        let prev_staging_buf = dev.staging.buffer;
        let prev_records_buf = dev.records_buf.buffer;
        let s2 = dev
            .ring_mut_with_atlas(512 * 1024, 0)
            .expect("grown staging");
        s2[..32].copy_from_slice(&prims);
        assert_ne!(dev.staging.buffer, prev_staging_buf);
        assert!(
            !dev.retired_buffers.is_empty(),
            "old staging & device_ring must retire asynchronously instead of blocking on finish()"
        );
        // Confirm frame 1 was NOT waited on synchronously during ensure_staging.
        assert!(dev.frames > dev.done);

        let st2 = encoder
            .encode_frame(
                2,
                [64, 64],
                &crate::FrameDamage::Full,
                &[
                    crate::RingSlice {
                        slot_index: 1,
                        epoch: 2,
                        offset_bytes: 0,
                        len_bytes: 32,
                        element_count: 1,
                    },
                    crate::RingSlice {
                        slot_index: 1,
                        epoch: 2,
                        offset_bytes: 256,
                        len_bytes: 256,
                        element_count: 5,
                    },
                ],
                0,
                1,
                &[],
            )
            .expect("encode 2");
        dev.execute_effects(
            &st2,
            [(0, 32), (256, 256)],
            &[(256, 256 * 1024, 256)],
            &[],
            Some([0.0, 0.0, 0.0, 1.0]),
            [64, 64],
            0.5,
            None,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        )
        .expect("exec 2");
        assert_ne!(dev.records_buf.buffer, prev_records_buf);
        assert!(
            dev.pending_record_grows.is_empty(),
            "queued records grow copy must encode into frame 2 command buffer"
        );
        // Old records_buf must now be waiting in retired_buffers until frame 2's fence signals.
        assert!(
            dev.retired_buffers
                .iter()
                .any(|&(_, b)| b.buffer == prev_records_buf),
            "superseded records_buf must retire asynchronously with frame 2"
        );
        dev.finish().expect("finish");
        assert!(
            dev.retired_buffers.is_empty(),
            "all retired buffers must be destroyed once their frame fences signal"
        );
    }

    #[test]
    fn fence_timeout_below_ui_hang_limit() {
        const UI_HANG_NS: u64 = 5_000_000_000;
        const {
            assert!(FENCE_TIMEOUT_NS < UI_HANG_NS);
            assert!(FENCE_TIMEOUT_NS == 2_000_000_000);
        }
        for hw_type in [
            DeviceType::DiscreteGpu,
            DeviceType::IntegratedGpu,
            DeviceType::VirtualGpu,
            DeviceType::Other,
        ] {
            let timeout = fence_timeout_for_device_type(hw_type);
            assert!(
                timeout < UI_HANG_NS,
                "adapter type {hw_type:?} timeout ({timeout} ns) must stay below UI hang watchdog"
            );
            assert_eq!(timeout, 2_000_000_000);
        }
        assert_eq!(
            fence_timeout_for_device_type(DeviceType::Cpu),
            SOFTWARE_FENCE_TIMEOUT_NS,
            "software rasterizer timeout must retain its extended 60 s budget"
        );
    }

    #[test]
    fn fence_timeout_marks_device_lost_and_skips_device_wait_idle_on_recreate_rebuild_and_teardown()
    {
        let gate = DeviceLossGate::default();
        assert!(!gate.is_lost());

        // 1. Healthy device drains fences first and then invokes device_wait_idle.
        let mut drain_calls = 0usize;
        let mut wait_idle_calls = 0usize;
        gate.wait_idle_bounded(
            || {
                drain_calls += 1;
                Ok(())
            },
            || {
                wait_idle_calls += 1;
                Ok(())
            },
        )
        .expect("healthy bounded idle wait succeeds");
        assert_eq!(drain_calls, 1);
        assert_eq!(wait_idle_calls, 1);

        // 2. Simulated fence timeout marks the device permanently lost and returns DeviceLost.
        let timeout_err = gate
            .check_fence_wait(Err(vk::Result::TIMEOUT))
            .expect_err("fence timeout must fail");
        assert_eq!(
            timeout_err,
            FfiError::Vulkan {
                call: "vkWaitForFences",
                result: VK_ERROR_DEVICE_LOST,
            }
        );
        assert!(is_fatal_vulkan_error(&timeout_err));
        assert_eq!(
            classify_vulkan_error(&timeout_err),
            GpuErrorClass::DeviceLost
        );
        assert!(gate.is_lost(), "fence timeout must latch device_lost");

        // 3. Subsequent surface recreate, swapchain rebuild, and teardown MUST skip device_wait_idle.
        for stage in ["recreate_surface", "build_swapchain"] {
            let err = gate
                .wait_idle_bounded(
                    || {
                        drain_calls += 1;
                        Ok(())
                    },
                    || {
                        wait_idle_calls += 1;
                        Ok(())
                    },
                )
                .expect_err("lost device must reject rebuild/recreate idle wait");
            assert_eq!(
                err,
                FfiError::Vulkan {
                    call: "vkDeviceWaitIdle",
                    result: VK_ERROR_DEVICE_LOST,
                },
                "{stage} must return DeviceLost when already timed out"
            );
            assert!(is_fatal_vulkan_error(&err));
        }
        // Teardown paths (detach_surface + Drop) must also skip drain & device_wait_idle.
        gate.wait_idle_for_teardown(
            || {
                drain_calls += 1;
                Ok(())
            },
            || {
                wait_idle_calls += 1;
                Ok(())
            },
        );
        assert_eq!(
            drain_calls, 1,
            "lost device must not re-run fence drain on recreate/rebuild/teardown"
        );
        assert_eq!(
            wait_idle_calls, 1,
            "lost device must never invoke unbounded device_wait_idle on recreate/rebuild/teardown"
        );

        // 4. First timeout discovered during bounded rebuild drain must abort BEFORE device_wait_idle.
        let fresh_gate = DeviceLossGate::default();
        let mut fresh_wait_idle_calls = 0usize;
        let err = fresh_gate
            .wait_idle_bounded(
                || fresh_gate.check_fence_wait(Err(vk::Result::TIMEOUT)),
                || {
                    fresh_wait_idle_calls += 1;
                    Ok(())
                },
            )
            .expect_err("bounded drain timeout must abort rebuild before device_wait_idle");
        assert!(is_fatal_vulkan_error(&err));
        assert!(fresh_gate.is_lost());
        assert_eq!(
            fresh_wait_idle_calls, 0,
            "device_wait_idle must never run after bounded fence drain times out"
        );

        // 5. Direct VK_ERROR_DEVICE_LOST from any Vulkan call also latches loss and blocks wait_idle.
        let lost_gate = DeviceLossGate::default();
        let lost_err = lost_gate.record_vk_err("vkQueueSubmit", vk::Result::ERROR_DEVICE_LOST);
        assert!(is_fatal_vulkan_error(&lost_err));
        assert!(lost_gate.is_lost());
        let mut lost_wait_idle_calls = 0usize;
        lost_gate.wait_idle_for_teardown(
            || Ok(()),
            || {
                lost_wait_idle_calls += 1;
                Ok(())
            },
        );
        assert_eq!(lost_wait_idle_calls, 0);

        // 6. Non-loss drain failure (e.g. host OOM) during teardown still invokes device_wait_idle
        // so healthy detach/drop drains pending GPU/presentation work before destroying handles.
        let oom_gate = DeviceLossGate::default();
        let mut oom_wait_idle_calls = 0usize;
        oom_gate.wait_idle_for_teardown(
            || {
                Err(vk_err(
                    "vkResetFences",
                    vk::Result::ERROR_OUT_OF_HOST_MEMORY,
                ))
            },
            || {
                oom_wait_idle_calls += 1;
                Ok(())
            },
        );
        assert!(!oom_gate.is_lost());
        assert_eq!(
            oom_wait_idle_calls, 1,
            "non-loss drain failure during teardown must still drain device_wait_idle"
        );
    }

    #[test]
    fn gpu_device_trait_reports_sticky_device_loss_latch() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU=1 set but no Vulkan 1.1+ adapter"
            );
            return;
        };
        assert!(!morf_hal_core::GpuDevice::is_device_lost(&dev));
        let err = dev
            .device_loss
            .check_fence_wait(Err(vk::Result::TIMEOUT))
            .expect_err("simulated timeout must fail with DeviceLost");
        assert!(is_fatal_vulkan_error(&err));
        assert!(
            morf_hal_core::GpuDevice::is_device_lost(&dev),
            "GpuDevice::is_device_lost must delegate to VulkanDevice::is_device_lost"
        );
        let finish_err = dev
            .finish()
            .expect_err("finish on lost device must fail fast");
        assert!(is_fatal_vulkan_error(&finish_err));
    }

    #[test]
    fn rejected_adapter_diagnostic_summary_formats_api_surface_and_software_reasons() {
        let filter = AdapterFilter::default();
        let sw_info = AdapterInfo {
            name: String::from("llvmpipe (LLVM 19.1)"),
            vendor_id: 0x10005,
            device_id: 0x0000,
            device_type: DeviceType::Cpu,
            driver_name: String::from("0.0.1"),
            vram_bytes: 0,
        };
        assert_eq!(
            classify_filter_rejection(&sw_info, &filter),
            AdapterRejectReason::SoftwareAdapter
        );

        let virt_info = AdapterInfo {
            name: String::from("VirtIO-GPU Venus"),
            vendor_id: 0x1af4,
            device_id: 0x1050,
            device_type: DeviceType::VirtualGpu,
            driver_name: String::from("24.0.0"),
            vram_bytes: 512 * 1024 * 1024,
        };
        assert_eq!(
            classify_filter_rejection(&virt_info, &filter),
            AdapterRejectReason::VirtualGpuDisallowed
        );

        let low_vram_info = AdapterInfo {
            name: String::from("Low-VRAM GPU"),
            vendor_id: 0x8086,
            device_id: 0x5912,
            device_type: DeviceType::IntegratedGpu,
            driver_name: String::from("24.0.0"),
            vram_bytes: 64 * 1024 * 1024,
        };
        let strict_filter = AdapterFilter {
            min_vram_bytes: 256 * 1024 * 1024,
            ..AdapterFilter::default()
        };
        assert_eq!(
            classify_filter_rejection(&low_vram_info, &strict_filter),
            AdapterRejectReason::InsufficientVram {
                vram_bytes: 64 * 1024 * 1024,
                min_vram_bytes: 256 * 1024 * 1024,
            }
        );

        let rejected = vec![
            RejectedAdapter {
                name: String::from("Legacy GPU"),
                vendor_id: 0x10de,
                device_id: 0x1180,
                device_type: DeviceType::DiscreteGpu,
                reason: AdapterRejectReason::ApiVersionTooOld(vk::make_api_version(0, 1, 0, 250)),
            },
            RejectedAdapter {
                name: String::from("Headless Compute GPU"),
                vendor_id: 0x1002,
                device_id: 0x73bf,
                device_type: DeviceType::DiscreteGpu,
                reason: AdapterRejectReason::NoSurfaceSupport,
            },
            RejectedAdapter {
                name: String::from("Compute-Only Node"),
                vendor_id: 0x1002,
                device_id: 0x740c,
                device_type: DeviceType::DiscreteGpu,
                reason: AdapterRejectReason::NoGraphicsQueue,
            },
            RejectedAdapter {
                name: sw_info.name.clone(),
                vendor_id: sw_info.vendor_id,
                device_id: sw_info.device_id,
                device_type: sw_info.device_type,
                reason: classify_filter_rejection(&sw_info, &filter),
            },
            RejectedAdapter {
                name: low_vram_info.name.clone(),
                vendor_id: low_vram_info.vendor_id,
                device_id: low_vram_info.device_id,
                device_type: low_vram_info.device_type,
                reason: classify_filter_rejection(&low_vram_info, &strict_filter),
            },
        ];

        let summary = format_rejected_adapters_summary(
            crate::FallbackReason::OnlySoftwareAdapters,
            &rejected,
        );
        assert!(summary.contains("OnlySoftwareAdapters"), "{summary}");
        assert!(summary.contains("rejected 5 adapter(s)"), "{summary}");
        assert!(summary.contains("\"Legacy GPU\""), "{summary}");
        assert!(summary.contains("api 1.0.250 < 1.1"), "{summary}");
        assert!(summary.contains("\"Headless Compute GPU\""), "{summary}");
        assert!(summary.contains("!surface_support"), "{summary}");
        assert!(summary.contains("no_graphics_queue"), "{summary}");
        assert!(summary.contains("\"llvmpipe (LLVM 19.1)\""), "{summary}");
        assert!(summary.contains("software"), "{summary}");
        assert!(summary.contains("vram 64 MiB < 256 MiB"), "{summary}");

        let empty_summary =
            format_rejected_adapters_summary(crate::FallbackReason::NoAdaptersFound, &[]);
        assert!(empty_summary.contains("NoAdaptersFound"), "{empty_summary}");
        assert!(
            empty_summary.contains("0 physical devices enumerated"),
            "{empty_summary}"
        );

        assert!(should_log_rejected_adapters(&AdapterFilter::default()));
        let force_cpu_filter = AdapterFilter {
            min_vram_bytes: u64::MAX,
            ..AdapterFilter::default()
        };
        assert!(
            !should_log_rejected_adapters(&force_cpu_filter),
            "min_vram_bytes == u64::MAX forces CPU intentionally and must suppress rejection log"
        );
    }

    #[test]
    fn ring_slot_mut_waits_for_in_flight_slot_after_needs_full_frame_and_noop_wrap() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU=1 set but no Vulkan 1.1+ adapter"
            );
            return;
        };
        dev.set_present_config(Some(PresentConfig {
            direct: true,
            ..PresentConfig::default()
        }));
        let mut enc = crate::CommandEncoder::with_capacity(64);
        let slot_cap = 1024usize;
        let ring_len = slot_cap * 3;
        let mut epoch = 0u64;

        let submit_slot = |dev: &mut VulkanDevice,
                           enc: &mut crate::CommandEncoder,
                           epoch: &mut u64,
                           ring_slot: usize,
                           hdr_peak: f32,
                           damage: Option<[u32; 4]>|
         -> Result<DispatchStats, FfiError> {
            *epoch += 1;
            let base = ring_slot * slot_cap;
            let ring = morf_hal_core::GpuDevice::ring_slot_mut(dev, ring_len, ring_slot, 0)?;
            ring[base..base + 512].fill(0);
            let slices = [
                crate::RingSlice {
                    epoch: *epoch,
                    slot_index: ring_slot,
                    offset_bytes: base,
                    len_bytes: 32,
                    element_count: 1,
                },
                crate::RingSlice {
                    epoch: *epoch,
                    slot_index: ring_slot,
                    offset_bytes: base + 256,
                    len_bytes: 48,
                    element_count: 1,
                },
            ];
            let dmg = match damage {
                None => crate::FrameDamage::Full,
                Some(r) => crate::FrameDamage::Tiles {
                    rects: [r; 16],
                    len: 1,
                },
            };
            let stream = enc
                .encode_frame(*epoch, [64, 64], &dmg, &slices, 0, 0, &[])
                .expect("encode");
            dev.execute_effects(
                &stream,
                [(base, 32), (base + 256, 48)],
                &[],
                &[],
                damage.is_none().then_some([0.0, 0.0, 0.0, 1.0]),
                [64, 64],
                hdr_peak,
                damage,
                &[],
                &crate::GpuFrameEffects::EMPTY,
            )
        };

        // Frames 1 and 2 occupy Vulkan slots 0 and 1 (reading ring slots 0 and 1 respectively).
        submit_slot(&mut dev, &mut enc, &mut epoch, 0, 0.5, None).expect("frame 1");
        submit_slot(&mut dev, &mut enc, &mut epoch, 1, 0.5, None).expect("frame 2");
        assert_eq!(dev.in_flight_slots(), FRAMES_IN_FLIGHT);

        // Frame 3 stages ring slot 2 and triggers `NeedsFullFrame` (HDR switch on partial damage)
        // before `execute_effects` reaches `wait_slot(k)`, leaving both Vulkan slots in flight.
        let err = submit_slot(&mut dev, &mut enc, &mut epoch, 2, 2.5, Some([0, 0, 16, 16]))
            .expect_err("HDR switch on partial damage must request full frame");
        assert!(matches!(err, FfiError::NeedsFullFrame), "got {err:?}");
        assert_eq!(dev.in_flight_slots(), FRAMES_IN_FLIGHT);

        // TripleRingBuffer now wraps back to ring slot 0. `ring_slot_mut` must wait on Vulkan
        // slot 0's fence before handing out a writable staging slice.
        let _ = morf_hal_core::GpuDevice::ring_slot_mut(&mut dev, ring_len, 0, 0)
            .expect("ring_slot_mut wrap after NeedsFullFrame");
        assert_eq!(
            dev.slots[0].frame, 0,
            "ring_slot_mut(slot=0) must wait on the in-flight Vulkan slot reading ring slot 0"
        );
        assert_eq!(
            dev.in_flight_slots(),
            1,
            "ring_slot_mut(slot=0) must keep Vulkan slot 1 (ring slot 1) pipelined"
        );

        // Now advance so 3-slot ring parity shifts relative to 2-slot Vulkan (`vk slot 1` holds
        // `ring slot 0`, `vk slot 0` holds `ring slot 2`), then simulate a `FrameDamage::None`
        // no-submit frame on ring slot 1 and wrap back onto ring slot 0.
        dev.finish().expect("finish before parity check");
        dev.set_present_config(None);
        submit_slot(&mut dev, &mut enc, &mut epoch, 0, 0.5, None).expect("p1");
        submit_slot(&mut dev, &mut enc, &mut epoch, 1, 0.5, None).expect("p2");
        submit_slot(&mut dev, &mut enc, &mut epoch, 2, 0.5, None).expect("p3"); // vk slot 0 <- ring 2
        submit_slot(&mut dev, &mut enc, &mut epoch, 0, 0.5, None).expect("p4"); // vk slot 1 <- ring 0
        assert_eq!(dev.in_flight_slots(), FRAMES_IN_FLIGHT);
        // Simulate FrameDamage::None on ring slot 1 (writes ring slot 1, does not submit).
        let _ = morf_hal_core::GpuDevice::ring_slot_mut(&mut dev, ring_len, 1, 0)
            .expect("noop ring slot 1");
        assert_eq!(
            dev.in_flight_slots(),
            FRAMES_IN_FLIGHT,
            "unused ring slot 1 must not stall active Vulkan slots holding ring slots 2 and 0"
        );
        // Wrap onto ring slot 0: must wait on Vulkan slot 1 (NOT `0 % 2 == 0`!).
        let _ = morf_hal_core::GpuDevice::ring_slot_mut(&mut dev, ring_len, 0, 0)
            .expect("parity-shifted ring slot 0");
        assert_eq!(
            dev.slots[1].frame, 0,
            "parity-shifted ring_slot_mut(slot=0) must wait on Vulkan slot 1 holding ring slot 0"
        );
        assert_ne!(
            dev.slots[0].frame, 0,
            "Vulkan slot 0 holding ring slot 2 must remain in flight"
        );
        dev.finish().expect("finish");
    }

    #[test]
    fn ensure_staging_growth_bumps_post_generation_for_recreated_device_ring() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU=1 set but no Vulkan 1.1+ adapter"
            );
            return;
        };
        dev.ensure_staging(1024, 0).expect("initial staging");
        let gen_before = dev.post_generation();
        let ring_before = dev.device_ring.buffer;

        dev.ensure_staging(512 * 1024, 0).expect("grown staging");
        assert_ne!(dev.device_ring.buffer, ring_before);
        assert_ne!(
            dev.post_generation(),
            gen_before,
            "recreating device_ring in ensure_staging must bump post.generation so slots[k].post rebinds binding 2"
        );
        dev.finish().expect("finish");
    }

    #[test]
    fn record_copy_preserves_swapchain_layout_for_disjoint_tiles_covering_full_bbox() {
        let extent = [800, 600];
        let full_bbox = [0, 0, extent[0], extent[1]];
        let disjoint_tiles = [[0, 0, 24, 24], [776, 576, 24, 24]];

        // Untiled full-frame copy overwrites every pixel and may discard prior contents.
        assert!(record_copy_discards_swapchain(full_bbox, extent, &[]));
        assert_eq!(
            record_copy_old_layout(true, true, full_bbox, extent, &[]).as_raw(),
            vk::ImageLayout::UNDEFINED.as_raw()
        );

        // Two disjoint corner tiles have combined bbox [0, 0, w, h] but leave >99% of pixels
        // untouched; transitioning from UNDEFINED would discard the swapchain image / DCC state.
        assert!(!record_copy_discards_swapchain(
            full_bbox,
            extent,
            &disjoint_tiles
        ));
        assert_eq!(
            record_copy_old_layout(true, true, full_bbox, extent, &disjoint_tiles).as_raw(),
            vk::ImageLayout::PRESENT_SRC_KHR.as_raw()
        );

        // Partial untiled rect also preserves prior swapchain contents.
        assert!(!record_copy_discards_swapchain(
            [10, 10, 100, 100],
            extent,
            &[]
        ));
        assert_eq!(
            record_copy_old_layout(true, true, [10, 10, 100, 100], extent, &[]).as_raw(),
            vk::ImageLayout::PRESENT_SRC_KHR.as_raw()
        );
    }

    #[test]
    fn swapchain_create_error_retries_out_of_date_and_surface_lost_once() {
        assert_eq!(
            classify_swapchain_create_error(vk::Result::ERROR_OUT_OF_DATE_KHR, 0),
            SwapchainCreateRecovery::RetryRequeryCapabilities
        );
        assert_eq!(
            classify_swapchain_create_error(vk::Result::ERROR_OUT_OF_DATE_KHR, 1),
            SwapchainCreateRecovery::Fail
        );
        assert_eq!(
            classify_swapchain_create_error(vk::Result::ERROR_SURFACE_LOST_KHR, 0),
            SwapchainCreateRecovery::RetryRecreateSurface
        );
        assert_eq!(
            classify_swapchain_create_error(vk::Result::ERROR_SURFACE_LOST_KHR, 1),
            SwapchainCreateRecovery::Fail
        );
        assert_eq!(
            classify_swapchain_create_error(vk::Result::ERROR_DEVICE_LOST, 0),
            SwapchainCreateRecovery::Fail
        );
        assert_eq!(
            classify_swapchain_create_error(vk::Result::ERROR_OUT_OF_HOST_MEMORY, 0),
            SwapchainCreateRecovery::Fail
        );
    }

    #[test]
    fn low_end_limits_ldr_formats_integrated_vram_and_staging_floor() {
        // 1. Initial atlas staging floor is 2 MiB per slot (6 MiB total across 3 frames in flight).
        assert_eq!(ATLAS_STAGING_BYTES, 2 << 20);

        // 2. 2D image extent validation rejects 0 and > max_image_dimension2_d before vkCreateImage.
        assert_eq!(
            morf_hal_core::validate_texture_extent_2d(4096, 4096, 4096),
            Ok(())
        );
        assert_eq!(
            morf_hal_core::validate_texture_extent_2d(4097, 64, 4096),
            Err(FfiError::InvalidDimensions {
                width: 4097,
                height: 64
            })
        );
        assert_eq!(
            morf_hal_core::validate_texture_extent_2d(64, 4097, 4096),
            Err(FfiError::InvalidDimensions {
                width: 64,
                height: 4097
            })
        );
        assert_eq!(
            morf_hal_core::validate_texture_extent_2d(0, 64, 4096),
            Err(FfiError::InvalidDimensions {
                width: 0,
                height: 64
            })
        );

        // 3. Direct LDR copy requires strictly 8-bit BGRA/RGBA swapchain formats (rejects 10-bit/16-bit).
        for (fmt, want) in [
            (vk::Format::B8G8R8A8_UNORM, Some(vk::Format::B8G8R8A8_SRGB)),
            (vk::Format::B8G8R8A8_SRGB, Some(vk::Format::B8G8R8A8_SRGB)),
            (vk::Format::R8G8B8A8_UNORM, Some(vk::Format::R8G8B8A8_SRGB)),
            (vk::Format::R8G8B8A8_SRGB, Some(vk::Format::R8G8B8A8_SRGB)),
            (vk::Format::A2B10G10R10_UNORM_PACK32, None),
            (vk::Format::A2R10G10B10_UNORM_PACK32, None),
            (vk::Format::R16G16B16A16_SFLOAT, None),
            (vk::Format::B5G6R5_UNORM_PACK16, None),
        ] {
            let state =
                SwapchainLdrState::from_swapchain_flags(true, false, false, false, true, fmt);
            assert_eq!(
                resolve_ldr_format(Some(state)).map(vk::Format::as_raw),
                want.map(vk::Format::as_raw),
                "resolve_ldr_format mismatch for format {}",
                fmt.as_raw()
            );
            assert_eq!(
                swapchain_compatible_with_ldr(true, vk::Format::R8G8B8A8_SRGB, true, fmt),
                matches!(fmt, vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB),
                "swapchain_compatible_with_ldr must reject non-8-bit format {}",
                fmt.as_raw()
            );
            assert!(
                swapchain_compatible_with_ldr(false, TARGET_FORMAT, true, fmt),
                "non-LDR record_post path must accept format {}",
                fmt.as_raw()
            );
        }

        // 4. Integrated GPU with 64 MiB BIOS UMA carveout + 8 GiB GTT reports 8 GiB VRAM and GTT headroom.
        let uma_64m = 64u64 << 20;
        let gtt_8g = 8u64 << 30;
        let heaps = [
            vk::MemoryHeap::default()
                .size(uma_64m)
                .flags(vk::MemoryHeapFlags::DEVICE_LOCAL),
            vk::MemoryHeap::default().size(gtt_8g),
        ];
        assert_eq!(
            adapter_memory_bytes(DeviceType::IntegratedGpu, &heaps),
            (gtt_8g, gtt_8g),
            "IntegratedGpu must report device_local.max(shared) so 64 MiB UMA APUs pass 128 MiB floor"
        );
        assert_eq!(
            adapter_memory_bytes(DeviceType::DiscreteGpu, &heaps),
            (uma_64m, gtt_8g),
            "DiscreteGpu must continue reporting only DEVICE_LOCAL VRAM"
        );
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        budget.heap_budget[0] = uma_64m;
        budget.heap_usage[0] = uma_64m;
        budget.heap_budget[1] = gtt_8g;
        budget.heap_usage[1] = 1u64 << 30;
        assert_eq!(
            adapter_heap_headroom(DeviceType::IntegratedGpu, &heaps, &budget),
            Some(7u64 << 30)
        );
        assert_eq!(
            adapter_heap_headroom(DeviceType::DiscreteGpu, &heaps, &budget),
            Some(0)
        );
    }

    #[test]
    fn create_image_rejects_over_limit_and_staging_grows_on_demand_safely() {
        let Ok(mut dev) = VulkanDevice::new(&AdapterFilter::default()) else {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU=1 set but no Vulkan 1.1+ adapter"
            );
            return;
        };
        let d = dev.dev().expect("live device").clone();
        let over = dev.max_image_dimension2_d.saturating_add(1);
        assert_eq!(
            dev.create_image_in(
                &d,
                over,
                64,
                vk::Format::R8G8B8A8_UNORM,
                vk::ImageUsageFlags::SAMPLED,
                None
            ),
            Err(FfiError::InvalidDimensions {
                width: over,
                height: 64
            }),
            "create_image_in must reject dimensions > maxImageDimension2D before vkCreateImage"
        );

        // Initial staging starts at 2 MiB per atlas slot and grows dynamically on demand.
        dev.ensure_staging(1024, 0).expect("initial staging");
        assert_eq!(dev.atlas_slot_bytes, ATLAS_STAGING_BYTES);
        let buf_before_err = dev.staging.buffer;
        let ptr_before_err = dev.staging.ptr;
        assert!(
            matches!(
                dev.ensure_staging(1024, usize::MAX),
                Err(FfiError::AtlasStagingFull { .. })
            ),
            "overflowing staging request must return AtlasStagingFull"
        );
        assert_eq!(
            dev.staging.buffer, buf_before_err,
            "failed ensure_staging must leave existing staging buffer intact"
        );
        assert_eq!(
            dev.staging.ptr, ptr_before_err,
            "failed ensure_staging must leave existing mapped pointer intact"
        );

        dev.ensure_staging(1024, 5 << 20).expect("grow staging");
        assert_eq!(dev.atlas_slot_bytes, 6 << 20);
        dev.finish().expect("finish");
    }

    impl VulkanDevice {
        /// Drains any in-flight GPU frames before latching a synthetic `VK_ERROR_DEVICE_LOST` state.
        ///
        /// Tests that simulate device loss on a live Vulkan device must drain first so software
        /// drivers (such as lavapipe) do not crash on teardown with active command buffers.
        fn latch_fake_device_loss_after_drain(&mut self) -> FfiError {
            self.finish()
                .expect("drain in-flight frames before latching fake device loss");
            self.device_loss
                .record_vk_err("vkQueueSubmit", vk::Result::ERROR_DEVICE_LOST)
        }
    }

    #[test]
    fn acquire_and_present_error_outcomes_cover_out_of_date_surface_lost_and_timeout() {
        use morf_hal_core::PresentOutcome;

        // Acquire OUT_OF_DATE: attempt 0 dirties and requests rebuild; attempt 1 falls back to Retry.
        let gate = DeviceLossGate::default();
        let mut sc = Swapchain::default();
        let step0 = apply_acquire_result(&mut sc, &gate, 0, Err(vk::Result::ERROR_OUT_OF_DATE_KHR))
            .expect("out-of-date attempt 0");
        assert!(matches!(step0, AcquireStep::RebuildAndRetry));
        assert!(sc.dirty && !sc.surface_lost);
        let step1 = apply_acquire_result(&mut sc, &gate, 1, Err(vk::Result::ERROR_OUT_OF_DATE_KHR))
            .expect("out-of-date attempt 1");
        assert!(matches!(
            step1,
            AcquireStep::Fallback(PresentOutcome::Retry)
        ));
        assert!(!gate.is_lost());

        // Acquire SURFACE_LOST: marks both surface_lost and dirty; attempt 0 rebuilds, attempt 1 retries.
        let mut sc = Swapchain::default();
        let step0 =
            apply_acquire_result(&mut sc, &gate, 0, Err(vk::Result::ERROR_SURFACE_LOST_KHR))
                .expect("surface-lost attempt 0");
        assert!(matches!(step0, AcquireStep::RebuildAndRetry));
        assert!(sc.surface_lost && sc.dirty);
        let step1 =
            apply_acquire_result(&mut sc, &gate, 1, Err(vk::Result::ERROR_SURFACE_LOST_KHR))
                .expect("surface-lost attempt 1");
        assert!(matches!(
            step1,
            AcquireStep::Fallback(PresentOutcome::Retry)
        ));

        // Acquire TIMEOUT / NOT_READY: maps to Hidden and increments miss counter without device loss.
        let mut sc = Swapchain::default();
        for i in 1..=MISSES_BEFORE_REBUILD {
            let res = if i % 2 == 0 {
                Err(vk::Result::NOT_READY)
            } else {
                Err(vk::Result::TIMEOUT)
            };
            let step = apply_acquire_result(&mut sc, &gate, 0, res).expect("timeout/not-ready");
            assert!(matches!(
                step,
                AcquireStep::Fallback(PresentOutcome::Hidden)
            ));
            assert_eq!(sc.missed, i);
        }
        assert!(
            sc.dirty,
            "reaching MISSES_BEFORE_REBUILD must dirty swapchain"
        );
        assert!(!gate.is_lost());

        // Acquire Ok((index, true)): resets missed counter and latches recheck.
        let step_ok = apply_acquire_result(&mut sc, &gate, 0, Ok((2, true))).expect("acquire ok");
        assert!(matches!(step_ok, AcquireStep::Ready(2)));
        assert_eq!(sc.missed, 0);
        assert!(sc.recheck);

        // Queue present outcomes: Ok -> Shown, OUT_OF_DATE -> Retry, SURFACE_LOST -> Retry + surface_lost.
        let mut sc = Swapchain::default();
        assert_eq!(
            apply_queue_present_result(&mut sc, &gate, Ok(false)).expect("present ok"),
            PresentOutcome::Shown
        );
        assert_eq!(sc.presents, 1);
        assert!(!sc.recheck);
        assert_eq!(
            apply_queue_present_result(&mut sc, &gate, Ok(true)).expect("present suboptimal"),
            PresentOutcome::Shown
        );
        assert!(sc.recheck);
        assert_eq!(
            apply_queue_present_result(&mut sc, &gate, Err(vk::Result::ERROR_OUT_OF_DATE_KHR))
                .expect("present out-of-date"),
            PresentOutcome::Retry
        );
        assert!(sc.dirty && !sc.surface_lost);
        assert_eq!(
            apply_queue_present_result(&mut sc, &gate, Err(vk::Result::ERROR_SURFACE_LOST_KHR))
                .expect("present surface-lost"),
            PresentOutcome::Retry
        );
        assert!(sc.dirty && sc.surface_lost);
        assert!(!gate.is_lost());

        // Fatal ERROR_DEVICE_LOST on present latches sticky device-loss gate.
        let err = apply_queue_present_result(&mut sc, &gate, Err(vk::Result::ERROR_DEVICE_LOST))
            .expect_err("device lost must return Err");
        assert!(matches!(
            err,
            FfiError::Vulkan {
                call: "vkQueuePresentKHR",
                ..
            }
        ));
        assert!(gate.is_lost());
    }

    #[test]
    fn vulkan_limits_present_outcomes_cache_save_and_latched_device_lost_on_real_gpu() {
        use ash::vk::Handle as _;
        use morf_hal_core::{FrameExecDesc, GpuDevice, PresentOutcome};

        let mut dev = match VulkanDevice::new(&AdapterFilter::default()) {
            Ok(d) => d,
            Err(e) => {
                assert!(
                    !crate::gpu_required(),
                    "MORF_REQUIRE_GPU set but VulkanDevice::new failed: {e:?}"
                );
                // silent-skip-ok: no Vulkan 1.1+ hardware adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
                return;
            }
        };

        // 1. GpuDevice::limits().max_texture_dim_2d matches the queried VkPhysicalDeviceProperties limit.
        // SAFETY: `dev.instance` and `dev.phys` are live for the lifetime of `dev`.
        let queried_max = unsafe { dev.instance.get_physical_device_properties(dev.phys) }
            .limits
            .max_image_dimension2_d;
        assert_eq!(GpuDevice::limits(&dev).max_texture_dim_2d, queried_max);
        assert!(queried_max >= 4096);

        // 2. Presentation outcome wiring: minimized 0x0 null swapchain reports PresentOutcome::Hidden
        //    (never Shown), and an unacquirable non-null swapchain reports PresentOutcome::Retry (never Shown).
        dev.swapchain = Some(Swapchain {
            requested: [64, 64],
            ..Swapchain::default()
        });
        let enc = crate::CommandEncoder::with_capacity(8);
        let stream = enc.finish().expect("empty stream");
        let exec = FrameExecDesc {
            stream: &stream,
            ssbo: [(0, 0); 2],
            record_copies: &[],
            atlas: &[],
            clear_color: Some([0.1, 0.2, 0.3, 1.0]),
            viewport: [64, 64],
            hdr_peak: 1.0,
            damage: None,
            shaders: &[],
            fx: &crate::GpuFrameEffects::EMPTY,
        };
        let hidden_stats = GpuDevice::execute_frame(&mut dev, &exec).expect("minimized frame");
        assert_eq!(
            hidden_stats.present_outcome,
            PresentOutcome::Hidden,
            "minimized 0x0 null swapchain must report Hidden, never Shown"
        );

        // Non-null swapchain handle without an active swapchain loader takes the Retry fallback path
        // end-to-end through execute_frame -> DispatchStats.present_outcome.
        let saved_sc = dev.sc.take();
        dev.swapchain = Some(Swapchain {
            handle: vk::SwapchainKHR::from_raw(1),
            requested: [64, 64],
            ..Swapchain::default()
        });
        let retry_stats = GpuDevice::execute_frame(&mut dev, &exec).expect("retry frame");
        assert_eq!(
            retry_stats.present_outcome,
            PresentOutcome::Retry,
            "unacquirable non-null swapchain must report Retry, never Shown"
        );
        dev.swapchain = None;
        dev.sc = saved_sc;

        // 3. Pipeline cache save path: same-length content change overwrites, and unwritable dir
        //    suppresses repeated per-frame retries while preserving shutdown force flush.
        let dir =
            std::env::temp_dir().join(format!("morf-vk-cache-save-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let cache_path = dir.join("vk-pipeline.cache");
        let d = dev.dev().expect("live device").clone();
        dev.pipeline_cache_path = Some(cache_path.clone());
        dev.mark_pipeline_cache_dirty();
        dev.save_pipeline_cache(&d, false);
        let original = std::fs::read(&cache_path).expect("pipeline cache written");
        assert!(!original.is_empty());

        let mut mutated = original.clone();
        mutated[0] ^= 0x5A;
        std::fs::write(&cache_path, &mutated).expect("seed same-length mutated cache");
        dev.mark_pipeline_cache_dirty();
        dev.save_pipeline_cache(&d, false);
        let overwritten = std::fs::read(&cache_path).expect("read overwritten cache");
        assert_ne!(
            overwritten, mutated,
            "same-length modified pipeline cache on disk must be overwritten"
        );
        let hdr_len = original.len().min(32);
        assert_eq!(
            &overwritten[..hdr_len],
            &original[..hdr_len],
            "overwritten pipeline cache must restore the valid Vulkan cache header"
        );

        let blocker = dir.join("regular-file-blocker");
        std::fs::write(&blocker, b"not-a-dir").expect("create blocker file");
        dev.pipeline_cache_path = Some(blocker.join("vk-pipeline.cache"));
        dev.mark_pipeline_cache_dirty();
        dev.save_pipeline_cache(&d, false);
        let tracker = dev.pipeline_cache_tracker.get();
        assert_eq!(
            tracker.pending_generation(),
            None,
            "failed save to unwritable path must suppress per-frame retry storm"
        );
        assert!(
            tracker.pending_generation_force().is_some(),
            "failed save must stay pending for shutdown force flush"
        );
        dev.pipeline_cache_path = None;
        let _ = std::fs::remove_dir_all(&dir);

        // 4. Default GpuDevice::is_fatal_error enforces latched is_device_lost() on non-Vulkan errors.
        let non_vk_err = FfiError::Backend("transient staging error");
        assert!(!dev.is_device_lost());
        assert!(!GpuDevice::is_fatal_error(&dev, &non_vk_err));
        let _ = dev.latch_fake_device_loss_after_drain();
        assert!(dev.is_device_lost());
        assert!(
            GpuDevice::is_fatal_error(&dev, &non_vk_err),
            "latched is_device_lost() must force GpuDevice::is_fatal_error() == true even on non-FfiError::Vulkan errors"
        );
    }

    #[test]
    fn present_geometry_handles_exact_wider_taller_and_smaller_out_extents() {
        let exact = compute_present_geometry([300, 200], [300, 200], [512, 256]);
        assert_eq!(exact.scissor, [0, 0, 300, 200]);
        assert!(!exact.uncovered);
        assert!((exact.inv_target_cap[0] - 1.0 / 512.0).abs() < 1e-7);
        assert!((exact.inv_target_cap[1] - 1.0 / 256.0).abs() < 1e-7);

        let wider = compute_present_geometry([300, 200], [420, 200], [512, 256]);
        assert_eq!(wider.scissor, [0, 0, 300, 200]);
        assert!(wider.uncovered);
        assert_eq!(wider.inv_target_cap, exact.inv_target_cap);

        let taller = compute_present_geometry([300, 200], [300, 260], [512, 256]);
        assert_eq!(taller.scissor, [0, 0, 300, 200]);
        assert!(taller.uncovered);
        assert_eq!(taller.inv_target_cap, exact.inv_target_cap);

        let smaller = compute_present_geometry([400, 300], [300, 200], [512, 512]);
        assert_eq!(smaller.scissor, [0, 0, 300, 200]);
        assert!(!smaller.uncovered);
        assert!((smaller.inv_target_cap[0] - 1.0 / 512.0).abs() < 1e-7);
        assert!((smaller.inv_target_cap[1] - 1.0 / 512.0).abs() < 1e-7);

        let zero_cap = compute_present_geometry([64, 64], [64, 64], [0, 0]);
        assert_eq!(zero_cap.inv_target_cap, [1.0, 1.0]);
    }

    #[test]
    fn encode_clear_for_output_matches_post_and_direct_ldr_contracts() {
        // Direct opaque LDR copy (`cfg = None`): sRGB OETF for UNORM, passthrough linear for sRGB HW.
        let canvas = [0.02, 0.002, 0.5, 0.25];
        let ldr_unorm = encode_clear_for_output(canvas, None, false, false);
        assert!((ldr_unorm[0] - (1.055 * 0.02f32.powf(1.0 / 2.4) - 0.055)).abs() < 1e-6);
        assert!((ldr_unorm[1] - 0.002 * 12.92).abs() < 1e-6);
        assert!((ldr_unorm[2] - (1.055 * 0.5f32.powf(1.0 / 2.4) - 0.055)).abs() < 1e-6);
        assert_eq!(ldr_unorm[3], 1.0);

        let ldr_srgb_hw = encode_clear_for_output(canvas, None, true, false);
        assert_eq!(ldr_srgb_hw, [0.02, 0.002, 0.5, 1.0]);

        // Post path (`cfg = Some`): exposure, 0.95 soft shoulder, sRGB OETF vs sRGB HW, and premul.
        let cfg = PresentConfig {
            exposure: 2.0,
            ..PresentConfig::default()
        };
        // Premultiplied input with alpha = 0.5: straight = [0.975, 0.2, 0.0], hdr = [1.95, 0.4, 0.0].
        // Channel 0 crosses 0.95 shoulder: over = 1.0 => 0.95 + 0.05 * (1.0 / 1.05).
        let expected_shoulder = 0.95 + 0.05 * (1.0 / 1.05);
        let post_hw_straight =
            encode_clear_for_output([0.4875, 0.1, 0.0, 0.5], Some(cfg), true, false);
        assert!((post_hw_straight[0] - expected_shoulder).abs() < 1e-6);
        assert!((post_hw_straight[1] - 0.4).abs() < 1e-6);
        assert_eq!(post_hw_straight[2], 0.0);
        assert_eq!(post_hw_straight[3], 0.5);

        let post_unorm_premul =
            encode_clear_for_output([0.4875, 0.1, 0.0, 0.5], Some(cfg), false, true);
        let srgb_r = 1.055 * expected_shoulder.powf(1.0 / 2.4) - 0.055;
        let srgb_g = 1.055 * 0.4f32.powf(1.0 / 2.4) - 0.055;
        assert!((post_unorm_premul[0] - srgb_r * 0.5).abs() < 1e-6);
        assert!((post_unorm_premul[1] - srgb_g * 0.5).abs() < 1e-6);
        assert_eq!(post_unorm_premul[2], 0.0);
        assert_eq!(post_unorm_premul[3], 0.5);

        let transparent_zero =
            encode_clear_for_output([0.5, 0.5, 0.5, 0.0], Some(cfg), false, true);
        assert_eq!(transparent_zero, [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn fixed_extent_recheck_converges_without_wayland_spin_and_restores_zero_extent() {
        use morf_hal_core::PresentOutcome;

        let gate = DeviceLossGate::default();

        // 1. Fixed-extent WSI lag: viewport grows 800x600 -> 900x600 while X11/Win32 still reports 800x600.
        let mut sc = Swapchain {
            surface: vk::SurfaceKHR::from_raw(1),
            handle: vk::SwapchainKHR::from_raw(1),
            extent: [800, 600],
            requested: [800, 600],
            ..Swapchain::default()
        };
        let new_vp = [900, 600];
        assert!(swapchain_needs_prepare(&sc, new_vp));
        sc.requested = new_vp;
        sc.recheck_frames = FIXED_EXTENT_RECHECK_BUDGET;
        sc.fixed_extent_mismatch = false;

        // Frame 1: WSI still reports 800x600 -> no rebuild yet, retry scheduled, recheck budget decrements.
        assert!(!reconcile_swapchain_extent(
            &mut sc,
            800,
            [800, 600],
            new_vp
        ));
        assert!(sc.fixed_extent_mismatch);
        assert_eq!(sc.recheck_frames, FIXED_EXTENT_RECHECK_BUDGET - 1);
        assert!(swapchain_needs_prepare(&sc, new_vp));
        assert_eq!(
            apply_queue_present_result(&mut sc, &gate, Ok(false)).expect("present"),
            PresentOutcome::Retry
        );
        // Active recheck must never flip SwapchainLdrState::pending_rebuild.
        let ldr = SwapchainLdrState::from_swapchain_flags(
            !sc.handle.is_null(),
            sc.dirty,
            sc.surface_lost,
            sc.recheck,
            true,
            vk::Format::B8G8R8A8_UNORM,
        );
        assert!(!ldr.pending_rebuild);

        // Frame 2: WSI catches up to 900x600 -> rebuild triggered, mismatch/budget cleared, Shown returned.
        assert!(reconcile_swapchain_extent(&mut sc, 900, new_vp, new_vp));
        assert!(!sc.fixed_extent_mismatch);
        assert_eq!(sc.recheck_frames, 0);
        assert_eq!(
            apply_queue_present_result(&mut sc, &gate, Ok(false)).expect("present"),
            PresentOutcome::Shown
        );

        // 2. Wayland (`current_extent.width == u32::MAX`): immediately clears recheck budget, never spins.
        let mut wl = Swapchain {
            surface: vk::SurfaceKHR::from_raw(1),
            handle: vk::SwapchainKHR::from_raw(1),
            extent: [800, 600],
            requested: [1200, 900],
            recheck_frames: FIXED_EXTENT_RECHECK_BUDGET,
            ..Swapchain::default()
        };
        assert!(reconcile_swapchain_extent(
            &mut wl,
            u32::MAX,
            [1024, 768],
            [1200, 900]
        ));
        assert_eq!(wl.recheck_frames, 0);
        assert!(!wl.fixed_extent_mismatch);
        assert_eq!(
            apply_queue_present_result(&mut wl, &gate, Ok(false)).expect("present"),
            PresentOutcome::Shown
        );

        // 3. Permanently clamped fixed-extent WM: retries stop once bounded budget hits 0 (no spin).
        let mut clamped = Swapchain {
            surface: vk::SurfaceKHR::from_raw(1),
            handle: vk::SwapchainKHR::from_raw(1),
            extent: [800, 600],
            requested: [900, 600],
            recheck_frames: FIXED_EXTENT_RECHECK_BUDGET,
            ..Swapchain::default()
        };
        for step in 0..FIXED_EXTENT_RECHECK_BUDGET {
            assert!(!reconcile_swapchain_extent(
                &mut clamped,
                800,
                [800, 600],
                [900, 600]
            ));
            let outcome =
                apply_queue_present_result(&mut clamped, &gate, Ok(false)).expect("present");
            if step + 1 < FIXED_EXTENT_RECHECK_BUDGET {
                assert_eq!(outcome, PresentOutcome::Retry);
            } else {
                assert_eq!(outcome, PresentOutcome::Shown);
            }
        }
        assert_eq!(clamped.recheck_frames, 0);
        assert!(!swapchain_needs_prepare(&clamped, [900, 600]));

        // Persistent SUBOPTIMAL at unchanged viewport does not reset `recheck_frames`.
        assert_eq!(
            apply_queue_present_result(&mut clamped, &gate, Ok(true)).expect("suboptimal"),
            PresentOutcome::Shown
        );
        assert!(clamped.recheck);
        assert_eq!(clamped.recheck_frames, 0);

        // 4. Stale initial attach on fixed-extent surface converges instead of sticking at `recheck_frames == 0`.
        let mut init_stale = Swapchain {
            surface: vk::SurfaceKHR::from_raw(1),
            handle: vk::SwapchainKHR::from_raw(1),
            requested: [800, 600],
            extent: [640, 480],
            recheck_frames: FIXED_EXTENT_RECHECK_BUDGET,
            ..Swapchain::default()
        };
        apply_built_swapchain_extent(&mut init_stale, 640, [640, 480]);
        assert!(init_stale.fixed_extent_mismatch);
        assert_eq!(init_stale.recheck_frames, FIXED_EXTENT_RECHECK_BUDGET);
        assert!(swapchain_needs_prepare(&init_stale, [800, 600]));
        seed_swapchain_prepare(&mut init_stale, [800, 600]);
        assert!(!reconcile_swapchain_extent(
            &mut init_stale,
            640,
            [640, 480],
            [800, 600]
        ));
        assert_eq!(init_stale.recheck_frames, FIXED_EXTENT_RECHECK_BUDGET - 1);
        assert_eq!(
            apply_queue_present_result(&mut init_stale, &gate, Ok(false)).expect("stale init"),
            PresentOutcome::Retry
        );
        assert!(reconcile_swapchain_extent(
            &mut init_stale,
            800,
            [800, 600],
            [800, 600]
        ));
        assert!(!init_stale.fixed_extent_mismatch);
        assert_eq!(init_stale.recheck_frames, 0);
        assert_eq!(
            apply_queue_present_result(&mut init_stale, &gate, Ok(false)).expect("init converged"),
            PresentOutcome::Shown
        );

        // Exact-match or Wayland initial attach clears the seeded budget immediately.
        let mut init_exact = Swapchain {
            requested: [800, 600],
            recheck_frames: FIXED_EXTENT_RECHECK_BUDGET,
            ..Swapchain::default()
        };
        apply_built_swapchain_extent(&mut init_exact, 800, [800, 600]);
        assert!(!init_exact.fixed_extent_mismatch);
        assert_eq!(init_exact.recheck_frames, 0);

        let mut init_wl = Swapchain {
            requested: [800, 600],
            recheck_frames: FIXED_EXTENT_RECHECK_BUDGET,
            ..Swapchain::default()
        };
        apply_built_swapchain_extent(&mut init_wl, u32::MAX, [640, 480]);
        assert!(!init_wl.fixed_extent_mismatch);
        assert_eq!(init_wl.recheck_frames, 0);

        // 5. Minimize -> viewport change while minimized -> intermediate stale restore -> final convergence.
        let mut min_sc = Swapchain {
            surface: vk::SurfaceKHR::from_raw(1),
            handle: vk::SwapchainKHR::null(),
            extent: [0, 0],
            requested: [800, 600],
            ..Swapchain::default()
        };
        // Viewport changes while still minimized (0x0): no rebuild, no Retry while null handle.
        let restored_vp = [1000, 700];
        assert!(swapchain_needs_prepare(&min_sc, restored_vp));
        seed_swapchain_prepare(&mut min_sc, restored_vp);
        assert!(!reconcile_swapchain_extent(
            &mut min_sc,
            0,
            [0, 0],
            restored_vp
        ));
        assert_eq!(min_sc.recheck_frames, 0);
        assert!(!min_sc.fixed_extent_mismatch);
        assert_eq!(
            apply_queue_present_result(&mut min_sc, &gate, Ok(false)).expect("hidden null handle"),
            PresentOutcome::Shown
        );

        // Un-minimize at unchanged `restored_vp`, but WSI first reports stale intermediate 800x600:
        // `seed_swapchain_prepare` must re-seed because `handle.is_null()` so it rebuilds AND retries.
        assert!(swapchain_needs_prepare(&min_sc, restored_vp));
        seed_swapchain_prepare(&mut min_sc, restored_vp);
        assert_eq!(min_sc.recheck_frames, FIXED_EXTENT_RECHECK_BUDGET);
        assert!(reconcile_swapchain_extent(
            &mut min_sc,
            800,
            [800, 600],
            restored_vp
        ));
        min_sc.handle = vk::SwapchainKHR::from_raw(2);
        min_sc.extent = [800, 600];
        apply_built_swapchain_extent(&mut min_sc, 800, [800, 600]);
        assert!(min_sc.fixed_extent_mismatch);
        assert_eq!(min_sc.recheck_frames, FIXED_EXTENT_RECHECK_BUDGET - 1);
        assert_eq!(
            apply_queue_present_result(&mut min_sc, &gate, Ok(false))
                .expect("stale restore retries"),
            PresentOutcome::Retry
        );

        // Next frame: WSI finishes settling to `restored_vp` (1000x700) -> rebuilds and converges.
        assert!(swapchain_needs_prepare(&min_sc, restored_vp));
        seed_swapchain_prepare(&mut min_sc, restored_vp);
        assert!(reconcile_swapchain_extent(
            &mut min_sc,
            1000,
            restored_vp,
            restored_vp
        ));
        min_sc.extent = restored_vp;
        apply_built_swapchain_extent(&mut min_sc, 1000, restored_vp);
        assert!(!min_sc.fixed_extent_mismatch);
        assert_eq!(min_sc.recheck_frames, 0);
        assert_eq!(
            apply_queue_present_result(&mut min_sc, &gate, Ok(false)).expect("restore converged"),
            PresentOutcome::Shown
        );
    }

    #[test]
    fn vk_create_instance_missing_icd_maps_to_benign_no_hardware_adapter() {
        assert_eq!(
            classify_vk_create_instance_error(vk::Result::ERROR_INCOMPATIBLE_DRIVER),
            FfiError::NoHardwareAdapter(crate::FallbackReason::NoAdaptersFound)
        );
        assert_eq!(
            classify_vk_create_instance_error(vk::Result::ERROR_EXTENSION_NOT_PRESENT),
            FfiError::NoHardwareAdapter(crate::FallbackReason::NoAdaptersFound)
        );
        assert_eq!(
            classify_vk_create_instance_error(vk::Result::ERROR_OUT_OF_HOST_MEMORY),
            FfiError::Vulkan {
                call: "vkCreateInstance",
                result: vk::Result::ERROR_OUT_OF_HOST_MEMORY.as_raw(),
            }
        );
    }

    #[test]
    fn vulkan_swapchain_readiness_timeout_separation_and_acquire_budget() {
        // VK1: Swapchain must NEVER be considered ready for vkAcquireNextImageKHR when handle is
        // non-null but acquire semaphores or images are missing (prevents VUID-01780).
        let mut sc = Swapchain {
            handle: vk::SwapchainKHR::from_raw(42),
            ..Swapchain::default()
        };
        assert!(
            !sc.is_ready_for_acquire(),
            "non-null swapchain with null acquire semaphores and empty images must not acquire"
        );
        sc.images.push((
            vk::Image::from_raw(1),
            vk::ImageView::from_raw(2),
            vk::Semaphore::from_raw(3),
        ));
        assert!(
            !sc.is_ready_for_acquire(),
            "non-null swapchain with null acquire semaphores must not acquire"
        );
        sc.acquire = [vk::Semaphore::from_raw(10), vk::Semaphore::from_raw(11)];
        assert!(sc.is_ready_for_acquire());
        sc.acquire[1] = vk::Semaphore::null();
        assert!(!sc.is_ready_for_acquire());

        // VK2: Fence timeout (VK_TIMEOUT) retires the device for rendering while remaining distinct
        // from driver-confirmed VK_ERROR_DEVICE_LOST so teardown deliberately leaks the retired
        // generation instead of destroying in-use objects (`VUID-05149`) or spawning a thread that
        // could outlive native display teardown.
        let timeout_gate = DeviceLossGate::default();
        let _ = timeout_gate
            .check_fence_wait(Err(vk::Result::TIMEOUT))
            .expect_err("fence timeout retires generation");
        assert!(timeout_gate.is_lost());
        assert!(timeout_gate.is_timed_out());
        assert!(!timeout_gate.is_driver_lost());
        assert!(timeout_gate.should_leak_on_teardown());
        let mut wait_idle_calls = 0usize;
        assert_eq!(
            timeout_gate.wait_idle_for_teardown(
                || Ok(()),
                || {
                    wait_idle_calls += 1;
                    Ok(())
                }
            ),
            TeardownIdleState::TimedOutInFlight
        );
        assert_eq!(wait_idle_calls, 0);

        let driver_lost_gate = DeviceLossGate::default();
        let _ = driver_lost_gate.record_vk_err("vkQueueSubmit", vk::Result::ERROR_DEVICE_LOST);
        assert!(driver_lost_gate.is_lost());
        assert!(driver_lost_gate.is_driver_lost());
        assert!(!driver_lost_gate.should_leak_on_teardown());
        assert_eq!(
            driver_lost_gate.wait_idle_for_teardown(|| Ok(()), || Ok(())),
            TeardownIdleState::DriverLost
        );

        // VK3: WSI acquire timeout stays bounded to <= 100 ms across ALL adapter types (including
        // CPU/software adapters), separate from the 60 s software fence completion budget.
        assert_eq!(acquire_timeout_for_missed(0), ACQUIRE_TIMEOUT_NS);
        assert_eq!(acquire_timeout_for_missed(1), 0);
        const {
            assert!(ACQUIRE_TIMEOUT_NS <= 100_000_000);
        }
        assert_eq!(
            fence_timeout_for_device_type(DeviceType::Cpu),
            SOFTWARE_FENCE_TIMEOUT_NS
        );
        assert!(acquire_timeout_for_missed(0) < SOFTWARE_FENCE_TIMEOUT_NS);
    }
}
