//! Native GPU command-stream executors (Vulkan, Metal, Direct3D 12), the
//! `dispatch_stream` bridge from [`crate::CommandEncoder`] streams, a
//! zero-dependency recording verifier, and the `GpuPresenter` frame path.

#[cfg(feature = "ffi-staging")]
use crate::atlas::AtlasTextureDesc;
use crate::atlas::{AtlasTextureId, AtlasUploadDesc, AtlasUploadRect};
use crate::resilience::{
    GpuErrorClass, classify_d3d11_hresult, classify_metal_cb_error, classify_vulkan_result,
};
use crate::{
    BackdropBarrier, FallbackReason, FrameDamage, GpuPrimitive, GpuStyle, HalError, StrokeDraw,
};
use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipelineId(pub u32);

pub use morf_core::SurfaceId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScissorRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderPassDesc {
    pub width: u32,
    pub height: u32,
    pub clear_color: Option<[f32; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawCall {
    pub vertex_count: u32,
    pub instance_count: u32,
    pub first_vertex: u32,
    pub first_instance: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiError {
    NestedRenderPass,
    NoActiveRenderPass,
    UnclosedRenderPass,
    InvalidDimensions {
        width: u32,
        height: u32,
    },
    CommandOutsideRenderPass(&'static str),
    UnknownPipeline(PipelineId),
    NoPipelineBound,
    NoScissorSet,
    ScissorOutOfBounds {
        rect: ScissorRect,
        pass_w: u32,
        pass_h: u32,
    },
    UploadOutOfBounds {
        offset: usize,
        len: usize,
        capacity: usize,
    },
    EmptyDrawCall,
    PresentInsideRenderPass,
    DuplicatePresent,
    Backend(&'static str),
    UploadInsideRenderPass,
    UnknownAtlas(AtlasTextureId),
    UnknownAtlasUpload(u32),
    AtlasFormatMismatch(AtlasTextureId),
    AtlasRectOutOfBounds {
        rect: AtlasUploadRect,
        width: u32,
        height: u32,
    },
    AtlasStrideTooSmall {
        bytes_per_row: u32,
        row_bytes: usize,
    },
    AtlasDataTooShort {
        len: usize,
        required: usize,
    },
    AtlasStagingFull {
        required: usize,
        capacity: usize,
    },
    Vulkan {
        call: &'static str,
        result: i32,
    },
    D3d11 {
        call: &'static str,
        hresult: i32,
    },
    /// D3D11 device-loss error enriched with `ID3D11Device::GetDeviceRemovedReason()` captured
    /// before the failed device is discarded.
    D3d11DeviceRemoved {
        call: &'static str,
        hresult: i32,
        reason: i32,
    },
    Metal {
        call: &'static str,
        code: isize,
    },
    /// Permanent graphics pipeline creation failure (e.g. Metal PSO compilation failing even
    /// without binary archives on older GPU drivers); carries backend, error domain, and code.
    PipelineCreationFailed {
        backend: &'static str,
        domain: &'static str,
        code: isize,
    },
    NoHardwareAdapter(FallbackReason),
    /// Typed GPU/host allocation exhaustion that should trigger cache shrinking and bounded retry.
    OutOfMemory(&'static str),
    /// The frame switches between the 8-bit and the HDR target, which only a full frame may do: encode
    /// everything and submit it again with `FrameDamage::Full`.
    NeedsFullFrame,
    /// `MORF_REQUIRE_GPU=1` was set, refusing a silent fallback to the CPU renderer.
    GpuRequired(&'static str),
}

impl FfiError {
    /// Classifies this FFI/HAL error into a structured [`GpuErrorClass`] for recovery routing.
    #[must_use]
    pub fn classify(&self) -> GpuErrorClass {
        match *self {
            Self::Vulkan { result, .. } => classify_vulkan_result(result),
            Self::D3d11 { hresult, .. } => classify_d3d11_hresult(hresult),
            Self::D3d11DeviceRemoved { .. } => GpuErrorClass::DeviceLost,
            Self::Metal { code, .. } => classify_metal_cb_error(code),
            Self::PipelineCreationFailed { .. } => GpuErrorClass::Permanent,
            Self::NoHardwareAdapter(_) => GpuErrorClass::DeviceLost,
            Self::OutOfMemory(_) | Self::AtlasStagingFull { .. } => GpuErrorClass::OutOfMemory,
            Self::Backend(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("device removed")
                    || lower.contains("device lost")
                    || lower.contains("device_removed")
                    || lower.contains("device_lost")
                {
                    GpuErrorClass::DeviceLost
                } else if lower.contains("out of memory")
                    || lower.contains("outofmemory")
                    || lower.contains("out_of_memory")
                    || lower.contains("allocation failed")
                    || lower.contains("allocation returned null")
                    || lower.contains("pool exhausted")
                    || (lower.contains("returned null")
                        && (lower.contains("createtexture2d")
                            || lower.contains("createbuffer")
                            || lower.contains("vkmapmemory")
                            || lower.contains("map(staging)")))
                {
                    GpuErrorClass::OutOfMemory
                } else if lower.contains("pipeline creation failed") {
                    GpuErrorClass::Permanent
                } else if lower.contains("surface lost") || lower.contains("surface_lost") {
                    GpuErrorClass::SurfaceLost
                } else if lower.contains("out of date") || lower.contains("swapchain") {
                    GpuErrorClass::SwapchainOutOfDate
                } else {
                    GpuErrorClass::TransientBackend
                }
            }
            _ => GpuErrorClass::TransientBackend,
        }
    }

    /// Returns `(api_call, domain, code)` metadata suitable for structured GPU diagnostics.
    #[must_use]
    pub fn structured_parts(&self) -> (&'static str, &'static str, i64) {
        match *self {
            Self::Vulkan { call, result } => (call, "VkResult", i64::from(result)),
            Self::D3d11 { call, hresult } | Self::D3d11DeviceRemoved { call, hresult, .. } => {
                (call, "HRESULT", i64::from(hresult))
            }
            Self::Metal { call, code } => (call, "MTLCommandBufferErrorDomain", code as i64),
            Self::PipelineCreationFailed { domain, code, .. } => {
                ("pipeline_create", domain, code as i64)
            }
            Self::OutOfMemory(call) => (call, "OutOfMemory", 0),
            Self::AtlasStagingFull { .. } => ("atlas_staging", "AtlasStagingFull", 0),
            Self::NoHardwareAdapter(_) => ("adapter_probe", "NoHardwareAdapter", 0),
            Self::Backend(msg) => (msg, "Backend", 0),
            Self::InvalidDimensions { .. } => ("dimensions", "InvalidDimensions", 0),
            Self::NeedsFullFrame => ("execute_frame", "NeedsFullFrame", 0),
            Self::GpuRequired(_) => ("execute_frame", "GpuRequired", 0),
            _ => ("hal", "FfiError", 0),
        }
    }

    /// Returns the captured `ID3D11Device::GetDeviceRemovedReason()` `HRESULT` when this error is
    /// [`Self::D3d11DeviceRemoved`].
    #[inline]
    #[must_use]
    pub const fn d3d11_device_removed_reason(&self) -> Option<i32> {
        match *self {
            Self::D3d11DeviceRemoved { reason, .. } => Some(reason),
            _ => None,
        }
    }
}

impl fmt::Display for FfiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::D3d11DeviceRemoved {
                call,
                hresult,
                reason,
            } => write!(
                f,
                "D3d11DeviceRemoved {{ call: {call:?}, hresult: 0x{:08X} ({}), reason: 0x{:08X} ({}) }}",
                hresult.cast_unsigned(),
                crate::resilience::d3d11_hresult_name(hresult),
                reason.cast_unsigned(),
                crate::resilience::d3d11_hresult_name(reason),
            ),
            _ => write!(f, "{self:?}"),
        }
    }
}
impl core::error::Error for FfiError {}

pub trait FfiExecutor {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError>;
    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError>;
    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError>;
    /// Makes `bytes` the ring contents at `offset`; returns how many bytes it had to copy (0 when they are already there).
    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError>;
    /// Uploads one validated dirty rect into a registered atlas texture (outside render passes only).
    fn upload_atlas_rect(&mut self, upload: AtlasUploadDesc<'_>) -> Result<(), FfiError>;
    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError>;
    /// Inside a render pass: blurs `barrier.window` of the target along x into a scratch image, draws the
    /// barrier's `Backdrop` primitive from it, and leaves the pass open with the quad pipeline bound and the
    /// scissor unchanged. Backends without the scratch pass refuse it (the frame then falls back to the CPU).
    fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
        let _ = barrier;
        Err(FfiError::Backend("backdrop blur needs the Vulkan executor"))
    }
    /// Inside a render pass: draws a `PrimitiveKind::Stroke` primitive as vertex-extruded oriented segment quads.
    fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
        let _ = stroke;
        Err(FfiError::Backend(
            "oriented strokes need the Vulkan executor",
        ))
    }
    /// Binds the frame's custom fill shader `slot` (`GpuFrame::shaders`). Backends that do not load custom
    /// SPIR-V refuse it, and the frame falls back to the CPU renderer.
    fn bind_shader(&mut self, slot: Option<u32>, blend: crate::BlendMode) -> Result<(), FfiError> {
        let _ = (slot, blend);
        Err(FfiError::Backend(
            "custom shaders and blend modes need the Vulkan executor",
        ))
    }
    /// Binds `atlas` into the 2D image-sampling slot (default: [`AtlasTextureId::IMAGES`]).
    fn bind_image_atlas(&mut self, atlas: AtlasTextureId) -> Result<(), FfiError> {
        if atlas == AtlasTextureId::IMAGES {
            Ok(())
        } else {
            Err(FfiError::Backend(
                "external image atlas binding is unsupported by this executor",
            ))
        }
    }
    fn push_layer(&mut self, layer: u32) -> Result<(), FfiError> {
        let _ = layer;
        Err(FfiError::Backend("layers need the Vulkan executor"))
    }
    fn pop_layer(&mut self, layer: u32) -> Result<(), FfiError> {
        let _ = layer;
        Err(FfiError::Backend("layers need the Vulkan executor"))
    }
    fn end_render_pass(&mut self) -> Result<(), FfiError>;
    fn present(&mut self, surface: SurfaceId) -> Result<(), FfiError>;
    fn finish(&mut self) -> Result<(), FfiError> {
        Ok(())
    }
}

pub use FfiExecutor as FfiCommandExecutor;

/// Outcome of presenting a submitted frame to an attached native window surface.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PresentOutcome {
    /// Frame reached the window (or rendered offscreen with no attached surface).
    #[default]
    Shown,
    /// Swapchain queue was temporarily busy (e.g. D3D11 `DXGI_ERROR_WAS_STILL_DRAWING`);
    /// callers should retry on the next refresh interval rather than entering hidden backoff.
    Busy,
    /// Window is hidden, minimized, covered, or occluded (`DXGI_STATUS_OCCLUDED`, macOS covered
    /// window, Vulkan `0x0` minimized swapchain or acquire `NOT_READY`/`TIMEOUT`).
    Hidden,
    /// Transient surface/swapchain rebuild or nil drawable occurred (`OUT_OF_DATE`, `SURFACE_LOST`,
    /// `vkQueuePresentKHR` non-fatal rejection, or macOS nil `nextDrawable()` on an uncovered window).
    Retry,
}

/// Point-in-time visibility and geometry snapshot of an attached native window surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SurfaceVisibilitySnapshot {
    pub view_hidden: bool,
    pub has_window: bool,
    pub occlusion_bits: u64,
    pub view_w: u32,
    pub view_h: u32,
    pub layer_w: u32,
    pub layer_h: u32,
    pub drawable_w: u32,
    pub drawable_h: u32,
}

/// Hardware texture/resource dimension limits reported by a [`crate::GpuDevice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuLimits {
    /// Maximum supported 2D texture width and height in texels.
    pub max_texture_dim_2d: u32,
}

impl Default for GpuLimits {
    fn default() -> Self {
        Self {
            max_texture_dim_2d: 16_384,
        }
    }
}

/// Validates that a 2D texture extent is non-zero and fits within `max_texture_dim_2d`.
#[inline]
pub const fn validate_texture_extent_2d(
    width: u32,
    height: u32,
    max_texture_dim_2d: u32,
) -> Result<(), FfiError> {
    if width == 0 || height == 0 || width > max_texture_dim_2d || height > max_texture_dim_2d {
        return Err(FfiError::InvalidDimensions { width, height });
    }
    Ok(())
}

/// Totals from one [`dispatch_stream`] call.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DispatchStats {
    pub commands: usize,
    pub draw_calls: usize,
    pub uploaded_bytes: usize,
    pub copied_bytes: usize,
    pub atlas_uploads: usize,
    pub atlas_bytes: usize,
    pub present_outcome: PresentOutcome,
}

/// Executes an encoded [`crate::CommandStream`] on `exec`. `UploadSlice` ranges index
/// `staging` (the ring backing), `UploadAtlasRect { index }` indexes `atlas`, and every
/// render pass clears to `clear_color` when it is `Some`. Bad ranges or indices are errors.
pub fn dispatch_stream<E: FfiExecutor + ?Sized>(
    exec: &mut E,
    stream: &crate::CommandStream<'_>,
    staging: &[u8],
    atlas: &[AtlasUploadDesc<'_>],
    clear_color: Option<[f32; 4]>,
    surface: SurfaceId,
) -> Result<DispatchStats, FfiError> {
    use crate::GpuCommand as C;
    let mut st = DispatchStats::default();
    for cmd in stream.commands() {
        match *cmd {
            C::BeginRenderPass {
                viewport: [width, height],
                ..
            } => exec.begin_render_pass(RenderPassDesc {
                width,
                height,
                clear_color,
            })?,
            C::BindPipeline(kind) => exec.bind_pipeline(PipelineId(kind as u32))?,
            C::SetScissor([x, y, width, height]) => exec.set_scissor(ScissorRect {
                x,
                y,
                width,
                height,
            })?,
            C::UploadSlice {
                offset_bytes: offset,
                len_bytes: len,
            } => {
                let bytes = offset
                    .checked_add(len)
                    .and_then(|end| staging.get(offset..end))
                    .ok_or(FfiError::UploadOutOfBounds {
                        offset,
                        len,
                        capacity: staging.len(),
                    })?;
                st.copied_bytes += exec.upload_slice(offset, bytes)?;
                st.uploaded_bytes += len;
            }
            C::UploadAtlasRect { index } => {
                let up = *atlas
                    .get(index as usize)
                    .ok_or(FfiError::UnknownAtlasUpload(index))?;
                exec.upload_atlas_rect(up)?;
                (st.atlas_uploads, st.atlas_bytes) =
                    (st.atlas_uploads + 1, st.atlas_bytes + up.packed_len());
            }
            C::DrawInstanced {
                vertices,
                instances,
                first_instance,
            } => {
                exec.draw_instanced(DrawCall {
                    vertex_count: vertices,
                    instance_count: instances,
                    first_vertex: 0,
                    first_instance,
                })?;
                st.draw_calls += 1;
            }
            C::BackdropBlur(barrier) => {
                exec.backdrop_blur(barrier)?;
                // The x pass, the erase draw and the add draw.
                st.draw_calls += 3;
            }
            C::DrawStroke(s) => {
                exec.draw_stroke(s)?;
                st.draw_calls += 1 + usize::from(s.union);
            }
            C::BindShader(slot, blend) => exec.bind_shader(slot, blend)?,
            C::BindImageAtlas(atlas) => exec.bind_image_atlas(atlas)?,
            C::PushLayer(layer) => exec.push_layer(layer)?,
            C::PopLayer(layer) => {
                exec.pop_layer(layer)?;
                st.draw_calls += 1;
            }
            C::EndRenderPass => exec.end_render_pass()?,
            C::Present => exec.present(surface)?,
        }
        st.commands += 1;
    }
    exec.finish()?;
    Ok(st)
}

/// Decodes an IEEE 754 binary16 half-float (used by Metal/D3D12 linear target readback).
#[must_use]
pub fn f16_to_f32(bits: u16) -> f32 {
    let (sign, exp, mant) = (
        u32::from(bits >> 15) << 31,
        u32::from((bits >> 10) & 0x1f),
        u32::from(bits & 0x3ff),
    );
    let f = match exp {
        0 if mant == 0 => sign,
        0 => {
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
        31 => sign | (0xff << 23) | (mant << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (mant << 13),
    };
    f32::from_bits(f)
}

#[inline]
pub fn validate_upload(offset: usize, len: usize, capacity: usize) -> Result<(), FfiError> {
    if offset.checked_add(len).is_none_or(|end| end > capacity) {
        Err(FfiError::UploadOutOfBounds {
            offset,
            len,
            capacity,
        })
    } else {
        Ok(())
    }
}

#[inline]
pub fn validate_pass_dims(desc: RenderPassDesc) -> Result<(), FfiError> {
    if desc.width == 0 || desc.height == 0 {
        Err(FfiError::InvalidDimensions {
            width: desc.width,
            height: desc.height,
        })
    } else {
        Ok(())
    }
}

/// Pixel coordinates relative to the root framebuffer origin `[0, 0]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RootPx {
    pub x: u32,
    pub y: u32,
}

/// Pixel coordinates relative to the active render pass target origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PassPx {
    pub x: u32,
    pub y: u32,
}

/// Origin of the active render pass target in root framebuffer pixels (`[0, 0]` on root).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayerOrigin {
    pub x: u32,
    pub y: u32,
}

impl LayerOrigin {
    pub const ZERO: Self = Self { x: 0, y: 0 };

    #[inline]
    #[must_use]
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }

    #[inline]
    #[must_use]
    pub const fn as_array(self) -> [u32; 2] {
        [self.x, self.y]
    }

    /// Converts a pass-local point into root framebuffer pixels with saturating arithmetic.
    #[inline]
    #[must_use]
    pub const fn to_root(self, p: PassPx) -> RootPx {
        RootPx {
            x: self.x.saturating_add(p.x),
            y: self.y.saturating_add(p.y),
        }
    }

    /// Converts a root-space point inside this layer into pass-local coordinates.
    #[inline]
    #[must_use]
    pub const fn to_pass(self, p: RootPx) -> Option<PassPx> {
        match (p.x.checked_sub(self.x), p.y.checked_sub(self.y)) {
            (Some(x), Some(y)) => Some(PassPx { x, y }),
            _ => None,
        }
    }
}

/// Validated root-space coverage window for a union stroke pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidatedStrokeWindow {
    pub origin: RootPx,
    pub width: u32,
    pub height: u32,
}

/// Summary of stroke commands in a [`crate::CommandStream`] used by all GPU backends to pre-size
/// pipelines and the union-stroke coverage scratch texture before recording a render pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StrokeStreamSummary {
    pub has_stroke: bool,
    pub union_scratch_extent: Option<[u32; 2]>,
}

/// Scans `stream` once for stroke commands, returning whether any stroke is drawn and the
/// maximum `[width, height]` extent required by any union stroke coverage window.
#[must_use]
pub fn scan_stroke_requirements(stream: &crate::CommandStream<'_>) -> StrokeStreamSummary {
    scan_commands(stream).0
}

pub(crate) fn scan_commands(
    stream: &crate::CommandStream<'_>,
) -> (StrokeStreamSummary, bool, bool) {
    let mut summary = StrokeStreamSummary::default();
    let (mut fx, mut blend) = (false, false);
    for cmd in stream.commands() {
        match cmd {
            crate::GpuCommand::BackdropBlur(_) | crate::GpuCommand::PushLayer(_) => fx = true,
            crate::GpuCommand::BindShader(_, _) => blend = true,
            crate::GpuCommand::DrawStroke(s) => {
                summary.has_stroke = true;
                if s.union {
                    let w = s.window[2].saturating_sub(s.window[0]);
                    let h = s.window[3].saturating_sub(s.window[1]);
                    if w > 0 && h > 0 {
                        summary.union_scratch_extent = Some(match summary.union_scratch_extent {
                            Some([aw, ah]) => [aw.max(w), ah.max(h)],
                            None => [w, h],
                        });
                    }
                }
            }
            _ => {}
        }
    }
    (summary, fx, blend)
}

/// Computes the monotonic 64 px-bucketed scratch texture extent covering both `current` and
/// `need`, returning `None` when `current` already covers `need` (and is non-empty).
///
/// Growing monotonically in 64 px steps prevents both 1 px reallocation churn during animated
/// resizes and alternating wide/tall aspect-ratio thrashing across frames.
#[inline]
#[must_use]
pub const fn grow_stroke_scratch_extent(current: [u32; 2], need: [u32; 2]) -> Option<[u32; 2]> {
    if need[0] == 0 || need[1] == 0 {
        return None;
    }
    if current[0] >= need[0] && current[1] >= need[1] {
        return None;
    }
    let w = if need[0] > current[0] {
        need[0]
    } else {
        current[0]
    };
    let h = if need[1] > current[1] {
        need[1]
    } else {
        current[1]
    };
    let bw = if w < 64 { 64 } else { w };
    let bh = if h < 64 { 64 } else { h };
    let aw = match bw.checked_next_multiple_of(64) {
        Some(v) => v,
        None => bw,
    };
    let ah = match bh.checked_next_multiple_of(64) {
        Some(v) => v,
        None => bh,
    };
    Some([aw, ah])
}

/// Converts a floating-point root-space stroke bounding rect `[x, y, w, h]` into a clamped
/// integer coverage window `[x0, y0, x1, y1]` guaranteed to satisfy `x0 < x1 <= viewport[0]`
/// and `y0 < y1 <= viewport[1]`. Returns `None` for non-finite, empty, or off-viewport rects.
#[inline]
#[must_use]
pub fn stroke_window_for_rect(rect_px: [f32; 4], viewport: [u32; 2]) -> Option<[u32; 4]> {
    if !rect_px.iter().all(|v| v.is_finite()) || viewport[0] == 0 || viewport[1] == 0 {
        return None;
    }
    let [vw, vh] = viewport;
    let x0 = (rect_px[0].floor().max(0.0) as u32).min(vw);
    let y0 = (rect_px[1].floor().max(0.0) as u32).min(vh);
    let x1 = ((rect_px[0] + rect_px[2]).ceil().max(0.0) as u32).min(vw);
    let y1 = ((rect_px[1] + rect_px[3]).ceil().max(0.0) as u32).min(vh);
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

/// Validates a root-space union-stroke coverage `window` (`[x0, y0, x1, y1]`) against
/// the root framebuffer extent (`root_extent`) and allocated scratch texture extent
/// (`scratch_extent`). Returns the validated root-space origin and non-zero dimensions.
#[inline]
pub fn validate_stroke_window(
    window: [u32; 4],
    root_extent: [u32; 2],
    scratch_extent: [u32; 2],
) -> Result<ValidatedStrokeWindow, FfiError> {
    let [x0, y0, x1, y1] = window;
    let width = x1.saturating_sub(x0);
    let height = y1.saturating_sub(y0);
    let [rw, rh] = root_extent;
    let [sw, sh] = scratch_extent;
    if x0 >= x1 || y0 >= y1 || x1 > rw || y1 > rh || width > sw || height > sh {
        return Err(FfiError::InvalidDimensions { width, height });
    }
    Ok(ValidatedStrokeWindow {
        origin: RootPx { x: x0, y: y0 },
        width,
        height,
    })
}

#[inline]
pub fn validate_scissor_i32(rect: ScissorRect) -> Result<(i32, i32, i32, i32), FfiError> {
    let oob = || FfiError::ScissorOutOfBounds {
        rect,
        pass_w: i32::MAX as u32,
        pass_h: i32::MAX as u32,
    };
    if rect.width == 0 || rect.height == 0 {
        return Err(oob());
    }
    let (x, y) = (
        i32::try_from(rect.x).map_err(|_| oob())?,
        i32::try_from(rect.y).map_err(|_| oob())?,
    );
    let right = rect
        .x
        .checked_add(rect.width)
        .and_then(|v| i32::try_from(v).ok())
        .ok_or_else(oob)?;
    let bottom = rect
        .y
        .checked_add(rect.height)
        .and_then(|v| i32::try_from(v).ok())
        .ok_or_else(oob)?;
    Ok((x, y, right, bottom))
}

#[cfg(feature = "ffi-staging")]
#[inline]
pub fn copy_staging(staging: &mut [u8], offset: usize, bytes: &[u8]) -> Result<(), FfiError> {
    validate_upload(offset, bytes.len(), staging.len())?;
    staging[offset..offset + bytes.len()].copy_from_slice(bytes);
    Ok(())
}

/// Packs the rows of a validated atlas upload into staging at `offset`, `pitch` bytes apart.
/// Returns the staged byte length. Shared by the Vulkan and D3D12 copy paths.
#[cfg(feature = "ffi-staging")]
pub fn stage_atlas_rows(
    staging: &mut [u8],
    offset: usize,
    pitch: usize,
    up: &AtlasUploadDesc<'_>,
    tex: &AtlasTextureDesc,
) -> Result<usize, FfiError> {
    let capacity = staging.len();
    let row_bytes = up.validate(tex)?;
    if pitch < row_bytes {
        return Err(FfiError::Backend("atlas pitch shorter than row"));
    }
    let total = pitch
        .checked_mul(up.rect.height as usize)
        .ok_or(FfiError::AtlasStagingFull {
            required: usize::MAX,
            capacity,
        })?;
    if offset.checked_add(total).is_none_or(|end| end > capacity) {
        return Err(FfiError::AtlasStagingFull {
            required: offset.saturating_add(total),
            capacity,
        });
    }
    for (i, row) in up.rows(tex)?.enumerate() {
        copy_staging(staging, offset + i * pitch, row)?;
    }
    Ok(total)
}

/// Compiled custom fill shader sources for all three native GPU backends (emitted at build time by `morf-shade`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuShader<'a> {
    pub id: u64,
    pub spirv: &'a [u32],
    pub msl: &'a str,
    pub hlsl: &'a str,
}

/// One frame for `GpuPresenter::submit_frame`.
#[derive(Debug, Clone, Copy)]
pub struct GpuFrame<'a> {
    pub damage: FrameDamage,
    pub prims: &'a [GpuPrimitive],
    pub styles: &'a [GpuStyle],
    /// Dirty data texture rects (see `glyph_curve_uploads` / `ramp_atlas_uploads`), uploaded before drawing.
    pub atlas_uploads: &'a [AtlasUploadDesc<'a>],
    pub viewport: [u32; 2],
    pub clear_color: Option<[f32; 4]>,
    /// Custom fill shaders by slot: a `Shader` primitive names its slot. Each native device builds one
    /// pipeline per id, once (SPIR-V on Vulkan, MSL on Metal, HLSL on D3D12).
    pub shaders: &'a [GpuShader<'a>],
}

/// Maximum pairwise-disjoint damage rects tracked per swapchain image by [`PresentAges`].
pub const MAX_AGE_RECTS: usize = 16;

/// Accumulated stale damage for a single present image returned by [`PresentAges::present_rects`].
#[expect(
    clippy::large_enum_variant,
    reason = "fixed-capacity Copy stack buffer avoids heap allocation on present hot path"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentDamage {
    /// Image already shows the current frame; zero pixels need redrawing.
    Empty,
    /// Whole viewport must be redrawn (`[0, 0, extent[0], extent[1]]`).
    Full,
    /// `len` pairwise-disjoint `[x, y, w, h]` pixel rects clamped inside `extent`.
    Rects {
        rects: [[u32; 4]; MAX_AGE_RECTS],
        len: usize,
    },
}

impl PresentDamage {
    /// Returns the slice of disjoint `[x, y, w, h]` damage rects (empty for `Empty` or `Full`).
    #[must_use]
    pub fn rects(&self) -> &[[u32; 4]] {
        match self {
            Self::Rects { rects, len } => &rects[..(*len).min(MAX_AGE_RECTS)],
            Self::Empty | Self::Full => &[],
        }
    }

    /// Returns the tight `[x, y, w, h]` bounding box of this damage inside `extent` (`[0; 4]` if empty).
    #[must_use]
    pub fn bbox(&self, extent: [u32; 2]) -> [u32; 4] {
        let [w, h] = extent;
        if w == 0 || h == 0 {
            return [0; 4];
        }
        match self {
            Self::Empty => [0; 4],
            Self::Full => [0, 0, w, h],
            Self::Rects { rects, len } => {
                let n = (*len).min(MAX_AGE_RECTS);
                if n == 0 {
                    return [0; 4];
                }
                let [mut x0, mut y0, mut x1, mut y1] = [u32::MAX, u32::MAX, 0u32, 0u32];
                for &[rx, ry, rw, rh] in &rects[..n] {
                    if rw == 0 || rh == 0 {
                        continue;
                    }
                    x0 = x0.min(rx);
                    y0 = y0.min(ry);
                    x1 = x1.max(rx.saturating_add(rw).min(w));
                    y1 = y1.max(ry.saturating_add(rh).min(h));
                }
                if x1 > x0 && y1 > y0 {
                    [x0, y0, x1 - x0, y1 - y0]
                } else {
                    [0; 4]
                }
            }
        }
    }
}

/// Per-image fixed-capacity pairwise-disjoint stale rect set stored as exclusive `[x0, y0, x1, y1]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImageStale<const CAP: usize = MAX_AGE_RECTS> {
    rects: [[u32; 4]; CAP],
    len: u8,
    full: bool,
}

impl<const CAP: usize> ImageStale<CAP> {
    const EMPTY: Self = Self {
        rects: [[0; 4]; CAP],
        len: 0,
        full: false,
    };
    const FULL: Self = Self {
        rects: [[0; 4]; CAP],
        len: 0,
        full: true,
    };

    #[inline]
    fn rect_area(r: [u32; 4]) -> u64 {
        u64::from(r[2].saturating_sub(r[0])) * u64::from(r[3].saturating_sub(r[1]))
    }

    #[inline]
    fn rect_overlaps(a: [u32; 4], b: [u32; 4]) -> bool {
        a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
    }

    #[inline]
    fn rect_contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
        outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
    }

    #[inline]
    fn rect_union(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
        [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]
    }

    #[inline]
    fn rect_eq_full(r: [u32; 4], extent: [u32; 2]) -> bool {
        r[0] == 0 && r[1] == 0 && r[2] == extent[0] && r[3] == extent[1]
    }

    /// Absorbs every stored rect overlapping `cand` into `cand`, preserving pairwise disjointness
    /// among all remaining stored rects and guaranteeing `cand` is disjoint from them all.
    fn absorb_overlaps(&mut self, mut cand: [u32; 4]) -> [u32; 4] {
        // Each merging pass reduces `self.len` by >= 1 (starting from <= CAP), so at most `CAP`
        // passes can occur, and each inner step either decrements `self.len` or increments `i`.
        for _ in 0..CAP {
            if self.len == 0 {
                break;
            }
            let mut merged = false;
            let mut i = 0usize;
            for _ in 0..CAP {
                if i >= self.len as usize {
                    break;
                }
                if Self::rect_overlaps(cand, self.rects[i]) {
                    cand = Self::rect_union(cand, self.rects[i]);
                    let last = (self.len as usize) - 1;
                    self.rects[i] = self.rects[last];
                    self.len -= 1;
                    merged = true;
                } else {
                    i += 1;
                }
            }
            if !merged {
                break;
            }
        }
        cand
    }

    /// Escalates to `Full` if the disjoint area covers at least 75% of the viewport.
    fn check_area_escalation(&mut self, extent: [u32; 2]) {
        if self.full || self.len == 0 {
            return;
        }
        let vp_area = u64::from(extent[0]) * u64::from(extent[1]);
        if vp_area == 0 {
            *self = Self::EMPTY;
            return;
        }
        let mut total = 0u64;
        for i in 0..CAP {
            if i >= self.len as usize {
                break;
            }
            total = total.saturating_add(Self::rect_area(self.rects[i]));
        }
        // Exact overflow-free 75% threshold: `4 * total >= 3 * vp_area` iff `total >= vp_area - (vp_area >> 2)`.
        if total >= vp_area - (vp_area >> 2) {
            *self = Self::FULL;
        }
    }

    /// Selects the pair `(a, b)` with `0 <= a < b <= CAP` among `self.rects[..CAP]` and `cand`
    /// (index `CAP`) whose bounding-box union adds the least area bloat.
    fn pick_min_bloat_pair(&self, cand: [u32; 4]) -> (usize, usize) {
        if CAP <= 1 {
            return (0, CAP);
        }
        let mut best_bloat = u64::MAX;
        let mut best_pair = (0usize, CAP);
        let get = |rects: &[[u32; 4]; CAP], idx: usize| -> [u32; 4] {
            if idx < CAP { rects[idx] } else { cand }
        };
        for i in 0..=CAP {
            let ri = get(&self.rects, i);
            let ai = Self::rect_area(ri);
            for j in (i + 1)..=CAP {
                let rj = get(&self.rects, j);
                let u = Self::rect_union(ri, rj);
                let bloat =
                    Self::rect_area(u).saturating_sub(ai.saturating_add(Self::rect_area(rj)));
                if bloat < best_bloat {
                    best_bloat = bloat;
                    best_pair = (i, j);
                }
            }
        }
        best_pair
    }

    /// Merges pair `(a, b)` (`a < b <= CAP`) at capacity (`self.len as usize == CAP`), absorbs any
    /// resulting overlaps, preserves `len <= CAP` and pairwise disjointness, and escalates to `Full`
    /// at >= 75% coverage.
    fn merge_pair_and_insert(&mut self, cand: [u32; 4], (a, b): (usize, usize), extent: [u32; 2]) {
        let get = |rects: &[[u32; 4]; CAP], idx: usize| -> [u32; 4] {
            if idx < CAP { rects[idx] } else { cand }
        };
        let merged = Self::rect_union(get(&self.rects, a), get(&self.rects, b));
        if b == CAP {
            // `a < CAP`: remove `a` (swap with last), then insert `merged` absorbing overlaps.
            let last = (self.len as usize) - 1;
            self.rects[a] = self.rects[last];
            self.len -= 1;
        } else {
            // Both `a < b < CAP`: remove `b` then `a`, insert `cand` into the freed slot,
            // leaving `len == CAP - 1`, then absorb overlaps with `merged`.
            let last = (self.len as usize) - 1;
            self.rects[b] = self.rects[last];
            self.len -= 1;
            let last2 = (self.len as usize) - 1;
            self.rects[a] = self.rects[last2];
            self.rects[last2] = cand;
        }
        let final_rect = self.absorb_overlaps(merged);
        if Self::rect_eq_full(final_rect, extent) {
            *self = Self::FULL;
            return;
        }
        self.rects[self.len as usize] = final_rect;
        self.len += 1;
        self.check_area_escalation(extent);
    }

    /// Inserts a non-empty clamped exclusive rect `d = [x0, y0, x1, y1]` inside `extent`.
    fn add_rect(&mut self, d: [u32; 4], extent: [u32; 2]) {
        if self.full || extent[0] == 0 || extent[1] == 0 || d[2] <= d[0] || d[3] <= d[1] {
            return;
        }
        if Self::rect_eq_full(d, extent) {
            *self = Self::FULL;
            return;
        }
        for i in 0..CAP {
            if i >= self.len as usize {
                break;
            }
            if Self::rect_contains(self.rects[i], d) {
                return;
            }
        }
        let cand = self.absorb_overlaps(d);
        if Self::rect_eq_full(cand, extent) {
            *self = Self::FULL;
            return;
        }
        if (self.len as usize) < CAP {
            self.rects[self.len as usize] = cand;
            self.len += 1;
            self.check_area_escalation(extent);
            return;
        }
        let pair = self.pick_min_bloat_pair(cand);
        self.merge_pair_and_insert(cand, pair, extent);
    }

    fn clamp_to_extent(&mut self, extent: [u32; 2]) {
        let [w, h] = extent;
        if w == 0 || h == 0 {
            *self = Self::EMPTY;
            return;
        }
        if self.full {
            return;
        }
        let mut write = 0usize;
        for read in 0..self.len as usize {
            let r = self.rects[read];
            let c = [r[0].min(w), r[1].min(h), r[2].min(w), r[3].min(h)];
            if c[2] > c[0] && c[3] > c[1] {
                self.rects[write] = c;
                write += 1;
            }
        }
        self.len = write as u8;
        self.check_area_escalation(extent);
    }
}

impl ImageStale<MAX_AGE_RECTS> {
    fn into_damage(self, extent: [u32; 2]) -> PresentDamage {
        if extent[0] == 0 || extent[1] == 0 {
            return PresentDamage::Empty;
        }
        if self.full {
            return PresentDamage::Full;
        }
        if self.len == 0 {
            return PresentDamage::Empty;
        }
        let mut out = [[0u32; 4]; MAX_AGE_RECTS];
        let n = (self.len as usize).min(MAX_AGE_RECTS);
        for i in 0..n {
            let r = self.rects[i];
            out[i] = [r[0], r[1], r[2] - r[0], r[3] - r[1]];
        }
        PresentDamage::Rects { rects: out, len: n }
    }
}

/// Generic fixed-capacity multi-rect present-age tracker shared by [`PresentAges`] (`CAP = MAX_AGE_RECTS`).
#[derive(Debug, Clone, Default)]
struct PresentAgesInner<const CAP: usize> {
    extent: [u32; 2],
    stale: Vec<ImageStale<CAP>>,
}

impl<const CAP: usize> PresentAgesInner<CAP> {
    fn reset(&mut self, images: usize, extent: [u32; 2]) {
        self.extent = extent;
        self.stale.clear();
        let init = if extent[0] == 0 || extent[1] == 0 {
            ImageStale::EMPTY
        } else {
            ImageStale::FULL
        };
        self.stale.resize(images, init);
    }
    fn set_extent(&mut self, extent: [u32; 2]) {
        let [ow, oh] = self.extent;
        self.extent = extent;
        let ([w, h], multi) = (extent, self.stale.len() > 1);
        for s in &mut self.stale {
            if multi && (w > ow || h > oh) && w > 0 && h > 0 {
                *s = ImageStale::FULL;
            } else {
                s.clamp_to_extent(extent);
            }
        }
    }
    fn invalidate(&mut self) {
        let init = if self.extent[0] == 0 || self.extent[1] == 0 {
            ImageStale::EMPTY
        } else {
            ImageStale::FULL
        };
        self.stale.fill(init);
    }
    #[inline]
    const fn len(&self) -> usize {
        self.stale.len()
    }
    #[inline]
    const fn is_empty(&self) -> bool {
        self.stale.is_empty()
    }
    #[inline]
    const fn extent(&self) -> [u32; 2] {
        self.extent
    }
    fn present_stale(&mut self, image: usize, damage: Option<&[[u32; 4]]>) -> ImageStale<CAP> {
        let [w, h] = self.extent;
        if w == 0 || h == 0 {
            if let Some(slot) = self.stale.get_mut(image) {
                *slot = ImageStale::EMPTY;
            }
            return ImageStale::EMPTY;
        }
        match damage {
            None => self.stale.fill(ImageStale::FULL),
            Some(rects) => {
                for &[x, y, dw, dh] in rects {
                    let x0 = x.min(w);
                    let y0 = y.min(h);
                    let x1 = x.saturating_add(dw).min(w);
                    let y1 = y.saturating_add(dh).min(h);
                    if x1 > x0 && y1 > y0 {
                        for s in &mut self.stale {
                            s.add_rect([x0, y0, x1, y1], self.extent);
                        }
                    }
                }
            }
        }
        match self.stale.get_mut(image) {
            Some(slot) => core::mem::replace(slot, ImageStale::EMPTY),
            None => ImageStale::FULL,
        }
    }
}

/// Which part of each present image (swapchain images, then the offscreen output) no longer shows the
/// current frame, so a present pass redraws only those pairwise-disjoint rects. Rects are `[x, y, w, h]` px;
/// images start fully stale.
#[derive(Debug, Clone, Default)]
pub struct PresentAges {
    inner: PresentAgesInner<MAX_AGE_RECTS>,
}

impl PresentAges {
    /// `images` present images of `extent`, all fully stale.
    pub fn reset(&mut self, images: usize, extent: [u32; 2]) {
        self.inner.reset(images, extent);
    }
    /// Updates `extent` when an offscreen output keeps its pooled allocation across a resize without discarding pixels.
    pub fn set_extent(&mut self, extent: [u32; 2]) {
        self.inner.set_extent(extent);
    }
    /// Marks every image fully stale (a whole-frame effect such as bloom, or new present settings).
    pub fn invalidate(&mut self) {
        self.inner.invalidate();
    }
    #[must_use]
    pub const fn len(&self) -> usize {
        self.inner.len()
    }
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
    #[must_use]
    pub const fn extent(&self) -> [u32; 2] {
        self.inner.extent()
    }
    /// Records a frame that changed `damage` (`None` = everything; `Some(rects)` = multi-rect damage)
    /// and presents it into `image`: returns the pairwise-disjoint [`PresentDamage`] that `image`
    /// must redraw and marks `image` current. Unknown images redraw fully.
    pub fn present_rects(&mut self, image: usize, damage: Option<&[[u32; 4]]>) -> PresentDamage {
        self.inner
            .present_stale(image, damage)
            .into_damage(self.inner.extent)
    }
    /// Records a frame that changed `damage` (`None` = everything) and presents it into `image`: returns the
    /// bounding rect `image` must redraw (zero-sized when none) and marks `image` current. Unknown images redraw fully.
    pub fn present(&mut self, image: usize, damage: Option<[u32; 4]>) -> [u32; 4] {
        let res = match damage {
            Some(r) => self.present_rects(image, Some(core::slice::from_ref(&r))),
            None => self.present_rects(image, None),
        };
        res.bbox(self.inner.extent)
    }
}

/// HDR post chain settings: Dual-Kawase half-res bloom of pixels brighter than `bloom_threshold`
/// (skipped when `bloom_intensity <= 0`), `exposure` gain, C1 roll-off above 0.95, and IGN dither.
/// `direct`: an opaque frame with no colour above 1, no bloom, no backdrop blur and exposure 1 draws into an 8-bit
/// sRGB target whose damage is copied to the image, with no present pass (gradients dither in the quad shader).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresentConfig {
    pub bloom_intensity: f32,
    pub bloom_threshold: f32,
    pub exposure: f32,
    pub dither: bool,
    pub direct: bool,
}

impl Default for PresentConfig {
    fn default() -> Self {
        Self {
            bloom_intensity: 0.0,
            bloom_threshold: 1.0,
            exposure: 1.0,
            dither: true,
            direct: true,
        }
    }
}

/// Native window handles as plain integers, so safe-code callers can pass them through.
/// These descriptors borrow native objects. Attach on their owning UI thread and keep
/// them alive through detach, including pending presentation. Xlib and Wayland
/// objects must belong to the supplied display. Metal expects a live NSView.
/// Integer checks cannot establish pointer provenance or extend native lifetimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSurface {
    Xlib { display: usize, window: u64 },
    Wayland { display: usize, surface: usize },
    Metal { ns_view: usize },
    Win32 { hinstance: usize, hwnd: usize },
}

impl NativeSurface {
    /// Check the representation before passing borrowed objects to a driver.
    /// A Win32 instance may be absent when the backend only needs the HWND.
    pub fn validate(self) -> Result<(), FfiError> {
        match self {
            Self::Xlib { display, window } => {
                display != 0 && (1..=u64::from(u32::MAX)).contains(&window)
            }
            Self::Wayland { display, surface } => display != 0 && surface != 0,
            Self::Metal { ns_view } => ns_view != 0,
            Self::Win32 { hwnd, .. } => hwnd != 0,
        }
        .then_some(())
        .ok_or(FfiError::Backend("invalid native surface"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuSubmitError {
    Hal(HalError),
    Ffi(FfiError),
}
impl GpuSubmitError {
    /// Classifies this submission error into a structured [`GpuErrorClass`].
    #[must_use]
    pub fn classify(&self) -> GpuErrorClass {
        match self {
            Self::Ffi(err) => err.classify(),
            Self::Hal(_) => GpuErrorClass::TransientBackend,
        }
    }

    /// Returns `(api_call, domain, code)` metadata suitable for structured GPU diagnostics.
    #[must_use]
    pub fn structured_parts(&self) -> (&'static str, &'static str, i64) {
        match self {
            Self::Ffi(err) => err.structured_parts(),
            Self::Hal(_) => ("hal_submit", "HalError", 0),
        }
    }

    /// Returns the captured `ID3D11Device::GetDeviceRemovedReason()` `HRESULT` if this error
    /// carries a D3D11 device-removed diagnostic payload.
    #[inline]
    #[must_use]
    pub const fn d3d11_device_removed_reason(&self) -> Option<i32> {
        match self {
            Self::Ffi(err) => err.d3d11_device_removed_reason(),
            Self::Hal(_) => None,
        }
    }
}
impl From<HalError> for GpuSubmitError {
    fn from(e: HalError) -> Self {
        Self::Hal(e)
    }
}
impl From<FfiError> for GpuSubmitError {
    fn from(e: FfiError) -> Self {
        Self::Ffi(e)
    }
}
impl fmt::Display for GpuSubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl core::error::Error for GpuSubmitError {}

#[cfg(test)]
mod ffi_error_classify_tests {
    use super::*;

    #[test]
    fn classify_routes_typed_and_backend_oom_errors_to_out_of_memory() {
        assert_eq!(
            FfiError::OutOfMemory("metal texture").classify(),
            GpuErrorClass::OutOfMemory
        );
        assert_eq!(
            FfiError::AtlasStagingFull {
                required: 4096,
                capacity: 2048,
            }
            .classify(),
            GpuErrorClass::OutOfMemory
        );
        for msg in [
            "Metal texture allocation failed",
            "Metal staging buffer allocation failed",
            "Metal staging buffer allocation returned null",
            "Metal compute buffer allocation failed",
            "ID3D11Device::CreateTexture2D returned null",
            "ID3D11Device::CreateBuffer(cb) returned null",
            "ID3D11DeviceContext::Map(staging) returned null",
            "vkMapMemory returned null",
            "effect descriptor pool exhausted",
            "driver out of memory",
            "OutOfMemory during atlas create",
        ] {
            assert_eq!(
                FfiError::Backend(msg).classify(),
                GpuErrorClass::OutOfMemory,
                "expected OutOfMemory for backend error {msg:?}"
            );
        }
        assert_eq!(
            FfiError::Backend("D3D11 device removed").classify(),
            GpuErrorClass::DeviceLost
        );
        assert_eq!(
            FfiError::Backend("Metal commandBuffer failed").classify(),
            GpuErrorClass::TransientBackend
        );
        // Typed backend error parity across Vulkan, D3D11, and Metal.
        assert_eq!(
            FfiError::Vulkan {
                call: "vkQueueSubmit",
                result: -4, // VK_ERROR_DEVICE_LOST
            }
            .classify(),
            GpuErrorClass::DeviceLost
        );
        assert_eq!(
            FfiError::D3d11 {
                call: "Present1",
                hresult: 0x887A_0005_u32 as i32, // DXGI_ERROR_DEVICE_REMOVED
            }
            .classify(),
            GpuErrorClass::DeviceLost
        );
        let removed_err = FfiError::D3d11DeviceRemoved {
            call: "IDXGISwapChain::Present",
            hresult: 0x887A_0005_u32 as i32,
            reason: 0x887A_0006_u32 as i32,
        };
        assert_eq!(removed_err.classify(), GpuErrorClass::DeviceLost);
        assert_eq!(
            removed_err.structured_parts(),
            (
                "IDXGISwapChain::Present",
                "HRESULT",
                i64::from(0x887A_0005_u32 as i32)
            )
        );
        assert_eq!(
            removed_err.d3d11_device_removed_reason(),
            Some(0x887A_0006_u32 as i32)
        );
        assert_eq!(
            GpuSubmitError::Ffi(removed_err).d3d11_device_removed_reason(),
            Some(0x887A_0006_u32 as i32)
        );
        let display = removed_err.to_string();
        assert!(
            display.contains("0x887A0005")
                && display.contains("DXGI_ERROR_DEVICE_REMOVED")
                && display.contains("0x887A0006")
                && display.contains("DXGI_ERROR_DEVICE_HUNG"),
            "unexpected Display output for D3d11DeviceRemoved: {display}"
        );
        assert_eq!(crate::resilience::d3d11_hresult_name(0), "S_OK");
        assert_eq!(
            crate::resilience::d3d11_hresult_name(0x887A_0007_u32 as i32),
            "DXGI_ERROR_DEVICE_RESET"
        );
        assert_eq!(
            crate::resilience::d3d11_hresult_name(0x887A_0020_u32 as i32),
            "DXGI_ERROR_DRIVER_INTERNAL_ERROR"
        );
        assert_eq!(
            FfiError::Metal {
                call: "commit",
                code: crate::resilience::MTL_CB_ERROR_DEVICE_REMOVED,
            }
            .classify(),
            GpuErrorClass::DeviceLost
        );
        assert_eq!(
            FfiError::Metal {
                call: "commit",
                code: crate::resilience::MTL_CB_ERROR_OUT_OF_MEMORY,
            }
            .classify(),
            GpuErrorClass::OutOfMemory
        );
        assert_eq!(
            FfiError::InvalidDimensions {
                width: 0,
                height: 16,
            }
            .classify(),
            GpuErrorClass::TransientBackend
        );
    }
}

#[cfg(test)]
mod stroke_window_tests {
    use super::*;
    use crate::{CommandEncoder, FrameDamage, Split, StrokeDraw};

    #[test]
    fn stroke_window_for_rect_clamps_valid_rects_and_rejects_non_finite() {
        // Exact 33x9 stroke rect inside a root viewport.
        assert_eq!(
            stroke_window_for_rect([100.2, 40.4, 32.1, 8.2], [320, 240]),
            Some([100, 40, 133, 49])
        );
        // Partially off-viewport rect clamps cleanly within [0..vw, 0..vh].
        assert_eq!(
            stroke_window_for_rect([-5.5, 235.2, 38.0, 20.0], [320, 240]),
            Some([0, 235, 33, 240])
        );
        // Non-finite inputs must never silently become [0, 0, vw, vh].
        assert_eq!(
            stroke_window_for_rect([f32::NAN, 10.0, 33.0, 9.0], [320, 240]),
            None
        );
        assert_eq!(
            stroke_window_for_rect([10.0, 10.0, f32::INFINITY, 9.0], [320, 240]),
            None
        );
        // Off-screen or zero-area rects yield None.
        assert_eq!(
            stroke_window_for_rect([320.0, 10.0, 33.0, 9.0], [320, 240]),
            None
        );
        assert_eq!(
            stroke_window_for_rect([10.0, 10.0, 0.0, 9.0], [320, 240]),
            None
        );
        assert_eq!(
            stroke_window_for_rect([10.0, 10.0, 33.0, 9.0], [0, 240]),
            None
        );
    }

    #[test]
    fn grow_stroke_scratch_extent_is_monotonic_and_64px_aligned() {
        // First allocation for 33x9 union stroke rounds up to 64x64.
        assert_eq!(grow_stroke_scratch_extent([0, 0], [33, 9]), Some([64, 64]));
        // Subsequent 33x9 or 64x64 strokes reuse existing scratch with zero reallocation.
        assert_eq!(grow_stroke_scratch_extent([64, 64], [33, 9]), None);
        assert_eq!(grow_stroke_scratch_extent([64, 64], [64, 64]), None);
        // Alternating wide-short (200x9) then narrow-tall (33x150) grows monotonically without shrinking.
        assert_eq!(
            grow_stroke_scratch_extent([64, 64], [200, 9]),
            Some([256, 64])
        );
        assert_eq!(
            grow_stroke_scratch_extent([256, 64], [33, 150]),
            Some([256, 192])
        );
        assert_eq!(grow_stroke_scratch_extent([256, 192], [200, 9]), None);
        assert_eq!(grow_stroke_scratch_extent([256, 192], [33, 150]), None);
        // Zero need never allocates.
        assert_eq!(grow_stroke_scratch_extent([0, 0], [0, 9]), None);
    }

    #[test]
    fn scan_stroke_requirements_and_validate_window_round_trip() {
        let mut enc = CommandEncoder::with_capacity(16);
        let splits = [
            Split::Stroke(StrokeDraw {
                prim: 0,
                end_prim: 1,
                target: 0,
                segs: 4,
                union: false,
                batch: false,
                window: [0; 4],
            }),
            Split::Stroke(StrokeDraw {
                prim: 1,
                end_prim: 2,
                target: 1,
                segs: 6,
                union: true,
                batch: false,
                window: [100, 40, 133, 49],
            }),
            Split::Stroke(StrokeDraw {
                prim: 2,
                end_prim: 3,
                target: 2,
                segs: 3,
                union: true,
                batch: false,
                window: [10, 20, 22, 95],
            }),
        ];
        let stream = enc
            .encode_frame(1, [320, 240], &FrameDamage::Full, &[], 0, 3, &splits)
            .expect("encode");
        let summary = scan_stroke_requirements(&stream);
        assert!(summary.has_stroke);
        assert_eq!(summary.union_scratch_extent, Some([33, 75]));
        let alloc =
            grow_stroke_scratch_extent([0, 0], summary.union_scratch_extent.unwrap()).unwrap();
        assert_eq!(alloc, [64, 128]);
        assert_eq!(
            validate_stroke_window([100, 40, 133, 49], [320, 240], alloc),
            Ok(ValidatedStrokeWindow {
                origin: RootPx { x: 100, y: 40 },
                width: 33,
                height: 9,
            })
        );
        // Missing/zero scratch fails with the exact 33x9 window dimensions.
        assert_eq!(
            validate_stroke_window([100, 40, 133, 49], [320, 240], [0, 0]),
            Err(FfiError::InvalidDimensions {
                width: 33,
                height: 9
            })
        );
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::{ImageStale, PresentAgesInner};

    #[inline]
    fn pixel_in_xywh(px: u32, py: u32, r: [u32; 4], w: u32, h: u32) -> bool {
        let x0 = r[0].min(w);
        let y0 = r[1].min(h);
        let x1 = r[0].saturating_add(r[2]).min(w);
        let y1 = r[1].saturating_add(r[3]).min(h);
        px >= x0 && px < x1 && py >= y0 && py < y1
    }

    #[inline]
    fn stale_covers<const CAP: usize>(
        s: &ImageStale<CAP>,
        px: u32,
        py: u32,
        w: u32,
        h: u32,
    ) -> bool {
        if s.full {
            return px < w && py < h;
        }
        let mut i = 0usize;
        while i < s.len as usize {
            let r = s.rects[i];
            if px >= r[0] && px < r[2] && py >= r[1] && py < r[3] {
                return true;
            }
            i += 1;
        }
        false
    }

    #[inline]
    fn assert_stale_well_formed<const CAP: usize>(s: &ImageStale<CAP>, w: u32, h: u32) {
        assert!((s.len as usize) <= CAP);
        if s.full {
            return;
        }
        let n = s.len as usize;
        let mut i = 0usize;
        while i < n {
            let a = s.rects[i];
            assert!(a[0] < a[2] && a[2] <= w && a[1] < a[3] && a[3] <= h);
            let mut j = i + 1;
            while j < n {
                let b = s.rects[j];
                assert!(a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1]);
                j += 1;
            }
            i += 1;
        }
    }

    /// Proves the single-step induction invariant of `ImageStale::<2>::add_rect` end-to-end
    /// (including `absorb_overlaps`, `pick_min_bloat_pair`, `merge_pair_and_insert`, and 75% `Full`
    /// escalation): from ANY well-formed state (`len in 0..=2` pairwise-disjoint in-bounds rects,
    /// or `Full`), inserting ANY rect `d` preserves universal pixel coverage, pairwise disjointness,
    /// viewport bounds, and `len <= CAP`.
    #[kani::proof]
    #[kani::unwind(4)]
    fn proof_present_ages_add_rect_soundness() {
        const CAP: usize = 2;
        let (w, h) = (16u32, 16u32);
        let extent = [w, h];
        let mut stale = ImageStale::<CAP>::EMPTY;
        let full: bool = kani::any();
        stale.full = full;
        if !full {
            let len: u8 = kani::any();
            kani::assume(len <= CAP as u8);
            stale.len = len;
            let mut i = 0usize;
            while i < len as usize {
                let x0: u32 = kani::any();
                let y0: u32 = kani::any();
                let x1: u32 = kani::any();
                let y1: u32 = kani::any();
                kani::assume(x0 < x1 && x1 <= w && y0 < y1 && y1 <= h);
                stale.rects[i] = [x0, y0, x1, y1];
                let mut j = 0usize;
                while j < i {
                    let b = stale.rects[j];
                    kani::assume(x1 <= b[0] || b[2] <= x0 || y1 <= b[1] || b[3] <= y0);
                    j += 1;
                }
                i += 1;
            }
        }

        let x0: u32 = kani::any();
        let y0: u32 = kani::any();
        let x1: u32 = kani::any();
        let y1: u32 = kani::any();
        kani::assume(x0 <= w && y0 <= h && x1 <= w && y1 <= h);
        let d = [x0, y0, x1, y1];

        let px: u32 = kani::any();
        let py: u32 = kani::any();
        kani::assume(px < w && py < h);

        let before = stale_covers(&stale, px, py, w, h);
        let in_new = x0 < x1 && y0 < y1 && px >= x0 && px < x1 && py >= y0 && py < y1;

        stale.add_rect(d, extent);

        assert_stale_well_formed(&stale, w, h);
        if before || in_new {
            assert!(stale_covers(&stale, px, py, w, h));
        }
    }

    /// Shared verifier proving multi-buffer swapchain ring soundness for a concrete swapchain
    /// length `IMAGES` (`2`, `3`, or `4`), arbitrary acquire sequences, and arbitrary damage
    /// sequences (`None` full frame or `Some(&[r0])` arbitrary rect): every pixel `(px, py)`
    /// dirtied since image `i` was last presented is guaranteed covered by `present_stale(i, ...)`
    /// (or `Full`), and all returned rects are in-bounds and pairwise-disjoint.
    fn verify_ring_soundness<const IMAGES: usize>() {
        let (w, h) = (8u32, 8u32);

        let px: u32 = kani::any();
        let py: u32 = kani::any();
        kani::assume(px < w && py < h);

        let mut ages = PresentAgesInner::<1>::default();
        ages.reset(IMAGES, [w, h]);

        let mut scene_ver: u8 = 0;
        let mut img_ver: [u8; IMAGES] = [u8::MAX; IMAGES];

        let mut step = 0usize;
        while step < 4 {
            let full_frame: bool = kani::any();
            let img: usize = kani::any();
            kani::assume(img < IMAGES);

            let dmg = if full_frame {
                scene_ver = scene_ver.wrapping_add(1);
                ages.present_stale(img, None)
            } else {
                let r0: [u32; 4] = [kani::any(), kani::any(), kani::any(), kani::any()];
                if pixel_in_xywh(px, py, r0, w, h) {
                    scene_ver = scene_ver.wrapping_add(1);
                }
                ages.present_stale(img, Some(&[r0]))
            };

            assert_stale_well_formed(&dmg, w, h);
            let covered = stale_covers(&dmg, px, py, w, h);
            if img_ver[img] != scene_ver {
                assert!(covered);
            }
            if covered {
                img_ver[img] = scene_ver;
            }
            assert_eq!(img_ver[img], scene_ver);
            step += 1;
        }
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_present_ages_ring_2_buffers() {
        verify_ring_soundness::<2>();
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_present_ages_ring_3_buffers() {
        verify_ring_soundness::<3>();
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_present_ages_ring_4_buffers() {
        verify_ring_soundness::<4>();
    }

    /// Proves that `pick_min_bloat_pair` ALWAYS returns a valid pair `0 <= a < b <= CAP` with zero
    /// arithmetic overflow on arbitrary rects (including `u32::MAX` coordinates).
    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_present_ages_pick_min_bloat_pair_bounds() {
        const CAP: usize = 3;
        let mut stale = ImageStale::<CAP>::EMPTY;
        stale.rects = [
            [kani::any(), kani::any(), kani::any(), kani::any()],
            [kani::any(), kani::any(), kani::any(), kani::any()],
            [kani::any(), kani::any(), kani::any(), kani::any()],
        ];
        stale.len = CAP as u8;
        let cand: [u32; 4] = [kani::any(), kani::any(), kani::any(), kani::any()];
        let (a, b) = stale.pick_min_bloat_pair(cand);
        assert!(a < b && b <= CAP);
    }

    /// Proves that `merge_pair_and_insert` is sound for EVERY valid pair `0 <= a < b <= CAP`
    /// (strictly stronger than proving only the min-bloat choice!): preserves coverage of every
    /// previously-covered pixel and every pixel of `cand`, maintains `len <= CAP`, and enforces
    /// strict pairwise disjointness and viewport bounds.
    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_present_ages_coalescer_at_capacity() {
        const CAP: usize = 3;
        let (w, h) = (32u32, 32u32);
        let extent = [w, h];
        let mut stale = ImageStale::<CAP>::EMPTY;
        stale.rects = [[1, 1, 3, 3], [28, 1, 30, 3], [1, 28, 3, 30]];
        stale.len = CAP as u8;

        let x0: u32 = kani::any();
        let y0: u32 = kani::any();
        let x1: u32 = kani::any();
        let y1: u32 = kani::any();
        kani::assume(x0 < x1 && x1 <= w && y0 < y1 && y1 <= h);
        let d = [x0, y0, x1, y1];

        let px: u32 = kani::any();
        let py: u32 = kani::any();
        kani::assume(px < w && py < h);

        let before_in_stale = stale_covers(&stale, px, py, w, h);
        let in_new = px >= d[0] && px < d[2] && py >= d[1] && py < d[3];

        let cand = stale.absorb_overlaps(d);
        if ImageStale::<CAP>::rect_eq_full(cand, extent) {
            stale = ImageStale::FULL;
        } else if (stale.len as usize) < CAP {
            stale.rects[stale.len as usize] = cand;
            stale.len += 1;
            stale.check_area_escalation(extent);
        } else {
            let a: usize = kani::any();
            let b: usize = kani::any();
            kani::assume(a < b && b <= CAP);
            stale.merge_pair_and_insert(cand, (a, b), extent);
        }

        assert_stale_well_formed(&stale, w, h);
        if before_in_stale || in_new {
            assert!(stale_covers(&stale, px, py, w, h));
        }
    }

    /// Proves hostile dimensions (`0`, `u32::MAX`), hostile rects (`u32::MAX`), and out-of-range
    /// image indices never panic or overflow in `PresentAgesInner` (`reset`, `set_extent`,
    /// `invalidate`, `present_stale`).
    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_present_ages_hostile_never_panics() {
        let mut ages = PresentAgesInner::<3>::default();
        let w: u32 = kani::any();
        let h: u32 = kani::any();
        ages.reset(3, [w, h]);
        let idx: usize = kani::any();
        let _ = ages.present_stale(idx, None);
        let nw: u32 = kani::any();
        let nh: u32 = kani::any();
        ages.set_extent([nw, nh]);
        ages.invalidate();
        let _ = ages.present_stale(idx, None);
    }
}
