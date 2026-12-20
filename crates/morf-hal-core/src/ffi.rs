//! Native GPU command-stream executors (Vulkan, Metal, Direct3D 12), the
//! `dispatch_stream` bridge from [`crate::CommandEncoder`] streams, a
//! zero-dependency recording verifier, and the [`GpuPresenter`] frame path.

#[cfg(feature = "ffi-staging")]
use crate::atlas::AtlasTextureDesc;
use crate::atlas::{AtlasTextureId, AtlasUploadDesc, AtlasUploadRect};
use crate::resilience::{GpuErrorClass, classify_d3d11_hresult, classify_vulkan_result};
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GpuCommand<'a> {
    BeginRenderPass(RenderPassDesc),
    BindPipeline(PipelineId),
    SetScissor(ScissorRect),
    UploadSlice { offset: usize, bytes: &'a [u8] },
    UploadAtlasRect(AtlasUploadDesc<'a>),
    DrawInstanced(DrawCall),
    BackdropBlur(BackdropBarrier),
    DrawStroke(StrokeDraw),
    BindShader(Option<u32>, crate::BlendMode),
    PushLayer(u32),
    PopLayer(u32),
    EndRenderPass,
    Present(SurfaceId),
}

#[derive(Debug, Default)]
pub struct CommandStream<'a> {
    commands: Vec<GpuCommand<'a>>,
}

impl<'a> CommandStream<'a> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }
    pub fn push(&mut self, cmd: GpuCommand<'a>) {
        self.commands.push(cmd);
    }
    #[must_use]
    pub fn as_slice(&self) -> &[GpuCommand<'a>] {
        &self.commands
    }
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
    NoHardwareAdapter(FallbackReason),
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
            Self::NoHardwareAdapter(_) => GpuErrorClass::DeviceLost,
            Self::Backend(msg) => {
                if msg.contains("device removed")
                    || msg.contains("device lost")
                    || msg.contains("DEVICE_REMOVED")
                    || msg.contains("DEVICE_LOST")
                {
                    GpuErrorClass::DeviceLost
                } else if msg.contains("out of memory") || msg.contains("OutOfMemory") {
                    GpuErrorClass::OutOfMemory
                } else if msg.contains("surface lost") || msg.contains("SURFACE_LOST") {
                    GpuErrorClass::SurfaceLost
                } else if msg.contains("out of date") || msg.contains("swapchain") {
                    GpuErrorClass::SwapchainOutOfDate
                } else {
                    GpuErrorClass::TransientBackend
                }
            }
            _ => GpuErrorClass::TransientBackend,
        }
    }
}

impl fmt::Display for FfiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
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

    fn execute_stream(&mut self, stream: &CommandStream<'_>) -> Result<(), FfiError> {
        for &cmd in stream.as_slice() {
            match cmd {
                GpuCommand::BeginRenderPass(d) => self.begin_render_pass(d)?,
                GpuCommand::BindPipeline(id) => self.bind_pipeline(id)?,
                GpuCommand::SetScissor(r) => self.set_scissor(r)?,
                GpuCommand::UploadSlice { offset, bytes } => {
                    self.upload_slice(offset, bytes)?;
                }
                GpuCommand::UploadAtlasRect(u) => self.upload_atlas_rect(u)?,
                GpuCommand::DrawInstanced(d) => self.draw_instanced(d)?,
                GpuCommand::BackdropBlur(b) => self.backdrop_blur(b)?,
                GpuCommand::DrawStroke(s) => self.draw_stroke(s)?,
                GpuCommand::BindShader(s, b) => self.bind_shader(s, b)?,
                GpuCommand::PushLayer(l) => self.push_layer(l)?,
                GpuCommand::PopLayer(l) => self.pop_layer(l)?,
                GpuCommand::EndRenderPass => self.end_render_pass()?,
                GpuCommand::Present(s) => self.present(s)?,
            }
        }
        self.finish()
    }
}

pub use FfiExecutor as FfiCommandExecutor;

/// Totals from one [`dispatch_stream`] call.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DispatchStats {
    pub commands: usize,
    pub draw_calls: usize,
    pub uploaded_bytes: usize,
    pub copied_bytes: usize,
    pub atlas_uploads: usize,
    pub atlas_bytes: usize,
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

/// Summary of stroke commands in a [`CommandStream`] used by all GPU backends to pre-size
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
    let mut summary = StrokeStreamSummary::default();
    for cmd in stream.commands() {
        if let crate::GpuCommand::DrawStroke(s) = cmd {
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
    }
    summary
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
#[allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]
#[inline]
pub fn copy_staging(
    staging_ptr: *mut u8,
    capacity: usize,
    offset: usize,
    bytes: &[u8],
) -> Result<(), FfiError> {
    if staging_ptr.is_null() {
        return Err(FfiError::Backend("null staging buffer"));
    }
    validate_upload(offset, bytes.len(), capacity)?;
    if !bytes.is_empty() {
        // SAFETY: `staging_ptr` is non-null and maps at least `capacity` writable bytes (executor
        // constructor contract); `offset + len <= capacity` was checked above; `bytes` is a live
        // Rust slice that cannot alias device-mapped memory.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), staging_ptr.add(offset), bytes.len())
        };
    }
    Ok(())
}

/// Packs the rows of a validated atlas upload into staging at `offset`, `pitch` bytes apart.
/// Returns the staged byte length. Shared by the Vulkan and D3D12 copy paths.
#[cfg(feature = "ffi-staging")]
pub fn stage_atlas_rows(
    staging_ptr: *mut u8,
    capacity: usize,
    offset: usize,
    pitch: usize,
    up: &AtlasUploadDesc<'_>,
    tex: &AtlasTextureDesc,
) -> Result<usize, FfiError> {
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
        copy_staging(staging_ptr, capacity, offset + i * pitch, row)?;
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

/// One frame for [`GpuPresenter::submit_frame`].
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

/// Which part of each present image (swapchain images, then the offscreen output) no longer shows the
/// current frame, so a present pass redraws only that. Rects are `[x, y, w, h]` px; images start fully stale.
#[derive(Debug, Clone, Default)]
pub struct PresentAges {
    extent: [u32; 2],
    stale: Vec<[u32; 4]>,
}

impl PresentAges {
    /// `images` present images of `extent`, all fully stale.
    pub fn reset(&mut self, images: usize, extent: [u32; 2]) {
        self.extent = extent;
        self.stale.clear();
        self.stale.resize(images, [0, 0, extent[0], extent[1]]);
    }
    /// Updates `extent` when an offscreen output keeps its pooled allocation across a resize without discarding pixels.
    pub fn set_extent(&mut self, extent: [u32; 2]) {
        let [ow, oh] = self.extent;
        self.extent = extent;
        // Clamp existing stale rects to the new extent; on multi-buffer swapchains, grow marks exposed edges stale.
        let ([w, h], multi) = (extent, self.stale.len() > 1);
        for s in &mut self.stale {
            if s[2] > s[0] && s[3] > s[1] {
                *s = [s[0].min(w), s[1].min(h), s[2].min(w), s[3].min(h)];
            }
            if multi && (w > ow || h > oh) {
                *s = [0, 0, w, h];
            }
        }
    }
    /// Marks every image fully stale (a whole-frame effect such as bloom, or new present settings).
    pub fn invalidate(&mut self) {
        let [w, h] = self.extent;
        self.stale.fill([0, 0, w, h]);
    }
    #[must_use]
    pub const fn len(&self) -> usize {
        self.stale.len()
    }
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.stale.is_empty()
    }
    /// Records a frame that changed `damage` (`None` = everything) and presents it into `image`: returns the
    /// rect `image` must redraw (zero-sized when none) and marks `image` current. Unknown images redraw fully.
    pub fn present(&mut self, image: usize, damage: Option<[u32; 4]>) -> [u32; 4] {
        let [w, h] = self.extent;
        let d = damage.map_or([0, 0, w, h], |[x, y, dw, dh]| {
            [
                x.min(w),
                y.min(h),
                x.saturating_add(dw).min(w),
                y.saturating_add(dh).min(h),
            ]
        });
        let empty = |r: [u32; 4]| r[2] <= r[0] || r[3] <= r[1];
        for s in &mut self.stale {
            if !empty(d) {
                *s = if empty(*s) {
                    d
                } else {
                    [
                        s[0].min(d[0]),
                        s[1].min(d[1]),
                        s[2].max(d[2]),
                        s[3].max(d[3]),
                    ]
                };
            }
        }
        let r = self
            .stale
            .get_mut(image)
            .map_or([0, 0, w, h], core::mem::take);
        if empty(r) {
            [0; 4]
        } else {
            [r[0], r[1], r[2] - r[0], r[3] - r[1]]
        }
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
/// The caller keeps every handle alive until [`GpuPresenter::detach_surface`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSurface {
    Xlib { display: usize, window: u64 },
    Wayland { display: usize, surface: usize },
    Metal { ns_view: usize },
    Win32 { hinstance: usize, hwnd: usize },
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
