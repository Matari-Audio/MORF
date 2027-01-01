//! Typed `objc2-metal` backend (single unified `MetalTypedExecutor` and macOS `MetalDevice`).

#[cfg(all(target_os = "macos", feature = "scene3d"))]
use crate::scene3d;
use crate::{POST_MSL_SRC, QUAD_MSL_SRC, STROKE_MSL_SRC};
#[cfg(target_os = "macos")]
use crate::{compute, effects};
use morf_hal_core::BlendMode;
#[cfg(target_os = "macos")]
use morf_hal_core::atlas::{AtlasFormat, AtlasTextureId};
use morf_hal_core::atlas::{AtlasTextureDesc, AtlasUploadDesc, AtlasUploadRect};
#[cfg(target_os = "macos")]
use morf_hal_core::compute::{
    ComputeBufferDesc, ComputeBufferId, ComputeCapability, ComputeOp, ComputePipelineDesc,
    ComputePipelineId,
};
#[cfg(target_os = "macos")]
use morf_hal_core::effects::GpuLayer;
#[cfg(target_os = "macos")]
use morf_hal_core::ffi::{
    DispatchStats, DrawCall, FfiExecutor, GpuShader, LayerOrigin, NativeSurface, PipelineId,
    PresentAges, PresentConfig, SurfaceId, dispatch_stream, f16_to_f32, grow_stroke_scratch_extent,
    validate_stroke_window,
};
use morf_hal_core::ffi::{
    FfiError, PresentOutcome, RenderPassDesc, ScissorRect, copy_staging, stage_atlas_rows,
    validate_pass_dims,
};
#[cfg(target_os = "macos")]
use morf_hal_core::ffi::{GpuLimits, SurfaceVisibilitySnapshot, validate_texture_extent_2d};
#[cfg(target_os = "macos")]
use morf_hal_core::resilience::DriverFingerprint;
use morf_hal_core::resilience::{AdapterProbeInfo, GpuErrorClass};
#[cfg(all(target_os = "macos", feature = "scene3d"))]
use morf_hal_core::scene3d::{
    MeshBufferDesc, MeshBufferId, Scene3dBufferUpload, Scene3dCapability, Scene3dExecutor,
    Scene3dPass, Scene3dPipelineDesc, Scene3dPipelineId, Scene3dReceipt, Scene3dTargetDesc,
    Scene3dTargetId,
};
#[cfg(target_os = "macos")]
use morf_hal_core::{
    AdapterFilter, AdapterInfo, BackdropBarrier, DeviceType, FallbackReason, HalAsyncErrorWake,
    HalStageHook, HalWatchdogStage, HardwareSelection, StrokeDraw, atlas_uploads_bytes,
    with_hal_stage,
};

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// Process-wide quarantine latched when a Metal `MTLBinaryArchive` causes pipeline creation to
/// fail on an incompatible driver (e.g. macOS 13 Intel + AMD RX 580) while archive-free creation
/// succeeds. Prevents subsequent surfaces in the same session from reusing the poisoned archive.
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
static METAL_BINARY_ARCHIVE_QUARANTINED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) enum PsoArchiveOutcome {
    BuiltWithArchive,
    BuiltWithoutArchive { quarantined: bool },
}

/// Builds a Metal pipeline state, retrying once without a binary archive when archive-assisted
/// creation fails, quarantining the archive for the rest of the session, and deleting any corrupt
/// on-disk archive file so future plugin launches do not hit the same error again.
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) fn build_pso_with_archive_fallback<P, A, E>(
    archive: &mut Option<A>,
    archive_path: Option<&std::path::Path>,
    quarantined_flag: &AtomicBool,
    mut create: impl FnMut(Option<&A>) -> Result<P, E>,
    mut on_archive_failure: impl FnMut(&E),
) -> Result<(P, PsoArchiveOutcome), E> {
    if quarantined_flag.load(Ordering::Acquire) {
        *archive = None;
        if let Some(p) = archive_path {
            let _ = std::fs::remove_file(p);
        }
    }
    if let Some(arch) = archive.as_ref() {
        match create(Some(arch)) {
            Ok(pso) => return Ok((pso, PsoArchiveOutcome::BuiltWithArchive)),
            Err(first_err) => {
                on_archive_failure(&first_err);
                match create(None) {
                    Ok(pso) => {
                        *archive = None;
                        quarantined_flag.store(true, Ordering::Release);
                        if let Some(p) = archive_path {
                            let _ = std::fs::remove_file(p);
                        }
                        return Ok((
                            pso,
                            PsoArchiveOutcome::BuiltWithoutArchive { quarantined: true },
                        ));
                    }
                    Err(second_err) => {
                        *archive = None;
                        return Err(second_err);
                    }
                }
            }
        }
    }
    let pso = create(None)?;
    Ok((
        pso,
        PsoArchiveOutcome::BuiltWithoutArchive { quarantined: false },
    ))
}

/// Maps a dynamic `NSError.domain` string onto a stable `&'static str` carried in `Copy`
/// [`FfiError::PipelineCreationFailed`].
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) fn classify_ns_error_domain(domain: &str) -> &'static str {
    match domain {
        "MTLLibraryErrorDomain" => "MTLLibraryErrorDomain",
        "MTLCommandBufferErrorDomain" => "MTLCommandBufferErrorDomain",
        "MTLBinaryArchiveDomain" => "MTLBinaryArchiveDomain",
        "MTLPipelineErrorDomain" => "MTLPipelineErrorDomain",
        "AGXMetal" => "AGXMetal",
        "NSCocoaErrorDomain" => "NSCocoaErrorDomain",
        d if d.contains("BinaryArchive") => "MTLBinaryArchiveDomain",
        d if d.contains("Library") => "MTLLibraryErrorDomain",
        d if d.contains("Pipeline") => "MTLPipelineErrorDomain",
        d if d.contains("Shader") || d.contains("Compiler") => "MTLCompilerErrorDomain",
        d if d.contains("AMD") => "AMDMetalDriver",
        _ => "NSError",
    }
}

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
const fn domain_to_tag(domain: &'static str) -> u8 {
    match domain.as_bytes() {
        b"MTLCommandBufferErrorDomain" => 0,
        b"MTLLibraryErrorDomain" => 1,
        b"MTLBinaryArchiveDomain" => 2,
        b"MTLPipelineErrorDomain" => 3,
        b"AGXMetal" => 4,
        b"NSCocoaErrorDomain" => 5,
        b"MTLCompilerErrorDomain" => 6,
        b"AMDMetalDriver" => 7,
        _ => 8,
    }
}

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
const fn tag_to_domain(tag: u8) -> &'static str {
    match tag {
        0 => "MTLCommandBufferErrorDomain",
        1 => "MTLLibraryErrorDomain",
        2 => "MTLBinaryArchiveDomain",
        3 => "MTLPipelineErrorDomain",
        4 => "AGXMetal",
        5 => "NSCocoaErrorDomain",
        6 => "MTLCompilerErrorDomain",
        7 => "AMDMetalDriver",
        _ => "NSError",
    }
}

/// Snapshot of an asynchronous `MTLCommandBuffer` error observed from `addCompletedHandler:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) struct AsyncCbErrorSnapshot {
    pub status: isize,
    pub error_code: isize,
    pub frame_no: u64,
    pub is_auxiliary: bool,
    pub domain: &'static str,
}

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
impl AsyncCbErrorSnapshot {
    /// Returns `Some(frame_no)` for render frame command buffers and `None` for auxiliary
    /// clear/initialization submissions so auxiliary failures never retire unrelated render slots.
    #[inline]
    #[must_use]
    pub(crate) const fn render_frame_no(&self) -> Option<u64> {
        if self.is_auxiliary {
            None
        } else {
            Some(self.frame_no)
        }
    }
}

/// Lock-free, zero-allocation state shared between `MetalDevice` and Metal's completion thread.
///
/// State machine on `state`: `0 = Empty`, `1 = Updating`, `2 = Ready`.
#[derive(Debug, Default)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) struct AsyncCbErrorState {
    state: AtomicU8,
    has_error: AtomicBool,
    status: AtomicIsize,
    error_code: AtomicIsize,
    frame_no: AtomicU64,
    is_auxiliary: AtomicBool,
    domain_tag: AtomicU8,
}

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
impl AsyncCbErrorState {
    const EMPTY: u8 = 0;
    const UPDATING: u8 = 1;
    const READY: u8 = 2;

    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Records the first unconsumed render-frame async command-buffer error without locks or heap
    /// allocations.
    pub(crate) fn record_error(
        &self,
        status: isize,
        error_code: isize,
        frame_no: u64,
        domain: &'static str,
    ) -> bool {
        self.record_inner(status, error_code, frame_no, false, domain)
    }

    /// Records the first unconsumed auxiliary (non-render-frame) command-buffer error with a
    /// distinct identity (`is_auxiliary = true`) so it never collides with or retires render slots.
    pub(crate) fn record_auxiliary_error(
        &self,
        status: isize,
        error_code: isize,
        domain: &'static str,
    ) -> bool {
        self.record_inner(status, error_code, 0, true, domain)
    }

    fn record_inner(
        &self,
        status: isize,
        error_code: isize,
        frame_no: u64,
        is_auxiliary: bool,
        domain: &'static str,
    ) -> bool {
        if self
            .state
            .compare_exchange(
                Self::EMPTY,
                Self::UPDATING,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_err()
        {
            return false;
        }
        self.status.store(status, Ordering::Relaxed);
        self.error_code.store(error_code, Ordering::Relaxed);
        self.frame_no.store(frame_no, Ordering::Relaxed);
        self.is_auxiliary.store(is_auxiliary, Ordering::Relaxed);
        self.domain_tag
            .store(domain_to_tag(domain), Ordering::Relaxed);
        self.has_error.store(true, Ordering::Release);
        self.state.store(Self::READY, Ordering::Release);
        true
    }

    /// Returns whether an unconsumed async command-buffer error is latched.
    #[inline]
    #[must_use]
    pub(crate) fn has_error(&self) -> bool {
        self.has_error.load(Ordering::Acquire)
    }

    /// Atomically consumes the latched async command-buffer error, if any.
    pub(crate) fn take(&self) -> Option<AsyncCbErrorSnapshot> {
        if !self.has_error.load(Ordering::Acquire) {
            return None;
        }
        if self
            .state
            .compare_exchange(
                Self::READY,
                Self::UPDATING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return None;
        }
        let snap = AsyncCbErrorSnapshot {
            status: self.status.load(Ordering::Relaxed),
            error_code: self.error_code.load(Ordering::Relaxed),
            frame_no: self.frame_no.load(Ordering::Relaxed),
            is_auxiliary: self.is_auxiliary.load(Ordering::Relaxed),
            domain: tag_to_domain(self.domain_tag.load(Ordering::Relaxed)),
        };
        self.has_error.store(false, Ordering::Release);
        self.state.store(Self::EMPTY, Ordering::Release);
        Some(snap)
    }

    /// Clears a latched error only if it belongs to render `frame_no` (prevents double-reporting
    /// when `wait_slot` already observed the same failed command buffer synchronously, while never
    /// clearing an auxiliary clear error).
    pub(crate) fn clear_if_frame(&self, frame_no: u64) {
        if !self.has_error.load(Ordering::Acquire) {
            return;
        }
        if self
            .state
            .compare_exchange(
                Self::READY,
                Self::UPDATING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            if !self.is_auxiliary.load(Ordering::Relaxed)
                && self.frame_no.load(Ordering::Relaxed) == frame_no
            {
                self.has_error.store(false, Ordering::Release);
                self.state.store(Self::EMPTY, Ordering::Release);
            } else {
                self.state.store(Self::READY, Ordering::Release);
            }
        }
    }
}

/// Single-winner coordination latch shared between a submitted `MetalSlot` (synchronous
/// `wait_slot`) and its `MTLCommandBuffer::addCompletedHandler:` block so the exact same failed
/// command buffer is recorded and recovered at most once regardless of arrival order.
#[derive(Debug, Default)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) struct FrameErrorClaim(AtomicBool);

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
impl FrameErrorClaim {
    #[inline]
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// Atomically claims error-reporting ownership for this command buffer.
    /// Returns `true` for the single winner and `false` for the losing observer.
    #[inline]
    #[must_use]
    pub(crate) fn try_claim(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }

    /// Releases a previously acquired claim (e.g., when `AsyncCbErrorState` is already occupied by
    /// an earlier unconsumed failure so synchronous `wait_slot` can still surface this frame).
    #[inline]
    pub(crate) fn release(&self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Records an async command-buffer error into `state` iff `claim` has not already been won by
/// synchronous `wait_slot`. Returns `true` iff this call claimed and stored the frame error.
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
#[inline]
pub(crate) fn record_async_cb_error_once(
    claim: &FrameErrorClaim,
    state: &AsyncCbErrorState,
    status: isize,
    frame_no: u64,
    read_error: impl FnOnce() -> (&'static str, isize),
) -> bool {
    if !claim.try_claim() {
        return false;
    }
    let (domain, error_code) = read_error();
    if !state.record_error(status, error_code, frame_no, domain) {
        claim.release();
        return false;
    }
    true
}

/// Returns `true` iff `async_err` belongs to render slot `slot_frame` and should retire it.
///
/// Auxiliary clear submissions have `render_frame_no() == None` and MUST NEVER retire an unrelated
/// render slot or advance render completion accounting (`R2-01`).
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
#[inline]
#[must_use]
pub(crate) const fn retire_matching_render_slot(
    async_err: &AsyncCbErrorSnapshot,
    slot_frame: u64,
) -> bool {
    matches!(async_err.render_frame_no(), Some(frame_no) if frame_no == slot_frame)
}

/// Lock-free completion failure flag attached to an asynchronously cleared cached texture
/// (`dummy_tex`, `zero_tile`, `scene3d.dummy_tex`).
#[derive(Debug, Clone)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) struct AsyncClearFlag(Arc<AtomicBool>);

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
impl AsyncClearFlag {
    #[inline]
    #[must_use]
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    #[inline]
    #[must_use]
    pub(crate) fn is_failed(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    #[inline]
    #[must_use]
    pub(crate) fn clone_arc(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

/// Cached texture initialized asynchronously on the GPU, paired with its completion-failure flag.
///
/// Before reusing the cached texture, callers invoke [`Self::invalidate_if_failed`] so any
/// non-`Completed` GPU completion status immediately drops and invalidates the cached texture
/// (`J12`).
#[derive(Debug)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) struct AsyncClearedTex<T> {
    entry: Option<(T, AsyncClearFlag)>,
}

impl<T> Default for AsyncClearedTex<T> {
    fn default() -> Self {
        Self { entry: None }
    }
}

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
impl<T> AsyncClearedTex<T> {
    #[cfg(any(
        test,
        all(target_os = "macos", feature = "metal-ffi", feature = "scene3d")
    ))]
    #[inline]
    #[must_use]
    pub(crate) fn is_present(&self) -> bool {
        self.entry.is_some()
    }

    #[inline]
    pub(crate) fn insert(&mut self, tex: T, failed: AsyncClearFlag) {
        self.entry = Some((tex, failed));
    }

    /// Drops and invalidates the cached texture if its async clear completion handler reported any
    /// non-`Completed` status. Returns `true` when a failed entry was evicted.
    #[inline]
    pub(crate) fn invalidate_if_failed(&mut self) -> bool {
        if self.entry.as_ref().is_some_and(|(_, f)| f.is_failed()) {
            self.entry = None;
            true
        } else {
            false
        }
    }

    #[inline]
    pub(crate) fn as_deref(&self) -> Option<&T::Target>
    where
        T: core::ops::Deref,
    {
        self.entry.as_ref().map(|(tex, _)| &**tex)
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.entry = None;
    }
}

/// Processes completion of an auxiliary (non-render-frame) clear command buffer (`R2-01` + `J12`):
///
/// - On `status == completed_status`, leaves `failed_flag` clear and returns `false`.
/// - On ANY non-completed status, sets `failed_flag = true`, latches `device_lost_flag = true` if
///   the error classifies as `DeviceLost`, and records an auxiliary error into `error_state`
///   without touching any render frame number, drawable counter, or present count.
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
#[inline]
pub(crate) fn handle_aux_clear_completion(
    status: isize,
    completed_status: isize,
    failed_flag: &AtomicBool,
    error_state: &AsyncCbErrorState,
    device_lost_flag: &AtomicBool,
    read_error: impl FnOnce() -> (&'static str, isize),
) -> bool {
    if status == completed_status {
        return false;
    }
    failed_flag.store(true, Ordering::Release);
    let (domain, code) = read_error();
    let ffi_err = FfiError::Metal {
        call: "auxiliary clear completion failed",
        code,
    };
    if ffi_err.classify() == GpuErrorClass::DeviceLost {
        device_lost_flag.store(true, Ordering::Release);
    }
    error_state.record_auxiliary_error(status, code, domain)
}

/// Saturating decrement for an in-flight presented `CAMetalDrawable` counter.
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
#[inline]
pub(crate) fn decrement_in_flight_drawables(counter: &AtomicUsize) {
    loop {
        let cur = counter.load(Ordering::Acquire);
        let Some(next) = cur.checked_sub(1) else {
            return;
        };
        if counter
            .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return;
        }
    }
}

/// RAII reservation for one in-flight `CAMetalDrawable` submission.
///
/// Caps concurrently submitted drawables to `maximumDrawableCount` so normal submission bursts
/// back off cleanly before calling `CAMetalLayer::nextDrawable()` (which can block the DAW main
/// thread for up to Apple's 1 s timeout). Note that the counter decrements on GPU command-buffer
/// completion rather than compositor drawable-pool return, so it bounds submitted drawables
/// cleanly without guaranteeing compositor pool return. Dropping the guard on any early return or
/// encoding error before `commit()` automatically releases the slot; calling [`Self::disarm`]
/// after `commit()` transfers release ownership to the command buffer's `addCompletedHandler:`
/// block.
#[derive(Debug)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
pub(crate) struct InFlightDrawableGuard {
    counter: Arc<AtomicUsize>,
    armed: bool,
}

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "exercised on macOS and in cross-platform unit tests"
    )
)]
impl InFlightDrawableGuard {
    #[must_use]
    pub(crate) fn try_acquire(counter: &Arc<AtomicUsize>, max_drawables: usize) -> Option<Self> {
        let cap = max_drawables.max(1);
        loop {
            let cur = counter.load(Ordering::Acquire);
            if cur >= cap {
                return None;
            }
            if counter
                .compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(Self {
                    counter: Arc::clone(counter),
                    armed: true,
                });
            }
        }
    }

    #[inline]
    pub(crate) fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for InFlightDrawableGuard {
    fn drop(&mut self) {
        if self.armed {
            decrement_in_flight_drawables(&self.counter);
        }
    }
}

/// macOS `<dlfcn.h>` `RTLD_NOW` flag (`0x2`).
pub const DARWIN_RTLD_NOW: core::ffi::c_int = 0x2;
/// macOS `<dlfcn.h>` `RTLD_LOCAL` flag (`0x4`); omitting it on macOS defaults to `RTLD_GLOBAL`.
pub const DARWIN_RTLD_LOCAL: core::ffi::c_int = 0x4;
/// Combined `dlopen` flags for macOS framework loads (`RTLD_NOW | RTLD_LOCAL`).
pub const DARWIN_DLOPEN_FLAGS: core::ffi::c_int = DARWIN_RTLD_NOW | DARWIN_RTLD_LOCAL;

/// Minimum macOS major version supported by the Metal GPU backend (Big Sur, macOS 11.0).
///
/// Older macOS versions (10.15 Catalina and earlier) fall back cleanly to the CPU renderer
/// before any Metal device creation or probe call runs.
pub const MIN_METAL_MACOS_MAJOR: u32 = 11;

/// Returns whether a macOS major version meets the minimum floor for Metal GPU presentation.
#[inline]
#[must_use]
pub const fn macos_supports_metal_gpu(major: u32) -> bool {
    major >= MIN_METAL_MACOS_MAJOR
}

/// Parses a `kern.osproductversion` string (e.g. `"10.15.8"` -> `Some(10)`, `"11.0"` -> `Some(11)`)
/// into a macOS major version.
///
/// Returns `None` for the macOS 11+ `SYSTEM_VERSION_COMPAT=1` compatibility shim (`"10.16"`),
/// signaling the caller to resolve the true version from `kern.osrelease`.
#[cfg(any(target_os = "macos", test))]
#[inline]
#[must_use]
fn parse_macos_product_major(version: &str) -> Option<u32> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    if major == 10
        && parts
            .next()
            .and_then(|minor| minor.parse::<u32>().ok())
            .is_some_and(|minor| minor >= 16)
    {
        return None;
    }
    Some(major)
}

/// Maps a Darwin `kern.osrelease` string (e.g. `"19.6.0"` -> `Some(10)`, `"20.0.0"` -> `Some(11)`,
/// `"22.6.0"` -> `Some(13)`) to the corresponding macOS major version floor.
#[cfg(any(target_os = "macos", test))]
#[inline]
#[must_use]
fn parse_darwin_release_macos_major(release: &str) -> Option<u32> {
    let darwin_major = release.trim().split('.').next()?.parse::<u32>().ok()?;
    if darwin_major < 20 {
        Some(10)
    } else {
        Some(darwin_major - 9)
    }
}

/// Formats the human-readable Metal adapter tier label.
#[cfg(any(target_os = "macos", test))]
#[inline]
#[must_use]
const fn metal_tier_label(unified: bool, low_power: bool, is_aarch64: bool) -> &'static str {
    if unified && is_aarch64 {
        "Metal (Apple Silicon Unified)"
    } else if unified {
        "Metal (Unified)"
    } else if low_power {
        "Metal (Integrated GPU)"
    } else {
        "Metal (Discrete GPU)"
    }
}

/// Presentation mode for `CAMetalLayer`: asynchronous 3-frame pipelining at steady state, or
/// synchronous `CoreAnimation` transaction presentation (`presentsWithTransaction = YES`) during live resize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalPresentMode {
    /// Steady-state asynchronous presentation (`[cb presentDrawable:drawable]; [cb commit];`).
    Async,
    /// Synchronous resize presentation (`[cb commit]; [cb waitUntilScheduled]; [drawable present];`).
    Transaction,
}

/// Resolves whether the current frame should present synchronously with `CoreAnimation` transactions.
#[inline]
#[must_use]
pub const fn resolve_present_mode(
    extent_changed: bool,
    view_in_live_resize: bool,
) -> MetalPresentMode {
    if extent_changed || view_in_live_resize {
        MetalPresentMode::Transaction
    } else {
        MetalPresentMode::Async
    }
}

pub use morf_hal_core::SharedDeviceRegistry;

pub const MTL_PRIMITIVE_TYPE_TRIANGLE: usize = 3;
/// Number of frames kept in flight simultaneously (1:1 with `TripleRingBuffer`).
pub const FRAMES_IN_FLIGHT: usize = 3;
/// Floor per-slot atlas staging capacity in bytes (disjoint slice per [`FRAMES_IN_FLIGHT`] slot).
/// Starts at 2 MiB (6 MiB total across 3 slots) and grows on demand up to `maxBufferLength / 4`.
pub const ATLAS_STAGING_BYTES: usize = 2 << 20;
/// Growth step in bytes (4 MiB) when a frame's atlas upload footprint exceeds the current per-slot capacity.
pub const ATLAS_STAGING_GROW_STEP: usize = 4 << 20;
const RING_ALIGN: usize = 256;

pub use morf_hal_core::resilience::{
    MTL_CB_ERROR_ACCESS_REVOKED, MTL_CB_ERROR_DEVICE_REMOVED, MTL_CB_ERROR_INTERNAL,
    MTL_CB_ERROR_INVALID_RESOURCE, MTL_CB_ERROR_MEMORYLESS, MTL_CB_ERROR_NONE,
    MTL_CB_ERROR_NOT_PERMITTED, MTL_CB_ERROR_OUT_OF_MEMORY, MTL_CB_ERROR_PAGE_FAULT,
    MTL_CB_ERROR_STACK_OVERFLOW, MTL_CB_ERROR_TIMEOUT, classify_metal_cb_error,
};

/// Maximum 2D texture dimension for Metal GPU families (`16384` on Apple3+/Mac2+, `8192` on older).
#[inline]
#[must_use]
pub const fn metal_max_texture_dim_2d(supports_16k_family: bool) -> u32 {
    if supports_16k_family { 16_384 } else { 8_192 }
}

/// `NSWindowOcclusionStateVisible` bit (`1 << 1`) from AppKit's `NSWindow.h`.
pub const NS_WINDOW_OCCLUSION_STATE_VISIBLE: u64 = 1 << 1;

/// Maximum consecutive `nextDrawable() == None` frames on a non-hidden attached surface before
/// returning a backend error so the caller can fall back to CPU presentation cleanly.
pub const MAX_CONSECUTIVE_NIL_DRAWABLES: u32 = 8;

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Returns `true` when an embedded macOS view is hosted inside an out-of-process XPC / ViewBridge
/// service host (such as `AUHostingService` / `NSServiceWindow` / `.appex`), where AppKit's
/// `NSWindow.occlusionState` can remain `0` while the remote view is visibly composited.
#[must_use]
pub fn is_out_of_process_macos_host(
    hosted: bool,
    activation_policy_prohibited: bool,
    parent_window_class: Option<&str>,
    process_name: Option<&str>,
    bundle_path: &str,
) -> bool {
    if !hosted {
        return false;
    }
    if activation_policy_prohibited
        || std::path::Path::new(bundle_path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("appex"))
    {
        return true;
    }
    if parent_window_class.is_some_and(|cls| {
        contains_ascii_case_insensitive(cls, "nsservicewindow")
            || contains_ascii_case_insensitive(cls, "viewservice")
            || contains_ascii_case_insensitive(cls, "remoteview")
            || contains_ascii_case_insensitive(cls, "auhosting")
            || contains_ascii_case_insensitive(cls, "tuinswindow")
    }) {
        return true;
    }
    process_name.is_some_and(|name| contains_ascii_case_insensitive(name, "auhostingservice"))
}

/// Updates `has_been_visible` (`wgpu#8309`) and returns `true` iff a Metal surface should be
/// treated as hidden/occluded and skip `nextDrawable()`.
///
/// Never treats an attached non-hidden surface as occluded on out-of-process ViewBridge hosts OR
/// before `NS_WINDOW_OCCLUSION_STATE_VISIBLE` has ever been observed.
#[inline]
#[must_use]
pub fn metal_surface_is_hidden(
    view_hidden: bool,
    has_window: bool,
    occlusion_bits: u64,
    is_out_of_process: bool,
    has_been_visible: &AtomicBool,
) -> bool {
    if has_window && (occlusion_bits & NS_WINDOW_OCCLUSION_STATE_VISIBLE) != 0 {
        has_been_visible.store(true, Ordering::Release);
    }
    view_hidden
        || !has_window
        || (!is_out_of_process
            && has_been_visible.load(Ordering::Acquire)
            && (occlusion_bits & NS_WINDOW_OCCLUSION_STATE_VISIBLE) == 0)
}

/// Returns `true` when an AppKit view's logical bounds are still a `0×0` or `1×1` placeholder
/// (common during deferred AU host view construction before layout settles).
#[inline]
#[must_use]
pub const fn is_placeholder_view_extent(view_w: u32, view_h: u32) -> bool {
    view_w <= 1 || view_h <= 1
}

/// Extends [`metal_surface_is_hidden`] to treat `<= 1 pt` placeholder views as not yet
/// presentable without prematurely latching `has_been_visible` or consuming `nextDrawable()`
/// failure budget before the host completes initial layout.
#[inline]
#[must_use]
pub fn metal_surface_is_hidden_or_placeholder(
    view_hidden: bool,
    has_window: bool,
    occlusion_bits: u64,
    is_out_of_process: bool,
    view_w: u32,
    view_h: u32,
    has_been_visible: &AtomicBool,
) -> bool {
    if is_placeholder_view_extent(view_w, view_h) {
        return true;
    }
    metal_surface_is_hidden(
        view_hidden,
        has_window,
        occlusion_bits,
        is_out_of_process,
        has_been_visible,
    )
}

/// Computes which of the three `post_pipes` slots (`[replace, additive_bloom, src_over_fx]`) must
/// be compiled for a frame.
///
/// Defers the bloom-only additive blend pipeline (`slot 1`) until a frame actually uses bloom so
/// effect-only frames do not pay an unnecessary cold Metal PSO compile.
#[inline]
#[must_use]
pub const fn post_pipe_needed_mask(bloom: bool, has_fx: bool) -> [bool; 3] {
    [bloom || has_fx, bloom, has_fx]
}

/// Computes effective visibility snapshot occlusion bits matching [`metal_surface_is_hidden`],
/// so callers never report occluded when `occlusionState == 0` on an out-of-process ViewBridge
/// host or before `has_been_visible` has ever been observed.
#[inline]
#[must_use]
pub const fn effective_metal_occlusion_bits(
    has_window: bool,
    raw_occlusion_bits: u64,
    is_out_of_process: bool,
    has_been_visible: bool,
) -> u64 {
    if !has_window {
        0
    } else if (raw_occlusion_bits & NS_WINDOW_OCCLUSION_STATE_VISIBLE) != 0 {
        raw_occlusion_bits
    } else if is_out_of_process || !has_been_visible {
        raw_occlusion_bits | NS_WINDOW_OCCLUSION_STATE_VISIBLE
    } else {
        raw_occlusion_bits
    }
}

/// Tracks consecutive `nextDrawable() == None` attempts on a non-hidden attached surface and
/// returns `true` once the bounded failure limit is reached so CPU fallback can engage.
#[inline]
#[must_use]
pub fn track_nil_drawable_escalation(
    consecutive_nil: &mut u32,
    got_drawable: bool,
    hidden: bool,
) -> bool {
    if got_drawable || hidden {
        *consecutive_nil = 0;
        false
    } else {
        *consecutive_nil = consecutive_nil.saturating_add(1);
        *consecutive_nil >= MAX_CONSECUTIVE_NIL_DRAWABLES
    }
}

#[cfg(any(target_os = "macos", test))]
fn required_blit_encoder<T>(
    [width, height]: [u32; 2],
    rects: &[[u32; 4]],
    acquire: impl FnOnce() -> Option<T>,
) -> Result<Option<T>, FfiError> {
    if !rects
        .iter()
        .any(|&[x, y, w, h]| x < width && y < height && w != 0 && h != 0)
    {
        return Ok(None);
    }
    acquire()
        .map(Some)
        .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))
}

#[cfg(any(target_os = "macos", test))]
fn complete_present(count: &AtomicU64, eligible: bool, wake: impl FnOnce()) {
    if eligible && count.fetch_add(1, Ordering::Release) == 0 {
        wake();
    }
}

/// Classifies Metal's surface presentation outcome from hidden state and drawable acquisition.
#[inline]
#[must_use]
pub const fn classify_metal_present_outcome(
    has_surface: bool,
    hidden: bool,
    got_drawable: bool,
) -> PresentOutcome {
    if !has_surface || got_drawable {
        PresentOutcome::Shown
    } else if hidden {
        PresentOutcome::Hidden
    } else {
        PresentOutcome::Retry
    }
}

/// Lightweight properties of an enumerated `MTLDevice` used for deterministic GPU selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetalDeviceCandidate {
    pub low_power: bool,
    pub headless: bool,
    pub removable: bool,
}

impl MetalDeviceCandidate {
    /// Priority rank (lower is preferred):
    /// 0 = attached built-in low-power/integrated GPU (avoids waking dGPU on dual-GPU Intel Macs),
    /// 1 = attached built-in discrete GPU,
    /// 2..3 = attached removable (eGPU) low-power / discrete,
    /// 4..7 = headless devices.
    #[inline]
    #[must_use]
    pub const fn preference_rank(self) -> u8 {
        ((self.headless as u8) << 2) | ((self.removable as u8) << 1) | ((!self.low_power) as u8)
    }
}

/// Selects the preferred `MTLDevice` index from an `MTLCopyAllDevices()` list, preferring
/// non-headless, non-removable low-power integrated GPUs so dual-GPU Intel Macs do not wake
/// the discrete GPU on plugin open.
#[must_use]
pub fn select_preferred_metal_device_index(candidates: &[MetalDeviceCandidate]) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .min_by_key(|&(idx, cand)| (cand.preference_rank(), idx))
        .map(|(idx, _)| idx)
}

/// Returns `true` when `nextDrawable()` may be requested without stalling an occluded window.
#[inline]
#[must_use]
pub const fn should_request_drawable(window_covered: bool) -> bool {
    !window_covered
}

/// Returns `true` when an occluded or nil-drawable frame has no persistent GPU uploads and can
/// safely skip command-buffer encoding and submission entirely.
///
/// When any persistent upload (`atlas`, `record_copies`, `glyph_bake`, or pending compute work)
/// is present, callers mark those uploads sent upon `Ok(..)`, so the frame must still encode and
/// commit to GPU memory with `drawable = None` and `present_tex = None` rather than returning early.
#[inline]
#[must_use]
pub const fn should_skip_covered_encode(
    has_atlas: bool,
    has_record_copies: bool,
    has_glyph_bake: bool,
    has_pending_compute: bool,
) -> bool {
    !(has_atlas || has_record_copies || has_glyph_bake || has_pending_compute)
}

/// Completion state of the recycled ring slot's previous `MTLCommandBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalSlotStatus {
    /// Slot holds no in-flight command buffer.
    Empty,
    /// Previous command buffer reached `Completed` or `Error` and can be retired without blocking.
    Finished,
    /// Previous command buffer is still executing or scheduled on the GPU.
    InFlight,
}

/// Non-blocking preflight action before recycling a Metal frame ring slot on the DAW main thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalSlotPreflight {
    /// Slot is idle or already finished — reclaim without stalling the CPU.
    Ready,
    /// Live surface frame has no persistent uploads and the slot is still in flight — skip
    /// `waitUntilCompleted()` and return [`PresentOutcome::Busy`] so the editor retries next refresh.
    DeferBusy,
    /// Synchronous `waitUntilCompleted()` is required (offscreen/headless render or persistent
    /// GPU uploads that callers mark committed on `Ok`).
    WaitBlocking,
}

/// Decides whether `MetalDevice::execute_inner` can reclaim a ring slot without blocking, defer
/// with [`PresentOutcome::Busy`], or must synchronously wait for completion.
#[inline]
#[must_use]
pub const fn classify_metal_slot_preflight(
    slot_status: MetalSlotStatus,
    can_defer_busy: bool,
) -> MetalSlotPreflight {
    match slot_status {
        MetalSlotStatus::Empty | MetalSlotStatus::Finished => MetalSlotPreflight::Ready,
        MetalSlotStatus::InFlight if can_defer_busy => MetalSlotPreflight::DeferBusy,
        MetalSlotStatus::InFlight => MetalSlotPreflight::WaitBlocking,
    }
}

/// Tracks whether an earlier covered/nil-drawable frame skipped drawing into the persistent
/// Metal target, forcing the next drawn frame to be a full-frame repaint so skipped damage
/// never stays stale after an occlusion backoff.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CoveredSkipLatch {
    stale: bool,
}

impl CoveredSkipLatch {
    /// Creates an unarmed latch.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { stale: false }
    }

    /// Arms the latch when a covered/nil-drawable frame returns early without drawing.
    #[inline]
    pub const fn mark_skipped(&mut self) {
        self.stale = true;
    }

    /// Returns `true` when the persistent target is known to be missing skipped damage.
    #[inline]
    #[must_use]
    pub const fn is_stale(self) -> bool {
        self.stale
    }

    /// Whether the persistent target's previous pixels can safely be reused for partial damage.
    #[inline]
    #[must_use]
    pub const fn keeps_target(self, has_target: bool) -> bool {
        has_target && !self.stale
    }

    /// Whether a partial-damage frame must be rejected with `FfiError::NeedsFullFrame`.
    #[inline]
    #[must_use]
    pub const fn requires_full_frame(self, has_partial_damage: bool) -> bool {
        self.stale && has_partial_damage
    }

    /// Clears the latch once a full frame has actually been encoded and committed into the target.
    #[inline]
    pub const fn on_committed_draw(&mut self, full_frame: bool) {
        if full_frame {
            self.stale = false;
        }
    }
}

/// Returns `true` when `layer.contentsScale()` diverges from the target backing `scale`.
#[inline]
#[must_use]
pub fn should_sync_layer_scale(layer_scale: f64, target_scale: f64) -> bool {
    target_scale.is_finite()
        && target_scale > 0.0
        && (!layer_scale.is_finite() || (layer_scale - target_scale).abs() > 1e-4)
}

/// Returns `true` when `CAMetalLayer.drawableSize` diverges from the target `viewport` extent.
#[inline]
#[must_use]
pub fn should_sync_drawable_size(current_w: f64, current_h: f64, viewport: [u32; 2]) -> bool {
    let tw = f64::from(viewport[0].max(1));
    let th = f64::from(viewport[1].max(1));
    !current_w.is_finite()
        || !current_h.is_finite()
        || (current_w - tw).abs() > 0.5
        || (current_h - th).abs() > 0.5
}

/// Opaque CoreGraphics color space tag matching Apple's
/// `typedef struct CGColorSpace *CGColorSpaceRef;` so Objective-C message sends to
/// `-[CAMetalLayer setColorspace:]` carry the exact `^{CGColorSpace=}` type encoding.
#[cfg(any(all(target_os = "macos", feature = "metal-ffi"), test))]
#[repr(C)]
pub(crate) struct CGColorSpace {
    _priv: [u8; 0],
}

#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
// SAFETY: CoreGraphics defines `typedef struct CGColorSpace *CGColorSpaceRef;`, whose Objective-C
// runtime type encoding is `^{CGColorSpace=}`.
unsafe impl objc2::encode::RefEncode for CGColorSpace {
    const ENCODING_REF: objc2::encode::Encoding =
        objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGColorSpace", &[]));
}

#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
const _: () = {
    const fn str_eq(a: &str, b: &str) -> bool {
        let (ab, bb) = (a.as_bytes(), b.as_bytes());
        if ab.len() != bb.len() {
            return false;
        }
        let mut i = 0;
        while i < ab.len() {
            if ab[i] != bb[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    let enc = <*const CGColorSpace as objc2::encode::Encode>::ENCODING;
    assert!(matches!(
        enc,
        objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct(name, &[]))
            if str_eq(name, "CGColorSpace")
    ));
};

/// RAII ownership guard for an opaque CoreGraphics `CGColorSpaceRef` (or mock pointer in tests)
/// guaranteeing balanced `CGColorSpaceRelease` on every exit path with zero leaks.
#[cfg(any(all(target_os = "macos", feature = "metal-ffi"), test))]
pub(crate) struct ScopedColorSpace<R: FnMut(*mut CGColorSpace)> {
    ptr: core::ptr::NonNull<CGColorSpace>,
    release: R,
}

#[cfg(any(all(target_os = "macos", feature = "metal-ffi"), test))]
impl<R: FnMut(*mut CGColorSpace)> ScopedColorSpace<R> {
    pub(crate) fn from_raw(raw: *mut CGColorSpace, release: R) -> Option<Self> {
        Some(Self {
            ptr: core::ptr::NonNull::new(raw)?,
            release,
        })
    }

    #[inline]
    pub(crate) const fn as_ptr(&self) -> *const CGColorSpace {
        self.ptr.as_ptr().cast_const()
    }
}

#[cfg(any(all(target_os = "macos", feature = "metal-ffi"), test))]
impl<R: FnMut(*mut CGColorSpace)> Drop for ScopedColorSpace<R> {
    fn drop(&mut self) {
        (self.release)(self.ptr.as_ptr());
    }
}

/// Maximum per-slot atlas staging slice allowed for a Metal device's `maxBufferLength`,
/// keeping 3 in-flight slots plus the ring buffer within `maxBufferLength` (e.g. 64 MiB on
/// 256 MiB Intel Macs), aligned down to [`ATLAS_STAGING_GROW_STEP`] when above the floor so
/// [`resolve_atlas_slot_bytes`] never rounds past `maxBufferLength / 4`.
#[inline]
#[must_use]
pub const fn max_atlas_slot_bytes_for_device(max_buffer_len: usize) -> usize {
    let quarter = max_buffer_len / 4;
    if quarter >= ATLAS_STAGING_GROW_STEP {
        (quarter / ATLAS_STAGING_GROW_STEP) * ATLAS_STAGING_GROW_STEP
    } else {
        quarter
    }
}

/// One row-band chunk of an oversized atlas upload sized to fit within a Metal staging ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasRowChunk {
    /// Zero-based starting row inside the source upload rect.
    pub row_offset: u32,
    /// Destination sub-rect inside the target atlas texture.
    pub rect: AtlasUploadRect,
    /// Tightly packed byte count (`rect.height * row_bytes`) required for this chunk's staging buffer.
    pub staged_bytes: usize,
}

/// Zero-allocation iterator partitioning an [`AtlasUploadRect`] into row bands that each fit
/// within `max_chunk_bytes` (so uploads exceeding `maxBufferLength / 4` never fail with
/// `AtlasStagingFull`).
#[derive(Debug, Clone, Copy)]
pub struct AtlasRowChunks {
    base_x: u32,
    base_y: u32,
    width: u32,
    total_rows: u32,
    next_row: u32,
    rows_per_chunk: u32,
    row_bytes: usize,
}

impl AtlasRowChunks {
    /// Plans row-band chunks for `rect` where each chunk's packed byte size is `<= max_chunk_bytes`.
    pub fn try_new(
        rect: AtlasUploadRect,
        row_bytes: usize,
        max_chunk_bytes: usize,
    ) -> Result<Self, FfiError> {
        if rect.height == 0 || row_bytes == 0 {
            return Ok(Self {
                base_x: rect.x,
                base_y: rect.y,
                width: rect.width,
                total_rows: 0,
                next_row: 0,
                rows_per_chunk: 1,
                row_bytes,
            });
        }
        if max_chunk_bytes < row_bytes {
            return Err(FfiError::AtlasStagingFull {
                required: row_bytes,
                capacity: max_chunk_bytes,
            });
        }
        let rows_per_chunk = u32::try_from(max_chunk_bytes / row_bytes)
            .unwrap_or(u32::MAX)
            .max(1);
        Ok(Self {
            base_x: rect.x,
            base_y: rect.y,
            width: rect.width,
            total_rows: rect.height,
            next_row: 0,
            rows_per_chunk,
            row_bytes,
        })
    }
}

impl Iterator for AtlasRowChunks {
    type Item = AtlasRowChunk;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next_row >= self.total_rows {
            return None;
        }
        let remaining = self.total_rows - self.next_row;
        let band_rows = remaining.min(self.rows_per_chunk);
        let row_offset = self.next_row;
        self.next_row += band_rows;
        Some(AtlasRowChunk {
            row_offset,
            rect: AtlasUploadRect {
                x: self.base_x,
                y: self.base_y + row_offset,
                width: self.width,
                height: band_rows,
            },
            staged_bytes: (band_rows as usize) * self.row_bytes,
        })
    }
}

/// Copies a single planned [`AtlasRowChunk`] of `up` into `dst_ptr[0..chunk.staged_bytes]`.
///
/// # Safety
/// `dst_ptr` must be valid for writes of at least `chunk.staged_bytes` contiguous bytes.
pub unsafe fn stage_atlas_chunk_rows(
    dst_ptr: *mut u8,
    row_bytes: usize,
    up: &AtlasUploadDesc<'_>,
    desc: &AtlasTextureDesc,
    chunk: AtlasRowChunk,
) -> Result<usize, FfiError> {
    if dst_ptr.is_null() {
        return Err(FfiError::Backend("null staging buffer"));
    }
    // SAFETY: writable size is guaranteed by the caller.
    let dst = unsafe { core::slice::from_raw_parts_mut(dst_ptr, chunk.staged_bytes) };
    let mut staged = 0usize;
    for (local_row, row) in up
        .rows(desc)?
        .skip(chunk.row_offset as usize)
        .take(chunk.rect.height as usize)
        .enumerate()
    {
        copy_staging(dst, local_row * row_bytes, row)?;
        staged += row_bytes;
    }
    Ok(staged)
}

/// Derives `(max_workgroup_size, max_workgroup_invocations)` from `MTLDevice.maxThreadsPerThreadgroup`.
#[inline]
#[must_use]
pub fn compute_workgroup_limits(width: usize, height: usize, depth: usize) -> ([u32; 3], u32) {
    let w = u32::try_from(width).unwrap_or(u32::MAX).max(1);
    let h = u32::try_from(height).unwrap_or(u32::MAX).max(1);
    let d = u32::try_from(depth).unwrap_or(u32::MAX).max(1);
    let inv = w.max(h).max(d);
    ([w, h, d], inv)
}

/// Computes a deterministic 64-bit FNV-1a hash from stable hardware/OS metadata (never reboot-volatile `registryID`).
#[must_use]
pub fn stable_metal_adapter_hash(
    adapter_name: &str,
    driver_family: &str,
    low_power: bool,
    unified: bool,
    os_version: Option<&str>,
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
    };
    mix(adapter_name.as_bytes());
    mix(driver_family.as_bytes());
    mix(&[u8::from(low_power), u8::from(unified)]);
    if let Some(os) = os_version.map(str::trim).filter(|s| !s.is_empty()) {
        mix(os.as_bytes());
    }
    h
}

/// Derives a reboot-stable non-zero 32-bit device ID for `DriverFingerprint` and `AdapterInfo`.
#[must_use]
pub fn stable_metal_device_id(
    adapter_name: &str,
    driver_family: &str,
    low_power: bool,
    unified: bool,
) -> u32 {
    let h = stable_metal_adapter_hash(adapter_name, driver_family, low_power, unified, None);
    let id = (h as u32) ^ ((h >> 32) as u32);
    if id != 0 { id } else { 1 }
}

/// Formats the macOS Metal driver version string including `kern.osversion` so macOS updates
/// that ship fixed GPU drivers automatically invalidate stale crash-sentinel `.tripped` markers.
///
/// The adapter name is intentionally omitted here because `GpuPresenter::driver_fingerprint()`
/// appends `({adapter_name})` to `adapter_driver_version()`; use [`format_metal_probe_driver_version`]
/// when constructing a standalone probed `DriverFingerprint`.
#[must_use]
pub fn format_metal_driver_version(driver_version: &str, os_version: Option<&str>) -> String {
    match os_version.map(str::trim).filter(|s| !s.is_empty()) {
        Some(os) => format!("{driver_version} [macOS {os}]"),
        None => driver_version.to_owned(),
    }
}

/// Formats a standalone probed `DriverFingerprint::driver_version` to match
/// `GpuPresenter::driver_fingerprint()` (`"{driver_version} ({adapter_name})"`).
#[must_use]
pub fn format_metal_probe_driver_version(driver_version: &str, adapter_name: &str) -> String {
    if !driver_version.is_empty() && !adapter_name.is_empty() && driver_version != adapter_name {
        format!("{driver_version} ({adapter_name})")
    } else if !driver_version.is_empty() {
        driver_version.to_owned()
    } else {
        adapter_name.to_owned()
    }
}

/// Computes a reboot-stable `MTLBinaryArchive` cache key incorporating adapter identity and `kern.osversion`.
#[must_use]
pub fn metal_pipeline_cache_key(
    adapter_name: &str,
    driver_family: &str,
    low_power: bool,
    unified: bool,
    os_version: Option<&str>,
) -> u64 {
    stable_metal_adapter_hash(adapter_name, driver_family, low_power, unified, os_version)
}

/// Lifecycle hook for an open Metal command encoder that must invoke `endEncoding` before drop.
pub trait CommandEncoderLifecycle {
    /// Ends encoding on the underlying command encoder exactly once.
    fn end_encoding(&self);
}

/// RAII guard ensuring an active Metal command encoder always invokes `endEncoding` before
/// release — including on early `?` error returns — preventing Metal's fatal abort-on-unended-encoder
/// assertion from crashing a host DAW.
pub struct ActiveEncoder<E: CommandEncoderLifecycle> {
    enc: Option<E>,
}

impl<E: CommandEncoderLifecycle> core::fmt::Debug for ActiveEncoder<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ActiveEncoder")
            .field("active", &self.enc.is_some())
            .finish()
    }
}

impl<E: CommandEncoderLifecycle> ActiveEncoder<E> {
    #[inline]
    #[must_use]
    pub const fn new(enc: E) -> Self {
        Self { enc: Some(enc) }
    }

    /// Explicitly finishes encoding and releases the encoder.
    #[inline]
    pub fn end(mut self) {
        if let Some(enc) = self.enc.take() {
            enc.end_encoding();
        }
    }
}

impl<E: CommandEncoderLifecycle> core::ops::Deref for ActiveEncoder<E> {
    type Target = E;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.enc
            .as_ref()
            .expect("ActiveEncoder dereferenced after end()")
    }
}

impl<E: CommandEncoderLifecycle> Drop for ActiveEncoder<E> {
    #[inline]
    fn drop(&mut self) {
        if let Some(enc) = self.enc.take() {
            enc.end_encoding();
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MTLScissorRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MTLOrigin {
    pub x: usize,
    pub y: usize,
    pub z: usize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MTLSize {
    pub width: usize,
    pub height: usize,
    pub depth: usize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MTLRegion {
    pub origin: MTLOrigin,
    pub size: MTLSize,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MTLViewport {
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
    pub znear: f64,
    pub zfar: f64,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MTLClearColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}

static CACHE_DIR_OVERRIDE: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

pub use morf_hal_core::cache::{
    CacheSaveTracker, commit_cache_file_if_changed, unique_cache_tmp_path,
};

/// Overrides the on-disk directory used for `MTLBinaryArchive` persistence without mutating process env vars.
/// `Some(Some(dir))` uses `dir`, `Some(None)` disables disk persistence, and `None` restores default lookup.
pub fn set_pipeline_cache_dir(dir: Option<Option<PathBuf>>) {
    if let Ok(mut slot) = CACHE_DIR_OVERRIDE.lock() {
        *slot = dir;
    }
}

/// FNV-1a 64-bit fingerprint over the built-in MSL shader sources (normalizing CRLF to LF)
/// so edits invalidate stale binary archives consistently across line-ending checkouts.
#[must_use]
pub const fn builtin_shader_fingerprint() -> u64 {
    use morf_hal_core::cache::{FNV1A_64_OFFSET_BASIS, fnv1a_mix_lf};
    let h = fnv1a_mix_lf(FNV1A_64_OFFSET_BASIS, QUAD_MSL_SRC.as_bytes());
    let h = fnv1a_mix_lf(h, POST_MSL_SRC.as_bytes());
    fnv1a_mix_lf(h, STROKE_MSL_SRC.as_bytes())
}

/// Resolves the on-disk `MTLBinaryArchive` path keyed by GPU `registry_id` and `shader_fingerprint`.
/// `MORF_PIPELINE_CACHE_DIR=""` disables disk persistence; setting it overrides the cache directory.
#[must_use]
pub fn pipeline_cache_path(registry_id: u64, shader_fingerprint: u64) -> Option<PathBuf> {
    let dir = if let Ok(slot) = CACHE_DIR_OVERRIDE.lock()
        && let Some(over) = slot.as_ref()
    {
        over.clone()?
    } else {
        match std::env::var_os("MORF_PIPELINE_CACHE_DIR") {
            Some(v) if v.is_empty() => return None,
            Some(v) => PathBuf::from(v),
            None => std::env::var_os("XDG_CACHE_HOME")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("morf"))
                .or_else(|| {
                    std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|v| {
                        #[cfg(target_os = "macos")]
                        {
                            PathBuf::from(v).join("Library").join("Caches").join("morf")
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            PathBuf::from(v).join(".cache").join("morf")
                        }
                    })
                })
                .unwrap_or_else(|| std::env::temp_dir().join("morf-metal-cache")),
        }
    };
    Some(dir.join(format!(
        "metal-pso-{registry_id:016x}-{shader_fingerprint:016x}.mtlarc"
    )))
}

/// Resolves the per-slot atlas staging capacity in bytes: never shrinks below
/// `current.max(ATLAS_STAGING_BYTES)` and rounds larger requests up in [`ATLAS_STAGING_GROW_STEP`] steps.
#[inline]
#[must_use]
pub const fn resolve_atlas_slot_bytes(current: usize, requested: usize) -> Option<usize> {
    let floor = if current > ATLAS_STAGING_BYTES {
        current
    } else {
        ATLAS_STAGING_BYTES
    };
    if requested <= floor {
        Some(floor)
    } else {
        requested.checked_next_multiple_of(ATLAS_STAGING_GROW_STEP)
    }
}

/// Computes `(ring_capacity, atlas_slot_bytes, total_staging_capacity)` reserving `FRAMES_IN_FLIGHT`
/// disjoint atlas slices of at least `current_atlas_slot_bytes.max(ATLAS_STAGING_BYTES)` bytes each.
#[inline]
#[must_use]
pub const fn staging_layout_with_atlas(
    ring_len: usize,
    current_atlas_slot_bytes: usize,
    requested_atlas_bytes: usize,
) -> Option<(usize, usize, usize)> {
    let ring = if ring_len < 64 * 1024 {
        64 * 1024
    } else {
        ring_len
    };
    let Some(ring_cap) = ring.checked_next_multiple_of(RING_ALIGN) else {
        return None;
    };
    let Some(atlas_slot_bytes) =
        resolve_atlas_slot_bytes(current_atlas_slot_bytes, requested_atlas_bytes)
    else {
        return None;
    };
    let Some(atlas_total) = atlas_slot_bytes.checked_mul(FRAMES_IN_FLIGHT) else {
        return None;
    };
    let Some(total) = ring_cap.checked_add(atlas_total) else {
        return None;
    };
    Some((ring_cap, atlas_slot_bytes, total))
}

/// Computes `(ring_capacity, total_staging_capacity)` reserving `FRAMES_IN_FLIGHT` disjoint atlas slices
/// at the default [`ATLAS_STAGING_BYTES`] floor.
#[inline]
#[must_use]
pub const fn staging_layout(ring_len: usize) -> Option<(usize, usize)> {
    match staging_layout_with_atlas(ring_len, ATLAS_STAGING_BYTES, 0) {
        Some((ring_cap, _, total)) => Some((ring_cap, total)),
        None => None,
    }
}

/// Byte range `[start, end)` of `slot`'s disjoint atlas staging slice inside the shared staging buffer
/// for a dynamic per-slot capacity of `atlas_slot_bytes`.
#[inline]
#[must_use]
pub const fn atlas_staging_range_for(
    ring_capacity: usize,
    atlas_slot_bytes: usize,
    slot: usize,
) -> (usize, usize) {
    let start = ring_capacity + (slot % FRAMES_IN_FLIGHT) * atlas_slot_bytes;
    (start, start + atlas_slot_bytes)
}

/// Byte range `[start, end)` of `slot`'s disjoint atlas staging slice inside the shared staging buffer
/// at the default [`ATLAS_STAGING_BYTES`] floor.
#[inline]
#[must_use]
pub const fn atlas_staging_range(ring_capacity: usize, slot: usize) -> (usize, usize) {
    atlas_staging_range_for(ring_capacity, ATLAS_STAGING_BYTES, slot)
}

/// Backing storage handle for [`MetalStagingPool`], implemented for `MTLBuffer` on macOS
/// and host memory buffers in cross-platform parity tests.
///
/// # Safety
/// Implementors must guarantee that:
/// - [`Self::staging_ptr`] returns a pointer valid for contiguous reads and writes of at least
///   [`Self::staging_len`] bytes for the entire lifetime of `self` (and disjoint from any other
///   live backing allocation).
/// - Moving `self` into [`MetalStagingPool`] does not invalidate pointers obtained from
///   [`Self::staging_ptr`] after the move.
pub unsafe trait StagingBufferBacking {
    /// Returns a writable pointer to the start of the mapped staging buffer.
    fn staging_ptr(&mut self) -> *mut u8;

    /// Returns the mapped byte length available starting at [`Self::staging_ptr`].
    fn staging_len(&self) -> usize;
}

// SAFETY: `Vec<u8>` owns a unique, heap-allocated buffer of `self.len()` contiguous readable and
// writable bytes whose heap address remains valid across moves of the `Vec` header.
unsafe impl StagingBufferBacking for Vec<u8> {
    #[inline]
    fn staging_ptr(&mut self) -> *mut u8 {
        self.as_mut_ptr()
    }

    #[inline]
    fn staging_len(&self) -> usize {
        self.len()
    }
}

/// Dynamic shared staging buffer manager (`[0..ring_capacity)` + `FRAMES_IN_FLIGHT` disjoint
/// `atlas_slot_bytes` slices) with ring-preserving non-blocking growth and deferred buffer retirement.
#[derive(Debug)]
pub struct MetalStagingPool<B> {
    buf: Option<B>,
    ptr: *mut u8,
    ring_capacity: usize,
    atlas_slot_bytes: usize,
    staging_capacity: usize,
    retired: Vec<(u64, B)>,
}

impl<B> Default for MetalStagingPool<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B> MetalStagingPool<B> {
    /// Creates an empty staging pool with the [`ATLAS_STAGING_BYTES`] per-slot floor.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: None,
            ptr: core::ptr::null_mut(),
            ring_capacity: 0,
            atlas_slot_bytes: ATLAS_STAGING_BYTES,
            staging_capacity: 0,
            retired: Vec::new(),
        }
    }

    /// Returns a reference to the active staging buffer, if allocated.
    #[inline]
    #[must_use]
    pub const fn buffer(&self) -> Option<&B> {
        self.buf.as_ref()
    }

    /// Returns the mapped base pointer of the active staging buffer, or null before allocation.
    #[inline]
    #[must_use]
    pub const fn ptr(&self) -> *mut u8 {
        self.ptr
    }

    /// Current ring region capacity in bytes (`[0..ring_capacity)`).
    #[inline]
    #[must_use]
    pub const fn ring_capacity(&self) -> usize {
        self.ring_capacity
    }

    /// Current per-slot atlas staging capacity in bytes (never below [`ATLAS_STAGING_BYTES`]).
    #[inline]
    #[must_use]
    pub const fn atlas_slot_bytes(&self) -> usize {
        self.atlas_slot_bytes
    }

    /// Total allocated staging buffer capacity in bytes (`ring_capacity + FRAMES_IN_FLIGHT * atlas_slot_bytes`).
    #[inline]
    #[must_use]
    pub const fn staging_capacity(&self) -> usize {
        self.staging_capacity
    }

    /// Number of superseded staging buffers awaiting GPU completion before release.
    #[inline]
    #[must_use]
    pub fn retired_count(&self) -> usize {
        self.retired.len()
    }

    /// Byte range `[start, end)` of `slot`'s disjoint atlas staging slice inside the active staging buffer.
    #[inline]
    #[must_use]
    pub const fn atlas_staging_slice(&self, slot: usize) -> (usize, usize) {
        atlas_staging_range_for(self.ring_capacity, self.atlas_slot_bytes, slot)
    }

    /// Drops superseded staging buffers whose last referencing GPU frame has completed (`<= done_frame`).
    pub fn drain_retired(&mut self, done_frame: u64) {
        while let Some(i) = self
            .retired
            .iter()
            .position(|(last, _)| *last <= done_frame)
        {
            let _ = self.retired.swap_remove(i);
        }
    }

    /// Releases the active and retired staging buffers and resets capacities to the initial floor.
    pub fn clear(&mut self) {
        self.retired.clear();
        self.buf = None;
        self.ptr = core::ptr::null_mut();
        self.ring_capacity = 0;
        self.atlas_slot_bytes = ATLAS_STAGING_BYTES;
        self.staging_capacity = 0;
    }

    /// Ensures the staging buffer holds at least `ring_len` ring bytes plus `FRAMES_IN_FLIGHT` disjoint
    /// atlas slices of at least `atlas_slot_len` bytes (rounded up in [`ATLAS_STAGING_GROW_STEP`] steps
    /// and never shrinking below [`ATLAS_STAGING_BYTES`] or the prior high-water mark).
    ///
    /// When growth occurs while `preserve_ring_bytes > 0`, the existing ring prefix is copied verbatim
    /// into the replacement buffer before the old buffer is retired for deferred release after
    /// `in_flight_frame` drains. On overflow, ceiling violation, or allocation failure, existing state
    /// remains untouched.
    #[allow(clippy::too_many_arguments)]
    pub fn ensure<F>(
        &mut self,
        ring_len: usize,
        atlas_slot_len: usize,
        preserve_ring_bytes: usize,
        in_flight_frame: u64,
        done_frame: u64,
        max_buffer_len: usize,
        alloc: F,
    ) -> Result<(), FfiError>
    where
        B: StagingBufferBacking,
        F: FnOnce(usize) -> Result<B, FfiError>,
    {
        let want_atlas = resolve_atlas_slot_bytes(self.atlas_slot_bytes, atlas_slot_len).ok_or(
            FfiError::AtlasStagingFull {
                required: atlas_slot_len,
                capacity: self.atlas_slot_bytes,
            },
        )?;
        if self.buf.is_some()
            && ring_len <= self.ring_capacity
            && self.atlas_slot_bytes >= want_atlas
        {
            return Ok(());
        }
        let ring_req = ring_len.max(self.ring_capacity);
        let Some((ring_cap, atlas_slot_bytes, total_cap)) =
            staging_layout_with_atlas(ring_req, self.atlas_slot_bytes, atlas_slot_len)
        else {
            return Err(FfiError::AtlasStagingFull {
                required: atlas_slot_len.max(ring_req),
                capacity: self.atlas_slot_bytes,
            });
        };
        if total_cap > max_buffer_len {
            return Err(FfiError::AtlasStagingFull {
                required: atlas_slot_len.max(ring_req),
                capacity: self.atlas_slot_bytes,
            });
        }
        let mut new_buf = alloc(total_cap)?;
        if new_buf.staging_len() < total_cap {
            return Err(FfiError::Backend(
                "Metal staging buffer shorter than requested capacity",
            ));
        }
        let new_ptr = new_buf.staging_ptr();
        if new_ptr.is_null() {
            return Err(FfiError::Backend(
                "Metal staging buffer allocation returned null",
            ));
        }
        let copy_len = preserve_ring_bytes.min(self.ring_capacity).min(ring_cap);
        if copy_len > 0
            && let Some(old_buf) = self.buf.as_mut()
            && old_buf.staging_len() >= copy_len
        {
            let old_ptr = old_buf.staging_ptr();
            if !old_ptr.is_null() {
                // SAFETY: `StagingBufferBacking` guarantees `old_ptr` is valid for reads of at
                // least `old_buf.staging_len() >= copy_len` bytes and `new_ptr` is valid for
                // disjoint writes of at least `new_buf.staging_len() >= total_cap >= ring_cap >= copy_len`
                // bytes.
                unsafe { core::ptr::copy_nonoverlapping(old_ptr, new_ptr, copy_len) };
            }
        }
        if let Some(old_buf) = self.buf.replace(new_buf)
            && in_flight_frame > done_frame
        {
            self.retired.push((in_flight_frame, old_buf));
        }
        self.ptr = self
            .buf
            .as_mut()
            .map_or(core::ptr::null_mut(), StagingBufferBacking::staging_ptr);
        self.ring_capacity = ring_cap;
        self.atlas_slot_bytes = atlas_slot_bytes;
        self.staging_capacity = total_cap;
        Ok(())
    }
}

/// Packs Metal `quad.metal` specialization flags: bit 0 = `LDR`, bit 1 = `HAS_CLIP`.
#[inline]
#[must_use]
pub const fn quad_spec_flags(ldr: bool, has_clip: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1)
}

/// Packs Metal `stroke.metal` specialization flags: bit 0 = `LDR`, bit 1 = `HAS_CLIP`, bit 2 = `STROKE_GRAD`.
#[inline]
#[must_use]
pub const fn stroke_spec_flags(ldr: bool, has_clip: bool, has_stroke_grad: bool) -> u32 {
    (ldr as u32) | ((has_clip as u32) << 1) | ((has_stroke_grad as u32) << 2)
}

/// Conservative default frame specialization bits (`HAS_CLIP | STROKE_GRAD`) when `set_frame_spec` was not called.
pub const DEFAULT_FRAME_SPEC: u32 = 6;

/// Consumes a one-shot per-frame specialization override, defaulting conservatively to [`DEFAULT_FRAME_SPEC`].
#[inline]
#[must_use]
pub fn consume_frame_spec(slot: &mut Option<u32>) -> u32 {
    slot.take().unwrap_or(DEFAULT_FRAME_SPEC)
}

/// Computes union-stroke scratch extent `[width, height]` from `[x0, y0, x1, y1]` without underflow.
#[inline]
#[must_use]
pub const fn stroke_window_extent(window: [u32; 4]) -> [u32; 2] {
    [
        window[2].saturating_sub(window[0]),
        window[3].saturating_sub(window[1]),
    ]
}

/// Which shader resource slots an active Metal render pipeline declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalBindProfile {
    /// Built-in `quad.metal`: VS buf 0/2; FS buf 0/1/2/3, tex 0/1/3/5, samp 0.
    Quad,
    /// Custom `morf-shade` fill shader: adds FS tex 2/4 (`BACKDROP`/`SHADER_DATA`).
    CustomShader,
    /// Built-in `stroke.metal`: VS buf 0/1/2/3; FS buf 1/2/3, tex 2 (plus tex 1 and samp 0 iff `STROKE_GRAD`).
    Stroke {
        /// Whether the bound pipeline was specialized with `STROKE_GRAD = true`.
        grad: bool,
    },
}

impl MetalBindProfile {
    #[must_use]
    pub const fn is_stroke(self) -> bool {
        matches!(self, Self::Stroke { .. })
    }

    #[must_use]
    pub const fn fragment_texture_slots(self) -> &'static [usize] {
        match self {
            Self::Quad => &[0, 1, 3, 5],
            Self::CustomShader => &[0, 1, 2, 3, 4, 5],
            Self::Stroke { grad: true } => &[1, 2],
            Self::Stroke { grad: false } => &[2],
        }
    }

    #[must_use]
    pub const fn uses_fragment_sampler(self) -> bool {
        !matches!(self, Self::Stroke { grad: false })
    }
}

/// Per-encoder binding cache that suppresses redundant `setScissorRect`, pipeline,
/// buffer, push-constant, texture, and sampler calls within one `MTLRenderCommandEncoder`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MetalEncoderCache {
    pipe: Option<usize>,
    scissor: Option<[usize; 4]>,
    vbuf: [Option<(usize, usize)>; 4],
    fbuf: [Option<(usize, usize)>; 4],
    vbytes: Option<(usize, [u32; 8])>,
    fbytes: Option<(usize, [u32; 8])>,
    ftex: [Option<usize>; 6],
    fsamp: Option<usize>,
}

impl MetalEncoderCache {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pipe: None,
            scissor: None,
            vbuf: [None; 4],
            fbuf: [None; 4],
            vbytes: None,
            fbytes: None,
            ftex: [None; 6],
            fsamp: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    fn update_slot<T: PartialEq>(slot: &mut Option<T>, val: T) -> bool {
        if slot.as_ref() == Some(&val) {
            false
        } else {
            *slot = Some(val);
            true
        }
    }

    fn update_bytes(slot: &mut Option<(usize, [u32; 8])>, words: &[u32]) -> bool {
        if words.len() > 8 {
            return true;
        }
        let mut key = [0u32; 8];
        key[..words.len()].copy_from_slice(words);
        Self::update_slot(slot, (words.len(), key))
    }

    pub fn needs_pipe(&mut self, id: usize) -> bool {
        Self::update_slot(&mut self.pipe, id)
    }
    pub fn needs_scissor(&mut self, r: [usize; 4]) -> bool {
        Self::update_slot(&mut self.scissor, r)
    }
    pub fn needs_vbuf(&mut self, idx: usize, ptr: usize, off: usize) -> bool {
        Self::update_slot(&mut self.vbuf[idx], (ptr, off))
    }
    pub fn needs_fbuf(&mut self, idx: usize, ptr: usize, off: usize) -> bool {
        Self::update_slot(&mut self.fbuf[idx], (ptr, off))
    }
    pub fn needs_vbytes(&mut self, words: &[u32]) -> bool {
        Self::update_bytes(&mut self.vbytes, words)
    }
    pub fn needs_fbytes(&mut self, words: &[u32]) -> bool {
        Self::update_bytes(&mut self.fbytes, words)
    }
    pub fn needs_ftex(&mut self, idx: usize, ptr: usize) -> bool {
        Self::update_slot(&mut self.ftex[idx], ptr)
    }
    pub fn needs_fsamp(&mut self, ptr: usize) -> bool {
        Self::update_slot(&mut self.fsamp, ptr)
    }
}

/// Clamps partial-damage tiles to `viewport`, dropping empty rects; returns the count written to `out`.
pub fn clamp_damage_tiles(
    tiles: &[[u32; 4]],
    viewport: [u32; 2],
    out: &mut [[u32; 4]; 16],
) -> usize {
    let mut n = 0usize;
    for &[x, y, rw, rh] in tiles {
        let w = rw.min(viewport[0].saturating_sub(x));
        let h = rh.min(viewport[1].saturating_sub(y));
        if w == 0 || h == 0 {
            continue;
        }
        out[n] = [x, y, w, h];
        n += 1;
        if n == out.len() {
            break;
        }
    }
    n
}

/// Computes 1:1 `post.metal` mode-3 UV scale `a.xy` mapping output pixel coordinates onto the
/// rendered `viewport` region inside a `target_cap` texture without stretching when `out_ext != viewport`.
#[inline]
#[must_use]
pub fn present_uv_scale(_viewport: [u32; 2], target_cap: [u32; 2], _out_ext: [u32; 2]) -> [f32; 2] {
    [
        1.0 / target_cap[0].max(1) as f32,
        1.0 / target_cap[1].max(1) as f32,
    ]
}

/// Computes the 3 Dual-Kawase bloom mip dimensions strictly from `viewport` (matching
/// `ensure_post(viewport, true)`), never from a mismatched drawable `present_ext`.
#[cfg(any(target_os = "macos", test))]
#[inline]
#[must_use]
fn bloom_pyramid_dims(viewport: [u32; 2]) -> [[u32; 2]; 3] {
    let mut dims = [[0u32; 2]; 3];
    let (mut w, mut h) = (viewport[0], viewport[1]);
    for d in &mut dims {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        *d = [w, h];
    }
    dims
}

/// Computes `(bloom_pyramid_dims, present_ext)` for `record_post`: the 3 Dual-Kawase bloom
/// mip dimensions strictly follow `viewport` (matching `ensure_post(viewport, true)`), while
/// the final present pass targets the drawable's actual `present_ext`.
#[cfg(test)]
#[inline]
#[must_use]
fn bloom_and_present_dims(viewport: [u32; 2], present_ext: [u32; 2]) -> ([[u32; 2]; 3], [u32; 2]) {
    (bloom_pyramid_dims(viewport), present_ext)
}

#[cfg(any(target_os = "macos", test))]
fn encode_clear_for_metal_output(
    linear: [f32; 4],
    cfg: morf_hal_core::PresentConfig,
    srgb_hw: bool,
    premul: bool,
) -> [f32; 4] {
    morf_hal_core::frame::encode_clear_for_output(linear, Some(cfg), srgb_hw, premul)
}

/// Encodes a premultiplied linear target clear color for direct opaque LDR presentation
/// (`record_ldr_present`), matching hardware sRGB / unorm attachment transfer semantics.
#[must_use]
pub fn encode_clear_for_metal_ldr_output(linear: [f32; 4], srgb_hw: bool) -> [f32; 4] {
    morf_hal_core::frame::encode_clear_for_output(linear, None, srgb_hw, false)
}

/// Always enabled on `CAMetalLayer` to allow Apple Silicon AFBC lossless framebuffer compression
/// and direct-to-display scanout.
///
/// Under Apple's `CAMetalLayer.framebufferOnly = YES` contract, drawable textures have strictly
/// `MTLTextureUsageRenderTarget` and MUST NEVER be targeted by `MTLBlitCommandEncoder`, compute
/// shaders, or texture sampling reads.
pub const METAL_LAYER_FRAMEBUFFER_ONLY: bool = true;

/// Presentation encoding path chosen for a target-to-output transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalPresentPath {
    /// Lightweight fullscreen-triangle 1:1 copy render pass (`post_fs` mode 4) via the shared
    /// `present_pipe`. Legal on `framebufferOnly = true` drawables and preserves LDR sRGB/alpha
    /// semantics without HDR tonemap compression or double-dither.
    RenderPassLdrCopy,
    /// Fullscreen-triangle HDR post/tonemap/bloom render pass (`post_fs` mode 3 + optional bloom).
    RenderPassHdrPost,
    /// `MTLBlitCommandEncoder::copyFromTexture` copy — strictly reserved for non-drawable
    /// offscreen textures (`target_is_framebuffer_only_drawable == false`).
    OffscreenBlitCopy,
}

/// Selects the presentation path while strictly enforcing Apple's `framebufferOnly = true` rule:
/// a `CAMetalLayer` drawable (`target_is_framebuffer_only_drawable == true`) NEVER uses blit copy.
#[inline]
#[must_use]
pub const fn select_metal_present_path(
    ldr: bool,
    present_ext: [u32; 2],
    viewport: [u32; 2],
    target_is_framebuffer_only_drawable: bool,
) -> MetalPresentPath {
    if !ldr {
        MetalPresentPath::RenderPassHdrPost
    } else if target_is_framebuffer_only_drawable {
        MetalPresentPath::RenderPassLdrCopy
    } else if present_ext[0] == viewport[0] && present_ext[1] == viewport[1] {
        MetalPresentPath::OffscreenBlitCopy
    } else {
        MetalPresentPath::RenderPassLdrCopy
    }
}

/// Push constants for `post_fs` mode 4 (exact 1:1 integer texel copy bounded to `viewport` with
/// zero HDR tonemap compression or double-dither).
#[inline]
#[must_use]
pub const fn ldr_present_push(viewport: [u32; 2]) -> [f32; 8] {
    [
        viewport[0] as f32,
        viewport[1] as f32,
        4.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
    ]
}

/// Returns `true` iff a Mode-4 LDR render pass should use `MTLLoadAction::Load` to preserve
/// untouched pixels of a previously presented drawable (partial damage), and `false` when the
/// copy overwrites the full `present_ext` (`MTLLoadAction::DontCare` / `Clear`).
///
/// Caller invariant (`J07`): `PresentAges` + `DrawableTracker` guarantee that `copy_tiles` is
/// empty and `area == [0, 0, present_ext[0], present_ext[1]]` (returning `false`) whenever the
/// acquired drawable texture is newly seen, evicted, resized, or followed a non-`Shown` frame.
#[inline]
#[must_use]
pub fn ldr_present_uses_load_action(
    area: [u32; 4],
    present_ext: [u32; 2],
    copy_tiles: &[[u32; 4]],
) -> bool {
    let eff_area = if area[2] > 0 && area[3] > 0 {
        area
    } else {
        [0, 0, present_ext[0], present_ext[1]]
    };
    let full = copy_tiles.is_empty() && eff_area == [0, 0, present_ext[0], present_ext[1]];
    !full
}

/// Maps rotating `CAMetalDrawable.texture` pointer identities to stable `PresentAges` image indices (`0..4`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DrawableTracker {
    texes: [usize; 4],
    next_evict: usize,
}

impl DrawableTracker {
    pub const fn reset(&mut self) {
        self.texes = [0; 4];
        self.next_evict = 0;
    }
    /// Returns `(image_index, evicted)` for `tex_addr`; `evicted` signals that the caller must invalidate ages.
    pub fn slot_for(&mut self, tex_addr: usize) -> (usize, bool) {
        if let Some(idx) = self.texes.iter().position(|&t| t == tex_addr) {
            return (idx, false);
        }
        if let Some(idx) = self.texes.iter().position(|&t| t == 0) {
            self.texes[idx] = tex_addr;
            return (idx, false);
        }
        let idx = self.next_evict % self.texes.len();
        self.next_evict = (idx + 1) % self.texes.len();
        self.texes[idx] = tex_addr;
        (idx, true)
    }
}

#[cfg(target_os = "macos")]
fn draw_triangles(
    enc: &objc2::runtime::ProtocolObject<dyn objc2_metal::MTLRenderCommandEncoder>,
    first_vertex: u32,
    vertex_count: u32,
    instance_count: u32,
    first_instance: u32,
) {
    use objc2_metal::{MTLPrimitiveType, MTLRenderCommandEncoder};
    // SAFETY: caller validated draw parameters against the bound primitive buffer.
    unsafe {
        enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
            MTLPrimitiveType::Triangle,
            first_vertex as usize,
            vertex_count as usize,
            instance_count as usize,
            first_instance as usize,
        );
    }
}

#[cfg(target_os = "macos")]
fn encode_draw_instanced(
    enc: &objc2::runtime::ProtocolObject<dyn objc2_metal::MTLRenderCommandEncoder>,
    active: Option<&objc2::runtime::ProtocolObject<dyn objc2_metal::MTLRenderPipelineState>>,
    multiply_pass2: Option<
        &objc2::runtime::ProtocolObject<dyn objc2_metal::MTLRenderPipelineState>,
    >,
    draw: DrawCall,
) {
    use objc2_metal::MTLRenderCommandEncoder;
    if let (Some(active), Some(pass2)) = (active, multiply_pass2) {
        for k in 0..draw.instance_count {
            let first = draw.first_instance + k;
            draw_triangles(enc, draw.first_vertex, draw.vertex_count, 1, first);
            enc.setRenderPipelineState(pass2);
            draw_triangles(enc, draw.first_vertex, draw.vertex_count, 1, first);
            enc.setRenderPipelineState(active);
        }
        return;
    }
    draw_triangles(
        enc,
        draw.first_vertex,
        draw.vertex_count,
        draw.instance_count,
        draw.first_instance,
    );
}

#[cfg(target_os = "macos")]
fn encode_atlas_blit(
    cb: &objc2::runtime::ProtocolObject<dyn objc2_metal::MTLCommandBuffer>,
    src: &objc2::runtime::ProtocolObject<dyn objc2_metal::MTLBuffer>,
    dst: &objc2::runtime::ProtocolObject<dyn objc2_metal::MTLTexture>,
    offset: usize,
    row_bytes: usize,
    staged: usize,
    r: morf_hal_core::atlas::AtlasUploadRect,
) -> Result<(), FfiError> {
    use objc2_metal::{
        MTLBlitCommandEncoder, MTLCommandBuffer, MTLOrigin as MetalOrigin, MTLSize as MetalSize,
    };
    let blit = ActiveEncoder::new(
        cb.blitCommandEncoder()
            .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))?,
    );
    let sz = MetalSize {
        width: r.width as usize,
        height: r.height as usize,
        depth: 1,
    };
    let orig = MetalOrigin {
        x: r.x as usize,
        y: r.y as usize,
        z: 0,
    };
    // SAFETY: staged range and texture region were validated by `up.validate` and `stage_atlas_rows`.
    unsafe {
        blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
            src, offset, row_bytes, staged, sz, dst, 0, 0, orig,
        );
    }
    blit.end();
    Ok(())
}

/// Shared cross-platform render-pass, scissor, and staging state machine used by both
/// Pass/scissor/staging validation core for the unified macOS `MetalTypedExecutor`
/// (and cross-OS parity tests).
#[derive(Debug)]
pub struct MetalPassState {
    ring_capacity: usize,
    staging_ptr: *mut u8,
    staging_capacity: usize,
    atlas_cursor: usize,
    pass_extent: [u32; 2],
    scissor: MTLScissorRect,
    in_pass: bool,
    bound: bool,
}

impl MetalPassState {
    /// Creates a pass validation state backed by `staging_capacity` writable bytes at `staging_ptr`.
    ///
    /// # Safety
    /// `staging_ptr` must be null or valid for writes of `staging_capacity` bytes for the lifetime
    /// of this state.
    #[must_use]
    pub const unsafe fn new(
        staging_ptr: *mut u8,
        staging_capacity: usize,
        atlas_cursor: usize,
    ) -> Self {
        Self {
            staging_ptr,
            staging_capacity,
            ring_capacity: staging_capacity,
            atlas_cursor,
            pass_extent: [0; 2],
            scissor: MTLScissorRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            in_pass: false,
            bound: false,
        }
    }

    pub const fn set_full_scissor(&mut self, width: u32, height: u32) {
        self.scissor = MTLScissorRect {
            x: 0,
            y: 0,
            width: width as usize,
            height: height as usize,
        };
    }

    pub fn validate_begin_pass(&self, desc: RenderPassDesc) -> Result<(), FfiError> {
        validate_pass_dims(desc)?;
        if self.in_pass {
            return Err(FfiError::NestedRenderPass);
        }
        Ok(())
    }

    pub fn enter_pass_unchecked(&mut self, desc: RenderPassDesc) {
        self.pass_extent = [desc.width, desc.height];
        self.set_full_scissor(desc.width, desc.height);
        (self.in_pass, self.bound) = (true, false);
    }

    pub fn begin_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        self.validate_begin_pass(desc)?;
        self.enter_pass_unchecked(desc);
        Ok(())
    }

    pub fn set_scissor(&mut self, rect: ScissorRect) -> Result<MTLScissorRect, FfiError> {
        let [pw, ph] = self.pass_extent;
        if rect.width == 0
            || rect.height == 0
            || (pw > 0 && rect.x.checked_add(rect.width).is_none_or(|r| r > pw))
            || (ph > 0 && rect.y.checked_add(rect.height).is_none_or(|b| b > ph))
        {
            return Err(FfiError::ScissorOutOfBounds {
                rect,
                pass_w: if pw > 0 { pw } else { u32::MAX },
                pass_h: if ph > 0 { ph } else { u32::MAX },
            });
        }
        self.scissor = MTLScissorRect {
            x: rect.x as usize,
            y: rect.y as usize,
            width: rect.width as usize,
            height: rect.height as usize,
        };
        Ok(self.scissor)
    }

    pub fn upload_slice(
        &self,
        offset: usize,
        bytes: &[u8],
        allow_zero_copy: bool,
    ) -> Result<usize, FfiError> {
        if allow_zero_copy && !self.staging_ptr.is_null() {
            let end = offset
                .checked_add(bytes.len())
                .ok_or(FfiError::UploadOutOfBounds {
                    offset,
                    len: bytes.len(),
                    capacity: self.ring_capacity,
                })?;
            if end <= self.ring_capacity
                && core::ptr::eq(bytes.as_ptr(), self.staging_ptr.wrapping_add(offset))
            {
                return Ok(0);
            }
        }
        {
            let capacity = self.ring_capacity;
            morf_hal_core::ffi::validate_upload(offset, bytes.len(), capacity)?;
            if self.staging_ptr.is_null() {
                return Err(FfiError::Backend("null staging buffer"));
            }
            // SAFETY: only the validated destination is borrowed. The in-place case returned above.
            let dst = unsafe {
                core::slice::from_raw_parts_mut(self.staging_ptr.add(offset), bytes.len())
            };
            copy_staging(dst, 0, bytes)
        }
        .map(|()| bytes.len())
    }

    pub fn prepare_atlas_upload<'a, T>(
        &self,
        atlases: &'a [(T, AtlasTextureDesc)],
        up: &AtlasUploadDesc<'_>,
    ) -> Result<(&'a T, AtlasTextureDesc, usize), FfiError> {
        if self.in_pass {
            return Err(FfiError::UploadInsideRenderPass);
        }
        let (tex, desc) = atlases
            .iter()
            .find(|(_, d)| d.id == up.texture)
            .ok_or(FfiError::UnknownAtlas(up.texture))?;
        Ok((tex, *desc, up.validate(desc)?))
    }

    #[inline]
    #[must_use]
    pub const fn atlas_cursor(&self) -> usize {
        self.atlas_cursor
    }

    pub fn stage_atlas_upload(
        &mut self,
        staging_end: usize,
        row_bytes: usize,
        up: &AtlasUploadDesc<'_>,
        desc: &AtlasTextureDesc,
    ) -> Result<(usize, usize), FfiError> {
        let offset = self.atlas_cursor.next_multiple_of(16);
        let staged = stage_atlas_rows(
            {
                let end = staging_end.min(self.staging_capacity);
                let len = row_bytes
                    .checked_mul(up.rect.height as usize)
                    .ok_or(FfiError::Backend("atlas length overflow"))?;
                if self.staging_ptr.is_null() || offset.checked_add(len).is_none_or(|n| n > end) {
                    return Err(FfiError::AtlasStagingFull {
                        required: offset.saturating_add(len),
                        capacity: end,
                    });
                }
                // SAFETY: borrow only this upload, disjoint from the ring and other in-flight slots.
                unsafe { core::slice::from_raw_parts_mut(self.staging_ptr.add(offset), len) }
            },
            0,
            row_bytes,
            up,
            desc,
        )?;
        self.atlas_cursor = offset + staged;
        Ok((offset, staged))
    }

    pub const fn require_in_pass(&self, cmd: &'static str) -> Result<(), FfiError> {
        if self.in_pass {
            Ok(())
        } else {
            Err(FfiError::CommandOutsideRenderPass(cmd))
        }
    }

    pub const fn require_bound_in_pass(&self, cmd: &'static str) -> Result<(), FfiError> {
        if !self.in_pass {
            Err(FfiError::CommandOutsideRenderPass(cmd))
        } else if !self.bound {
            Err(FfiError::NoPipelineBound)
        } else {
            Ok(())
        }
    }

    pub fn exit_pass(&mut self) -> Result<(), FfiError> {
        if !self.in_pass {
            return Err(FfiError::NoActiveRenderPass);
        }
        (self.in_pass, self.bound) = (false, false);
        Ok(())
    }

    pub const fn finish(&self) -> Result<(), FfiError> {
        if self.in_pass {
            Err(FfiError::UnclosedRenderPass)
        } else {
            Ok(())
        }
    }
}

/// Shared shader/blend pipeline lookup used by the Metal executor and cross-OS parity tests.
pub fn resolve_shader_binding<P: Clone, E>(
    pipelines: &[P],
    blend_pipes: &[E],
    slot: Option<u32>,
    blend: BlendMode,
    extract: impl Fn(&E) -> Option<(P, Option<P>)>,
) -> Result<(P, Option<P>), FfiError> {
    if let Some(found) = blend_pipes.iter().find_map(extract) {
        return Ok(found);
    }
    if blend == BlendMode::SrcOver {
        let idx = slot.map_or(0usize, |s| s as usize + 1);
        let p = pipelines
            .get(idx)
            .ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?
            .clone();
        return Ok((p, None));
    }
    Err(FfiError::Backend("shader/blend pipeline missing"))
}

/// Derives a stable non-zero 32-bit device identifier from a 64-bit Metal `registryID`.
#[inline]
#[must_use]
pub const fn metal_device_id(registry_id: u64) -> u32 {
    let low = registry_id as u32;
    if low != 0 {
        low
    } else {
        (registry_id >> 32) as u32
    }
}

/// Lightweight Metal hardware adapter fingerprint probe (real `MTLDevice` `registryID` + name on macOS).
#[must_use]
pub fn probe_driver_fingerprint() -> AdapterProbeInfo {
    #[cfg(target_os = "macos")]
    {
        device::probe_metal_driver_fingerprint()
    }
    #[cfg(not(target_os = "macos"))]
    {
        AdapterProbeInfo::no_hardware("metal")
    }
}

// =================================================================================================
// Live Metal Device (macOS only; full Vulkan parity: 3-frame pipelining, per-slot atlas staging,
// GPU-baked R16F glyph atlas, pipeline specialization, persistent MTLBinaryArchive, lazy PSOs,
// L-shape multi-rect damage culling, Private textures for Apple Silicon & Intel discrete GPUs).
// =================================================================================================

#[cfg(target_os = "macos")]
#[cfg(feature = "metal-ffi")]
pub(crate) mod device {
    use super::*;
    use core::ptr::NonNull;

    use crate::drawable_request::macos::{
        METAL_LAYER_QUIESCENCE, MetalDrawablePrefetcher, spawn_metal_drawable_prefetcher,
    };
    use crate::drawable_request::{
        ASYNC_ACQUIRE_WAIT, DrawablePoll, LayerOpGuard, SYNC_QUIESCE_WAIT,
        metal_sync_drawable_env_enabled, should_use_sync_drawable,
    };
    use crate::shared::{
        BlendedPipeCacheKey, ComputePipeCacheKey, EffectPipeCacheKey, QuadPipeKey,
        ShaderContentHash, SharedMetalRegistry, SharedPipelineStore, StrokePipeKey,
    };

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol, ProtocolObject};
    use objc2::{Message, msg_send, sel};
    use objc2_core_foundation::{CGRect as CoreCGRect, CGSize as CoreCGSize};
    use objc2_foundation::{NSArray, NSBundle, NSError, NSProcessInfo, NSString, NSURL};
    use objc2_metal::{
        MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLBlendFactor, MTLBlendOperation,
        MTLBlitCommandEncoder, MTLBuffer, MTLClearColor as MetalClearColor, MTLColorWriteMask,
        MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
        MTLCompileOptions, MTLComputeCommandEncoder, MTLComputePipelineState, MTLCopyAllDevices,
        MTLCreateSystemDefaultDevice, MTLCullMode, MTLDataType, MTLDevice, MTLDrawable,
        MTLFunction, MTLFunctionConstantValues, MTLGPUFamily, MTLLibrary, MTLLoadAction,
        MTLMathMode, MTLOrigin as MetalOrigin, MTLPixelFormat, MTLPrimitiveType,
        MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
        MTLRenderPipelineState, MTLResourceOptions, MTLSamplerAddressMode, MTLSamplerDescriptor,
        MTLSamplerMinMagFilter, MTLSamplerState, MTLScissorRect as MetalScissorRect,
        MTLSize as MetalSize, MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor,
        MTLTextureUsage, MTLViewport as MetalViewport,
    };
    use objc2_quartz_core::{
        CAAutoresizingMask, CALayer, CAMetalDrawable, CAMetalLayer, CATransaction,
    };

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        static kCGColorSpaceSRGB: *const core::ffi::c_void;
        fn CGColorSpaceCreateWithName(name: *const core::ffi::c_void) -> *mut CGColorSpace;
        fn CGColorSpaceRelease(space: *mut CGColorSpace);
    }

    unsafe extern "C" {
        // Apple libclosure stack-block ISA symbol exported by macOS `libSystem.B.dylib`.
        static _NSConcreteStackBlock: std::ffi::c_void;
    }

    /// Lock-free state shared between `MetalDevice` and `MTLCommandBuffer::addCompletedHandler:`
    /// blocks without locking on Metal's completion thread.
    pub(crate) struct MetalCompletedShared {
        state: Arc<AsyncCbErrorState>,
        aux_device_lost: Arc<AtomicBool>,
        in_flight_drawables: Arc<AtomicUsize>,
        completed_present_frames: Arc<AtomicU64>,
        wake: Option<HalAsyncErrorWake>,
    }

    impl core::fmt::Debug for MetalCompletedShared {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.debug_struct("MetalCompletedShared")
                .field("has_wake", &self.wake.is_some())
                .field(
                    "aux_device_lost",
                    &self.aux_device_lost.load(Ordering::Relaxed),
                )
                .field(
                    "in_flight_drawables",
                    &self.in_flight_drawables.load(Ordering::Relaxed),
                )
                .field(
                    "completed_present_frames",
                    &self.completed_present_frames.load(Ordering::Relaxed),
                )
                .finish_non_exhaustive()
        }
    }

    /// Apple Clang Blocks ABI descriptor (`BLOCK_HAS_COPY_DISPOSE = 1 << 25`).
    #[repr(C)]
    struct CompletedBlockDescriptor {
        reserved: std::ffi::c_ulong,
        size: std::ffi::c_ulong,
        copy_helper: unsafe extern "C" fn(*mut std::ffi::c_void, *const std::ffi::c_void),
        dispose_helper: unsafe extern "C" fn(*mut std::ffi::c_void),
    }

    /// Reads `(domain, code)` from a completed `MTLCommandBuffer`'s `NSError` without allocating.
    ///
    /// # Safety
    /// `cb_obj` must be a live `MTLCommandBuffer` object passed by Metal's completion callback.
    unsafe fn extract_cb_error_domain_and_code(cb_obj: *const AnyObject) -> (&'static str, isize) {
        // SAFETY: Caller guarantees `cb_obj` is a valid `MTLCommandBuffer`; `error`, `code`,
        // `domain`, and `UTF8String` are standard Foundation/Metal Objective-C selectors.
        unsafe {
            let err_obj: *const AnyObject = msg_send![cb_obj, error];
            if !err_obj.is_null() {
                let code: isize = msg_send![err_obj, code];
                let domain_obj: *const AnyObject = msg_send![err_obj, domain];
                let domain = if !domain_obj.is_null() {
                    let utf8: *const std::ffi::c_char = msg_send![domain_obj, UTF8String];
                    if !utf8.is_null() {
                        classify_ns_error_domain(
                            std::ffi::CStr::from_ptr(utf8).to_str().unwrap_or(""),
                        )
                    } else {
                        "MTLCommandBufferErrorDomain"
                    }
                } else {
                    "MTLCommandBufferErrorDomain"
                };
                (domain, code)
            } else {
                ("MTLCommandBufferErrorDomain", MTL_CB_ERROR_INTERNAL)
            }
        }
    }

    /// Stack-allocated Objective-C block matching Apple's frozen Clang Block ABI.
    /// `-[MTLCommandBuffer addCompletedHandler:]` calls `_Block_copy` synchronously before
    /// returning, invoking `copy_helper` to acquire one `Arc` refcount on `shared`,
    /// `error_claimed`, and optional `clear_failed_flag`; `_Block_release` calls `dispose_helper`
    /// to release them when Metal finishes.
    #[repr(C)]
    struct MetalCompletedBlock {
        isa: *const std::ffi::c_void,
        flags: std::ffi::c_int,
        reserved: std::ffi::c_int,
        invoke: unsafe extern "C" fn(*mut Self, *const AnyObject),
        descriptor: *const CompletedBlockDescriptor,
        shared: *const MetalCompletedShared,
        error_claimed: *const FrameErrorClaim,
        clear_failed_flag: *const AtomicBool,
        frame_no: u64,
        has_drawable: u8,
        counts_as_visible_present: u8,
    }

    // SAFETY: `MetalCompletedBlock` matches Apple's frozen Clang Block ABI (`_NSConcreteStackBlock` +
    // `BLOCK_HAS_COPY_DISPOSE`), so a pointer to it has Objective-C runtime block encoding `@?`.
    unsafe impl objc2::encode::RefEncode for MetalCompletedBlock {
        const ENCODING_REF: objc2::encode::Encoding = objc2::encode::Encoding::Block;
    }

    const _: () = {
        let enc = <*const MetalCompletedBlock as objc2::encode::Encode>::ENCODING;
        assert!(matches!(enc, objc2::encode::Encoding::Block));
    };

    const BLOCK_HAS_COPY_DISPOSE: std::ffi::c_int = 1 << 25;

    static COMPLETED_BLOCK_DESCRIPTOR: CompletedBlockDescriptor = CompletedBlockDescriptor {
        reserved: 0,
        size: std::mem::size_of::<MetalCompletedBlock>() as std::ffi::c_ulong,
        copy_helper: metal_completed_block_copy,
        dispose_helper: metal_completed_block_dispose,
    };

    unsafe extern "C" fn metal_completed_block_copy(
        dst: *mut std::ffi::c_void,
        src: *const std::ffi::c_void,
    ) {
        let dst = dst.cast::<MetalCompletedBlock>();
        let src = src.cast::<MetalCompletedBlock>();
        // SAFETY: `libclosure` invokes `copy_helper` with valid `src` and `dst` block pointers
        // after `memmove`ing the stack block onto the heap; incrementing the `Arc` strong counts
        // transfers one owned reference each to the heap block (balanced in `dispose_helper`).
        unsafe {
            let shared = (*src).shared;
            Arc::increment_strong_count(shared);
            (*dst).shared = shared;
            let error_claimed = (*src).error_claimed;
            Arc::increment_strong_count(error_claimed);
            (*dst).error_claimed = error_claimed;
            let clear_failed_flag = (*src).clear_failed_flag;
            if !clear_failed_flag.is_null() {
                Arc::increment_strong_count(clear_failed_flag);
            }
            (*dst).clear_failed_flag = clear_failed_flag;
            (*dst).frame_no = (*src).frame_no;
            (*dst).has_drawable = (*src).has_drawable;
            (*dst).counts_as_visible_present = (*src).counts_as_visible_present;
        }
    }

    unsafe extern "C" fn metal_completed_block_dispose(src: *mut std::ffi::c_void) {
        let src = src.cast::<MetalCompletedBlock>();
        // SAFETY: `libclosure` invokes `dispose_helper` exactly once when the heap-copied block
        // reaches retain count 0, balancing the `Arc::increment_strong_count` calls in `copy_helper`.
        unsafe {
            let shared = (*src).shared;
            drop(Arc::from_raw(shared));
            let error_claimed = (*src).error_claimed;
            drop(Arc::from_raw(error_claimed));
            let clear_failed_flag = (*src).clear_failed_flag;
            if !clear_failed_flag.is_null() {
                drop(Arc::from_raw(clear_failed_flag));
            }
        }
    }

    unsafe extern "C" fn metal_completed_block_invoke(
        block: *mut MetalCompletedBlock,
        cb_obj: *const AnyObject,
    ) {
        if block.is_null() || cb_obj.is_null() {
            return;
        }
        // SAFETY: `block` is the live heap-copied `MetalCompletedBlock` owning strong refcounts
        // to `shared`, `error_claimed`, and optional `clear_failed_flag`, and `cb_obj` is the live
        // completed `MTLCommandBuffer` passed by Metal.
        unsafe {
            let shared = &*(*block).shared;
            let has_drawable = (*block).has_drawable != 0;
            if has_drawable {
                decrement_in_flight_drawables(&shared.in_flight_drawables);
            }
            let status: usize = msg_send![cb_obj, status];
            if status == MTLCommandBufferStatus::Completed.0 {
                complete_present(
                    &shared.completed_present_frames,
                    has_drawable && (*block).counts_as_visible_present != 0,
                    || {
                        if let Some(wake) = &shared.wake {
                            wake();
                        }
                    },
                );
                return;
            }
            // J12: If this render CB cleared a newly cached texture (e.g. `zero_tile`), invalidate
            // that cache entry on ANY non-Completed status.
            if !(*block).clear_failed_flag.is_null() {
                (&*(*block).clear_failed_flag).store(true, Ordering::Release);
            }
            if status != MTLCommandBufferStatus::Error.0 {
                return;
            }
            let claim = &*(*block).error_claimed;
            let recorded = record_async_cb_error_once(
                claim,
                &shared.state,
                status as isize,
                (*block).frame_no,
                || extract_cb_error_domain_and_code(cb_obj),
            );
            if recorded && let Some(wake) = &shared.wake {
                wake();
            }
        }
    }

    fn attach_completed_handler(
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        shared: &Arc<MetalCompletedShared>,
        error_claimed: &Arc<FrameErrorClaim>,
        clear_failed_flag: Option<&Arc<AtomicBool>>,
        frame_no: u64,
        has_drawable: bool,
        counts_as_visible_present: bool,
    ) {
        let block = MetalCompletedBlock {
            isa: &raw const _NSConcreteStackBlock,
            flags: BLOCK_HAS_COPY_DISPOSE,
            reserved: 0,
            invoke: metal_completed_block_invoke,
            descriptor: &raw const COMPLETED_BLOCK_DESCRIPTOR,
            shared: Arc::as_ptr(shared),
            error_claimed: Arc::as_ptr(error_claimed),
            clear_failed_flag: clear_failed_flag.map_or(core::ptr::null(), Arc::as_ptr),
            frame_no,
            has_drawable: u8::from(has_drawable),
            counts_as_visible_present: u8::from(counts_as_visible_present),
        };
        let cb_obj: &AnyObject = cb.as_ref();
        let block_ptr: *const MetalCompletedBlock = &raw const block;
        // SAFETY: `block` conforms to Apple's Clang Block ABI (`_NSConcreteStackBlock` +
        // `BLOCK_HAS_COPY_DISPOSE`), `MetalCompletedBlock` encodes as `@?` via `RefEncode`,
        // `shared`, `error_claimed`, and `clear_failed_flag` stay alive across the call, and
        // `-[MTLCommandBuffer addCompletedHandler:]` synchronously copies the stack block
        // (invoking `metal_completed_block_copy`) before returning.
        unsafe {
            let _: () = msg_send![cb_obj, addCompletedHandler: block_ptr];
        }
    }

    /// Dedicated error-only Objective-C completion block for auxiliary `clear_tex_async`
    /// submissions (`R2-01` + `J12`): carries NO render `frame_no`, NEVER touches drawable or
    /// present completion counters, and marks `failed_flag = true` on ANY non-`Completed` status.
    #[repr(C)]
    struct MetalAuxClearCompletedBlock {
        isa: *const std::ffi::c_void,
        flags: std::ffi::c_int,
        reserved: std::ffi::c_int,
        invoke: unsafe extern "C" fn(*mut Self, *const AnyObject),
        descriptor: *const CompletedBlockDescriptor,
        shared: *const MetalCompletedShared,
        failed_flag: *const AtomicBool,
    }

    // SAFETY: `MetalAuxClearCompletedBlock` matches Apple's frozen Clang Block ABI
    // (`_NSConcreteStackBlock` + `BLOCK_HAS_COPY_DISPOSE`), encoding as `@?`.
    unsafe impl objc2::encode::RefEncode for MetalAuxClearCompletedBlock {
        const ENCODING_REF: objc2::encode::Encoding = objc2::encode::Encoding::Block;
    }

    const _: () = {
        let enc = <*const MetalAuxClearCompletedBlock as objc2::encode::Encode>::ENCODING;
        assert!(matches!(enc, objc2::encode::Encoding::Block));
    };

    static AUX_CLEAR_BLOCK_DESCRIPTOR: CompletedBlockDescriptor = CompletedBlockDescriptor {
        reserved: 0,
        size: std::mem::size_of::<MetalAuxClearCompletedBlock>() as std::ffi::c_ulong,
        copy_helper: metal_aux_clear_block_copy,
        dispose_helper: metal_aux_clear_block_dispose,
    };

    unsafe extern "C" fn metal_aux_clear_block_copy(
        dst: *mut std::ffi::c_void,
        src: *const std::ffi::c_void,
    ) {
        let dst = dst.cast::<MetalAuxClearCompletedBlock>();
        let src = src.cast::<MetalAuxClearCompletedBlock>();
        // SAFETY: `libclosure` invokes `copy_helper` with valid `src` and `dst` block pointers;
        // incrementing both `Arc` strong counts transfers owned refs balanced in `dispose_helper`.
        unsafe {
            let shared = (*src).shared;
            Arc::increment_strong_count(shared);
            (*dst).shared = shared;
            let failed_flag = (*src).failed_flag;
            Arc::increment_strong_count(failed_flag);
            (*dst).failed_flag = failed_flag;
        }
    }

    unsafe extern "C" fn metal_aux_clear_block_dispose(src: *mut std::ffi::c_void) {
        let src = src.cast::<MetalAuxClearCompletedBlock>();
        // SAFETY: `libclosure` invokes `dispose_helper` exactly once when the heap block reaches
        // retain count 0, balancing `metal_aux_clear_block_copy`.
        unsafe {
            drop(Arc::from_raw((*src).shared));
            drop(Arc::from_raw((*src).failed_flag));
        }
    }

    unsafe extern "C" fn metal_aux_clear_block_invoke(
        block: *mut MetalAuxClearCompletedBlock,
        cb_obj: *const AnyObject,
    ) {
        if block.is_null() || cb_obj.is_null() {
            return;
        }
        // SAFETY: `block` owns strong `Arc` refcounts to `shared` and `failed_flag`, and `cb_obj`
        // is the live completed `MTLCommandBuffer` passed by Metal.
        unsafe {
            let shared = &*(*block).shared;
            let failed_flag = &*(*block).failed_flag;
            let status: usize = msg_send![cb_obj, status];
            let recorded = handle_aux_clear_completion(
                status as isize,
                MTLCommandBufferStatus::Completed.0 as isize,
                failed_flag,
                &shared.state,
                &shared.aux_device_lost,
                || extract_cb_error_domain_and_code(cb_obj),
            );
            if recorded && let Some(wake) = &shared.wake {
                wake();
            }
        }
    }

    fn attach_aux_clear_completed_handler(
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        shared: &Arc<MetalCompletedShared>,
        failed_flag: &Arc<AtomicBool>,
    ) {
        let block = MetalAuxClearCompletedBlock {
            isa: &raw const _NSConcreteStackBlock,
            flags: BLOCK_HAS_COPY_DISPOSE,
            reserved: 0,
            invoke: metal_aux_clear_block_invoke,
            descriptor: &raw const AUX_CLEAR_BLOCK_DESCRIPTOR,
            shared: Arc::as_ptr(shared),
            failed_flag: Arc::as_ptr(failed_flag),
        };
        let cb_obj: &AnyObject = cb.as_ref();
        let block_ptr: *const MetalAuxClearCompletedBlock = &raw const block;
        // SAFETY: `block` conforms to Apple's Clang Block ABI (`_NSConcreteStackBlock` +
        // `BLOCK_HAS_COPY_DISPOSE`), `shared` and `failed_flag` stay alive across the call, and
        // `-[MTLCommandBuffer addCompletedHandler:]` synchronously copies the stack block before
        // returning.
        unsafe {
            let _: () = msg_send![cb_obj, addCompletedHandler: block_ptr];
        }
    }

    /// Creates an owned `kCGColorSpaceSRGB` `CGColorSpaceRef` wrapped in [`ScopedColorSpace`]
    /// so `CGColorSpaceRelease` runs unconditionally on drop.
    fn create_srgb_colorspace() -> Option<ScopedColorSpace<fn(*mut CGColorSpace)>> {
        fn release_cg_colorspace(ptr: *mut CGColorSpace) {
            // SAFETY: `ptr` is a non-null owned `CGColorSpaceRef` returned by `CGColorSpaceCreateWithName`.
            unsafe { CGColorSpaceRelease(ptr) };
        }
        // SAFETY: `kCGColorSpaceSRGB` is an immutable CoreGraphics CFStringRef constant;
        // `CGColorSpaceCreateWithName` returns an owned `CGColorSpaceRef` or null.
        let raw = unsafe { CGColorSpaceCreateWithName(kCGColorSpaceSRGB) };
        ScopedColorSpace::from_raw(raw, release_cg_colorspace as fn(*mut CGColorSpace))
    }

    /// RAII `CATransaction` scope disabling implicit CoreAnimation animations while updating
    /// `CAMetalLayer` geometry (`drawableSize`, `contentsScale`, attachment).
    struct DisableActionsTransaction;

    impl DisableActionsTransaction {
        #[inline]
        fn begin() -> Self {
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            Self
        }
    }

    impl Drop for DisableActionsTransaction {
        #[inline]
        fn drop(&mut self) {
            CATransaction::commit();
        }
    }

    type MtlTex = Retained<ProtocolObject<dyn MTLTexture>>;
    type MtlBuf = Retained<ProtocolObject<dyn MTLBuffer>>;

    impl<T: Message + MTLCommandEncoder> CommandEncoderLifecycle for Retained<T> {
        #[inline]
        fn end_encoding(&self) {
            (**self).endEncoding();
        }
    }

    pub(crate) type ActiveRenderEnc =
        ActiveEncoder<Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>>;
    pub(crate) type ActiveBlitEnc =
        ActiveEncoder<Retained<ProtocolObject<dyn MTLBlitCommandEncoder>>>;
    pub(crate) type ActiveComputeEnc =
        ActiveEncoder<Retained<ProtocolObject<dyn MTLComputeCommandEncoder>>>;

    /// Extracts a stable `&'static str` error domain from `NSError` without heap allocation.
    pub(crate) fn domain_from_ns_error(err: &NSError) -> &'static str {
        let domain = err.domain();
        let ptr = domain.UTF8String();
        if ptr.is_null() {
            return "NSError";
        }
        // SAFETY: `NSString::UTF8String` returns a NUL-terminated UTF-8 C string valid for the
        // lifetime of `domain` (retained in this scope).
        let s = unsafe { core::ffi::CStr::from_ptr(ptr) }
            .to_str()
            .unwrap_or("");
        classify_ns_error_domain(s)
    }

    /// Inspects `cb.error()` for a failed command buffer, logs its numeric `MTLCommandBufferError`
    /// code and description, and returns its structured [`GpuErrorClass`], domain, and typed [`FfiError::Metal`].
    pub(crate) fn handle_cb_error_detailed(
        context: &'static str,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
    ) -> (GpuErrorClass, &'static str, FfiError) {
        let (domain, code) = if let Some(err) = cb.error() {
            let domain = domain_from_ns_error(&err);
            let code = err.code();
            let desc = err.localizedDescription();
            eprintln!("[morf-hal-metal] {context} (domain={domain} code={code}): {desc}");
            (domain, code)
        } else {
            eprintln!("[morf-hal-metal] {context} (no NSError)");
            ("MTLCommandBufferErrorDomain", MTL_CB_ERROR_INTERNAL)
        };
        let ffi_err = FfiError::Metal {
            call: context,
            code,
        };
        (ffi_err.classify(), domain, ffi_err)
    }

    /// Inspects `cb.error()` for a failed command buffer, logs its numeric `MTLCommandBufferError`
    /// code and description, and returns its structured [`GpuErrorClass`] and typed [`FfiError::Metal`].
    pub(crate) fn handle_cb_error(
        context: &'static str,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
    ) -> (GpuErrorClass, FfiError) {
        let (class, _, err) = handle_cb_error_detailed(context, cb);
        (class, err)
    }

    // SAFETY: `MtlBuf` (`StorageModeShared` `MTLBuffer`) maps `self.length()` contiguous readable
    // and writable host-visible bytes at `self.contents()` for its retained lifetime across moves.
    unsafe impl StagingBufferBacking for MtlBuf {
        #[inline]
        fn staging_ptr(&mut self) -> *mut u8 {
            self.contents().as_ptr().cast::<u8>()
        }

        #[inline]
        fn staging_len(&self) -> usize {
            self.length()
        }
    }
    type MtlLib = Retained<ProtocolObject<dyn MTLLibrary>>;
    type MtlFn = Retained<ProtocolObject<dyn MTLFunction>>;
    type MtlPso = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
    type MtlComputePso = Retained<ProtocolObject<dyn MTLComputePipelineState>>;
    type MtlSampler = Retained<ProtocolObject<dyn MTLSamplerState>>;
    type MtlArchive = Retained<ProtocolObject<dyn MTLBinaryArchive>>;
    type MtlCmdBuf = Retained<ProtocolObject<dyn MTLCommandBuffer>>;
    type GlyphBakeArgs<'a> = (
        &'a ProtocolObject<dyn MTLTexture>,
        &'a ProtocolObject<dyn MTLRenderPipelineState>,
        u32,
        u32,
        bool,
    );

    fn file_url(path: &std::path::Path) -> Option<Retained<NSURL>> {
        let s = path.to_str()?;
        let ns = NSString::from_str(s);
        Some(NSURL::fileURLWithPath(&ns))
    }

    pub(crate) fn log_ns_error(context: &str, err: &NSError) {
        let domain = err.domain();
        let code = err.code();
        let desc = err.localizedDescription();
        eprintln!("[morf-hal-metal] {context} (domain={domain} code={code}): {desc}");
    }

    pub(crate) fn compile_lib(
        device: &ProtocolObject<dyn MTLDevice>,
        src: &str,
    ) -> Result<Retained<ProtocolObject<dyn MTLLibrary>>, FfiError> {
        let ns = NSString::from_str(src);
        let opts = MTLCompileOptions::new();
        // Disable fast-math explicitly so macOS 15+ Metal compiler updates never fold away
        // `1e-6f` / NaN guards in SDF, glyph, or gradient shaders. Prefer `MTLMathMode::Safe`
        // on macOS 15+ and fall back to deprecated `setFastMathEnabled:` on macOS 11-14.
        if opts.respondsToSelector(sel!(setMathMode:)) {
            opts.setMathMode(MTLMathMode::Safe);
        } else {
            #[allow(deprecated)]
            opts.setFastMathEnabled(false);
        }
        device
            .newLibraryWithSource_options_error(&ns, Some(&opts))
            .map_err(|err| {
                log_ns_error("newLibraryWithSource:options:error: failed", &err);
                FfiError::PipelineCreationFailed {
                    backend: "Metal",
                    domain: domain_from_ns_error(&err),
                    code: err.code(),
                }
            })
    }

    fn lib_fn_spec(
        lib: &ProtocolObject<dyn MTLLibrary>,
        name: &str,
        consts: &[bool],
    ) -> Result<Retained<ProtocolObject<dyn MTLFunction>>, FfiError> {
        let ns = NSString::from_str(name);
        if !consts.is_empty() {
            let cv = MTLFunctionConstantValues::new();
            for (idx, &val) in consts.iter().enumerate() {
                let b: u8 = u8::from(val);
                // SAFETY: `b` is a valid 1-byte `MTLDataType::Bool` value copied immediately by Metal.
                unsafe {
                    cv.setConstantValue_type_atIndex(
                        NonNull::from(&b).cast(),
                        MTLDataType::Bool,
                        idx,
                    );
                }
            }
            lib.newFunctionWithName_constantValues_error(&ns, &cv)
                .map_err(|err| {
                    log_ns_error("newFunctionWithName:constantValues:error: failed", &err);
                    FfiError::Backend("Metal shader entry point missing")
                })
        } else {
            lib.newFunctionWithName(&ns)
                .ok_or(FfiError::Backend("Metal shader entry point missing"))
        }
    }

    #[derive(Clone, Copy)]
    struct MetalBlendAtt {
        enabled: bool,
        src_rgb: MTLBlendFactor,
        dst_rgb: MTLBlendFactor,
        op_rgb: MTLBlendOperation,
        src_a: MTLBlendFactor,
        dst_a: MTLBlendFactor,
        op_a: MTLBlendOperation,
        write_mask: MTLColorWriteMask,
    }

    impl MetalBlendAtt {
        #[expect(
            clippy::too_many_arguments,
            reason = "mirrors the Metal descriptor fields"
        )]
        const fn new(
            enabled: bool,
            src_rgb: MTLBlendFactor,
            dst_rgb: MTLBlendFactor,
            op_rgb: MTLBlendOperation,
            src_a: MTLBlendFactor,
            dst_a: MTLBlendFactor,
            op_a: MTLBlendOperation,
            write_mask: MTLColorWriteMask,
        ) -> Self {
            Self {
                enabled,
                src_rgb,
                dst_rgb,
                op_rgb,
                src_a,
                dst_a,
                op_a,
                write_mask,
            }
        }

        const fn sym(
            enabled: bool,
            src: MTLBlendFactor,
            dst: MTLBlendFactor,
            op: MTLBlendOperation,
            mask: MTLColorWriteMask,
        ) -> Self {
            Self::new(enabled, src, dst, op, src, dst, op, mask)
        }
    }

    /// Full Metal blend attachment descriptor matching all `BlendMode` variants.
    fn metal_blend_att(blend: BlendMode, uncovered: bool) -> MetalBlendAtt {
        use MTLBlendFactor as F;
        use MTLBlendOperation as O;
        let (en, sc, dc, oc, sa, da, oa, mask) = morf_hal_core::frame::BlendFactors {
            zero: F::Zero,
            one: F::One,
            src_alpha: F::SourceAlpha,
            inv_src_alpha: F::OneMinusSourceAlpha,
            inv_dst_alpha: F::OneMinusDestinationAlpha,
            dst_color: F::DestinationColor,
            inv_src_color: F::OneMinusSourceColor,
            add: O::Add,
            rev_sub: O::ReverseSubtract,
            rgba: MTLColorWriteMask::All,
            alpha: MTLColorWriteMask::Alpha,
        }
        .resolve(blend, uncovered);
        MetalBlendAtt::new(en, sc, dc, oc, sa, da, oa, mask)
    }
    #[allow(clippy::too_many_arguments)]
    fn make_pso_att(
        device: &ProtocolObject<dyn MTLDevice>,
        archive: &mut Option<MtlArchive>,
        archive_path: Option<&std::path::Path>,
        cache_tracker: &mut CacheSaveTracker,
        vs: &ProtocolObject<dyn MTLFunction>,
        fs: &ProtocolObject<dyn MTLFunction>,
        fmt: MTLPixelFormat,
        att: MetalBlendAtt,
    ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
        let desc = MTLRenderPipelineDescriptor::new();
        desc.setVertexFunction(Some(vs));
        desc.setFragmentFunction(Some(fs));
        // SAFETY: color attachment index 0 is always valid on `MTLRenderPipelineDescriptor`.
        let att0 = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
        att0.setPixelFormat(fmt);
        att0.setWriteMask(att.write_mask);
        if att.enabled {
            att0.setBlendingEnabled(true);
            att0.setSourceRGBBlendFactor(att.src_rgb);
            att0.setDestinationRGBBlendFactor(att.dst_rgb);
            att0.setRgbBlendOperation(att.op_rgb);
            att0.setSourceAlphaBlendFactor(att.src_a);
            att0.setDestinationAlphaBlendFactor(att.dst_a);
            att0.setAlphaBlendOperation(att.op_a);
        }
        let (pso, outcome) = build_pso_with_archive_fallback(
            archive,
            archive_path,
            &METAL_BINARY_ARCHIVE_QUARANTINED,
            |arch_opt| {
                if let Some(arch) = arch_opt {
                    let arr = NSArray::from_slice(&[arch.as_ref()]);
                    desc.setBinaryArchives(Some(&arr));
                } else {
                    desc.setBinaryArchives(None);
                }
                device.newRenderPipelineStateWithDescriptor_error(&desc)
            },
            |first_err| {
                log_ns_error(
                    "newRenderPipelineStateWithDescriptor:error: failed with binary archive; retrying without archive",
                    first_err,
                );
            },
        )
        .map_err(|err| {
            log_ns_error(
                "newRenderPipelineStateWithDescriptor:error: failed without binary archive",
                &err,
            );
            let domain_str = err.domain().to_string();
            FfiError::PipelineCreationFailed {
                backend: "Metal",
                domain: classify_ns_error_domain(&domain_str),
                code: err.code(),
            }
        })?;
        match outcome {
            PsoArchiveOutcome::BuiltWithArchive => {
                if let Some(arch) = archive.as_deref()
                    && arch
                        .addRenderPipelineFunctionsWithDescriptor_error(&desc)
                        .is_ok()
                {
                    cache_tracker.mark_dirty();
                }
            }
            PsoArchiveOutcome::BuiltWithoutArchive { quarantined: true } => {
                eprintln!(
                    "[morf-hal-metal] Metal pipeline creation succeeded without binary archive; quarantining binary archive for this session"
                );
            }
            PsoArchiveOutcome::BuiltWithoutArchive { quarantined: false } => {}
        }
        Ok(pso)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_pso(
        device: &ProtocolObject<dyn MTLDevice>,
        archive: &mut Option<MtlArchive>,
        archive_path: Option<&std::path::Path>,
        cache_tracker: &mut CacheSaveTracker,
        vs: &ProtocolObject<dyn MTLFunction>,
        fs: &ProtocolObject<dyn MTLFunction>,
        fmt: MTLPixelFormat,
        blend: Option<(MTLBlendFactor, MTLBlendFactor, MTLBlendOperation)>,
    ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
        let att = match blend {
            Some((s, d, o)) => MetalBlendAtt::sym(true, s, d, o, MTLColorWriteMask::All),
            None => MetalBlendAtt::sym(
                false,
                MTLBlendFactor::One,
                MTLBlendFactor::Zero,
                MTLBlendOperation::Add,
                MTLColorWriteMask::All,
            ),
        };
        make_pso_att(
            device,
            archive,
            archive_path,
            cache_tracker,
            vs,
            fs,
            fmt,
            att,
        )
    }

    /// Queries the maximum 2D texture dimension supported by `device` from its Metal GPU family
    /// (`16384` on Apple3+/Mac1+/Mac2+, `8192` on older families).
    pub(crate) fn metal_device_max_texture_dim_2d(device: &ProtocolObject<dyn MTLDevice>) -> u32 {
        #[allow(deprecated)]
        let supports_16k = device.respondsToSelector(sel!(supportsFamily:))
            && (device.supportsFamily(MTLGPUFamily::Apple3)
                || device.supportsFamily(MTLGPUFamily::Mac1)
                || device.supportsFamily(MTLGPUFamily::Mac2));
        metal_max_texture_dim_2d(supports_16k)
    }

    /// Allocates a `MTLStorageModePrivate` 2D texture with explicit `MTLTextureUsage` flags.
    pub(crate) fn make_tex_with_usage(
        device: &ProtocolObject<dyn MTLDevice>,
        w: u32,
        h: u32,
        fmt: MTLPixelFormat,
        usage: MTLTextureUsage,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, FfiError> {
        validate_texture_extent_2d(w, h, metal_device_max_texture_dim_2d(device))?;
        // SAFETY: `w` and `h` are validated non-zero and within the device's max 2D texture limit.
        let desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                fmt, w as usize, h as usize, false,
            )
        };
        desc.setUsage(usage);
        desc.setStorageMode(MTLStorageMode::Private);
        device
            .newTextureWithDescriptor(&desc)
            .ok_or(FfiError::Backend(
                "Metal texture allocation failed (out of memory)",
            ))
    }

    /// Allocates a `MTLStorageModePrivate` 2D texture (valid on both Apple Silicon and Intel discrete GPUs).
    pub(crate) fn make_tex(
        device: &ProtocolObject<dyn MTLDevice>,
        w: u32,
        h: u32,
        fmt: MTLPixelFormat,
        render_target: bool,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, FfiError> {
        let usage = if render_target {
            MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget
        } else {
            MTLTextureUsage::ShaderRead
        };
        make_tex_with_usage(device, w, h, fmt, usage)
    }

    fn open_color_encoder(
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        tex: &ProtocolObject<dyn MTLTexture>,
        extent: Option<[u32; 2]>,
        clear: Option<[f32; 4]>,
        load_existing: bool,
        err_msg: &'static str,
    ) -> Result<ActiveRenderEnc, FfiError> {
        let rpd = MTLRenderPassDescriptor::renderPassDescriptor();
        // SAFETY: color attachment index 0 is always valid on `MTLRenderPassDescriptor`.
        let att0 = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
        att0.setTexture(Some(tex));
        att0.setLoadAction(if clear.is_some() {
            MTLLoadAction::Clear
        } else if load_existing {
            MTLLoadAction::Load
        } else {
            MTLLoadAction::DontCare
        });
        att0.setStoreAction(MTLStoreAction::Store);
        if let Some(c) = clear {
            att0.setClearColor(MetalClearColor {
                red: f64::from(c[0]),
                green: f64::from(c[1]),
                blue: f64::from(c[2]),
                alpha: f64::from(c[3]),
            });
        }
        let enc = ActiveRenderEnc::new(
            cb.renderCommandEncoderWithDescriptor(&rpd)
                .ok_or(FfiError::Backend(err_msg))?,
        );
        if let Some([w, h]) = extent {
            enc.setViewport(MetalViewport {
                originX: 0.0,
                originY: 0.0,
                width: f64::from(w),
                height: f64::from(h),
                znear: 0.0,
                zfar: 1.0,
            });
        }
        Ok(enc)
    }

    fn blit_copy_tex_rects(
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        src: &ProtocolObject<dyn MTLTexture>,
        dst: &ProtocolObject<dyn MTLTexture>,
        bound: [u32; 2],
        rects: &[[u32; 4]],
    ) -> Result<(), FfiError> {
        let Some(blit) = required_blit_encoder(bound, rects, || {
            cb.blitCommandEncoder().map(ActiveBlitEnc::new)
        })?
        else {
            return Ok(());
        };
        for &[ax, ay, aw, ah] in rects {
            let (w, h) = (
                aw.min(bound[0].saturating_sub(ax)),
                ah.min(bound[1].saturating_sub(ay)),
            );
            if w == 0 || h == 0 {
                continue;
            }
            let orig = MetalOrigin {
                x: ax as usize,
                y: ay as usize,
                z: 0,
            };
            let sz = MetalSize {
                width: w as usize,
                height: h as usize,
                depth: 1,
            };
            // SAFETY: caller ensures `bound` fits both `src` and `dst`; `(orig, sz)` is clamped to `bound`.
            unsafe {
                blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    src, 0, 0, orig, sz, dst, 0, 0, orig,
                );
            }
        }
        blit.end();
        Ok(())
    }

    fn clear_tex_in_cb(
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        tex: &ProtocolObject<dyn MTLTexture>,
    ) -> Result<(), FfiError> {
        open_color_encoder(
            cb,
            tex,
            None,
            Some([0.0; 4]),
            false,
            "Metal clear render encoder failed",
        )?
        .end();
        Ok(())
    }

    /// Submits a zero-clear command buffer on `queue` without stalling the calling thread,
    /// attaching a dedicated auxiliary error-only completion handler (`R2-01` + `J12`) so GPU
    /// execution errors or device loss invalidate the cached texture via `failed_flag` and
    /// propagate on the next frame without touching any render frame slot or present counter.
    ///
    /// Sets `*device_lost = true` if command-buffer allocation fails; callers MUST NOT cache `tex`
    /// when this returns `Err`.
    pub(crate) fn clear_tex_async(
        queue: &ProtocolObject<dyn MTLCommandQueue>,
        tex: &ProtocolObject<dyn MTLTexture>,
        completed_shared: &Arc<MetalCompletedShared>,
        failed_flag: &Arc<AtomicBool>,
        device_lost: &mut bool,
    ) -> Result<(), FfiError> {
        let Some(cb) = queue.commandBuffer() else {
            *device_lost = true;
            return Err(FfiError::Backend("Metal commandBuffer failed"));
        };
        clear_tex_in_cb(&cb, tex)?;
        attach_aux_clear_completed_handler(&cb, completed_shared, failed_flag);
        cb.commit();
        Ok(())
    }

    fn view_in_live_resize(view: &AnyObject) -> bool {
        // SAFETY: `view` is a live `NSView`; `respondsToSelector:` and `inLiveResize` are standard AppKit methods.
        unsafe {
            let responds: bool = msg_send![view, respondsToSelector: sel!(inLiveResize)];
            responds && msg_send![view, inLiveResize]
        }
    }

    fn query_view_bounds(view: &AnyObject) -> CoreCGRect {
        // SAFETY: `view` is a live `NSView`; `bounds` returns an `NSRect` (`CGRect` ABI).
        unsafe { msg_send![view, bounds] }
    }

    #[inline]
    fn f64_dim_to_u32(v: f64) -> u32 {
        if v.is_finite() && v > 0.0 {
            v.round().min(f64::from(u32::MAX)) as u32
        } else {
            0
        }
    }

    fn query_activation_policy_prohibited() -> bool {
        let Some(thread_cls) = AnyClass::get(c"NSThread") else {
            return false;
        };
        // SAFETY: `+[NSThread isMainThread]` is a documented Foundation class method.
        let is_main: bool = unsafe { msg_send![thread_cls, isMainThread] };
        if !is_main {
            return false;
        }
        let Some(app_cls) = AnyClass::get(c"NSApplication") else {
            return false;
        };
        // SAFETY: On the main thread, `+[NSApplication sharedApplication]` returns the singleton
        // `NSApplication`, whose `activationPolicy` returns `NSApplicationActivationPolicy` (`2 == Prohibited`).
        unsafe {
            let app: Option<Retained<AnyObject>> = msg_send![app_cls, sharedApplication];
            let Some(app) = app else {
                return false;
            };
            let policy: isize = msg_send![&*app, activationPolicy];
            policy == 2
        }
    }

    struct MacosProcessHostIdentity {
        process_name: String,
        bundle_path: String,
        activation_policy_prohibited: bool,
        process_out_of_process: bool,
    }

    fn cached_macos_process_identity() -> &'static MacosProcessHostIdentity {
        static IDENTITY: std::sync::OnceLock<MacosProcessHostIdentity> = std::sync::OnceLock::new();
        IDENTITY.get_or_init(|| {
            let process_name = NSProcessInfo::processInfo().processName().to_string();
            let bundle_path = NSBundle::mainBundle().bundlePath().to_string();
            let activation_policy_prohibited = query_activation_policy_prohibited();
            let process_out_of_process = is_out_of_process_macos_host(
                true,
                activation_policy_prohibited,
                None,
                Some(process_name.as_str()),
                &bundle_path,
            );
            MacosProcessHostIdentity {
                process_name,
                bundle_path,
                activation_policy_prohibited,
                process_out_of_process,
            }
        })
    }

    /// Queries live AppKit visibility & geometry for an attached `NSView`:
    /// `(view_hidden, has_window, occlusion_bits, is_out_of_process, view_w, view_h)`.
    fn query_view_visibility(view: &AnyObject) -> (bool, bool, u64, bool, u32, u32) {
        // SAFETY: `view` is a live `NSView`; `respondsToSelector:` and `isHiddenOrHasHiddenAncestor`
        // are standard AppKit methods returning `BOOL`.
        let view_hidden = unsafe {
            let responds: bool =
                msg_send![view, respondsToSelector: sel!(isHiddenOrHasHiddenAncestor)];
            responds && msg_send![view, isHiddenOrHasHiddenAncestor]
        };
        let bounds = query_view_bounds(view);
        let view_w = f64_dim_to_u32(bounds.size.width);
        let view_h = f64_dim_to_u32(bounds.size.height);
        // SAFETY: `view` is a live `NSView`; `window` returns an optional `NSWindow`.
        let win: Option<Retained<AnyObject>> = unsafe { msg_send![view, window] };
        let Some(win) = win else {
            return (view_hidden, false, 0, false, view_w, view_h);
        };
        // SAFETY: `win` is a live `NSWindow`; `occlusionState` is a standard AppKit method.
        let state: usize = unsafe { msg_send![&*win, occlusionState] };
        // SAFETY: `win` is a live `NSWindow`; `contentView` returns an optional `NSView`.
        let content_view: Option<Retained<AnyObject>> = unsafe { msg_send![&*win, contentView] };
        let hosted = content_view
            .as_deref()
            .is_none_or(|cv| !core::ptr::eq(cv, view));
        let is_out_of_process = if !hosted {
            false
        } else {
            let proc_id = cached_macos_process_identity();
            if proc_id.process_out_of_process {
                true
            } else {
                let parent_window_class = win.class().name().to_str().ok();
                is_out_of_process_macos_host(
                    true,
                    proc_id.activation_policy_prohibited,
                    parent_window_class,
                    Some(proc_id.process_name.as_str()),
                    &proc_id.bundle_path,
                )
            }
        };
        (
            view_hidden,
            true,
            state as u64,
            is_out_of_process,
            view_w,
            view_h,
        )
    }

    fn query_view_backing_scale(view: &AnyObject) -> Option<f64> {
        // SAFETY: `view` is a live `NSView`; `window` returns an optional `NSWindow`.
        let win: Option<Retained<AnyObject>> = unsafe { msg_send![view, window] };
        if let Some(win) = win {
            // SAFETY: `win` is a live `NSWindow` returned by `[view window]`.
            let scale: f64 = unsafe { msg_send![&*win, backingScaleFactor] };
            if scale.is_finite() && scale > 0.0 {
                return Some(scale);
            }
        }
        // Deferred DAW attach: `[view window]` may still be nil before the host inserts the view;
        // fall back to `[NSScreen mainScreen].backingScaleFactor` so Retina scale is not stuck at 1.0.
        let screen_cls = AnyClass::get(c"NSScreen")?;
        // SAFETY: `mainScreen` is a documented `NSScreen` class method returning an optional `NSScreen`.
        let main_screen: Option<Retained<AnyObject>> = unsafe { msg_send![screen_cls, mainScreen] };
        let screen = main_screen?;
        // SAFETY: `screen` is a live `NSScreen` returned by `[NSScreen mainScreen]`.
        let scale: f64 = unsafe { msg_send![&*screen, backingScaleFactor] };
        (scale.is_finite() && scale > 0.0).then_some(scale)
    }

    fn sync_layer_scale(view: &AnyObject, layer: &CALayer) {
        if let Some(scale) = query_view_backing_scale(view)
            && should_sync_layer_scale(layer.contentsScale(), scale)
        {
            layer.setContentsScale(scale);
        }
    }

    fn open_binary_archive(
        device: &ProtocolObject<dyn MTLDevice>,
        path: Option<&std::path::Path>,
    ) -> (
        Option<Retained<ProtocolObject<dyn MTLBinaryArchive>>>,
        usize,
    ) {
        if METAL_BINARY_ARCHIVE_QUARANTINED.load(Ordering::Acquire) {
            if let Some(p) = path {
                let _ = std::fs::remove_file(p);
            }
            return (None, 0);
        }
        let Some(p) = path else { return (None, 0) };
        if AnyClass::get(c"MTLBinaryArchiveDescriptor").is_none() {
            return (None, 0);
        }
        let desc = MTLBinaryArchiveDescriptor::new();
        let mut loaded = 0usize;
        let mut arch = None;
        if let Ok(meta) = std::fs::metadata(p)
            && meta.len() > 0
            && meta.len() <= (64 << 20)
            && let Some(url) = file_url(p)
        {
            desc.setUrl(Some(&url));
            if let Ok(a) = device.newBinaryArchiveWithDescriptor_error(&desc) {
                loaded = meta.len() as usize;
                arch = Some(a);
            }
        }
        if arch.is_none() {
            desc.setUrl(None);
            arch = device.newBinaryArchiveWithDescriptor_error(&desc).ok();
        }
        (arch, loaded)
    }

    const fn atlas_fmt(f: AtlasFormat) -> MTLPixelFormat {
        match f {
            AtlasFormat::R8Unorm => MTLPixelFormat::R8Unorm,
            AtlasFormat::Rgba8Unorm => MTLPixelFormat::RGBA8Unorm,
            AtlasFormat::R32Float => MTLPixelFormat::R32Float,
            AtlasFormat::Rgba16Float => MTLPixelFormat::RGBA16Float,
            AtlasFormat::Rgba32Float => MTLPixelFormat::RGBA32Float,
        }
    }

    struct MetalTypedContext<'a> {
        device: &'a ProtocolObject<dyn MTLDevice>,
        target: Retained<ProtocolObject<dyn MTLTexture>>,
        target_extent: [u32; 2],
        staging_buf: &'a ProtocolObject<dyn MTLBuffer>,
        records_buf: Option<&'a ProtocolObject<dyn MTLBuffer>>,
        ssbo: [(usize, usize); 2],
        atlas_staging_offset: usize,
        atlas_staging_end: usize,
        max_atlas_chunk_bytes: usize,
        sampler: &'a ProtocolObject<dyn MTLSamplerState>,
        dummy_tex: &'a ProtocolObject<dyn MTLTexture>,
        tex_slots: [&'a ProtocolObject<dyn MTLTexture>; 6],
        blur_scratch: Option<(&'a ProtocolObject<dyn MTLTexture>, [u32; 2])>,
        stroke_direct: Option<&'a ProtocolObject<dyn MTLRenderPipelineState>>,
        stroke_cov: Option<&'a ProtocolObject<dyn MTLRenderPipelineState>>,
        has_stroke_grad: bool,
    }

    struct PendingMetalPass {
        tex: Retained<ProtocolObject<dyn MTLTexture>>,
        extent: [u32; 2],
        clear: Option<[f32; 4]>,
        load_existing: bool,
    }

    struct MetalTypedExecutor<'a> {
        state: MetalPassState,
        encoder: Option<ActiveRenderEnc>,
        pending_pass: Option<PendingMetalPass>,
        enc_cache: MetalEncoderCache,
        command_buffer: &'a ProtocolObject<dyn MTLCommandBuffer>,
        pipelines: &'a [MtlPso],
        blend_pipes: &'a [morf_hal_core::BlendEntry<MtlPso>],
        atlases: &'a [(MtlTex, AtlasTextureDesc)],
        ctx: MetalTypedContext<'a>,
        glyph_bake: Option<GlyphBakeArgs<'a>>,
        origin: LayerOrigin,
        active_pipe: Option<MtlPso>,
        active_profile: MetalBindProfile,
        cur_pipe: Option<MtlPso>,
        multiply_pass2: Option<MtlPso>,
        active_target: Option<MtlTex>,
        image_atlas_override: Option<&'a ProtocolObject<dyn MTLTexture>>,
        mfx: Option<effects::MetalFx<'a>>,
        layers: Vec<(usize, GpuLayer, effects::MetalSavedTarget)>,
        chunk_buffers: Vec<MtlBuf>,
    }

    impl<'a> MetalTypedExecutor<'a> {
        fn new(
            command_buffer: &'a ProtocolObject<dyn MTLCommandBuffer>,
            pipelines: &'a [MtlPso],
            blend_pipes: &'a [morf_hal_core::BlendEntry<MtlPso>],
            staging_ptr: *mut u8,
            staging_capacity: usize,
            atlases: &'a [(MtlTex, AtlasTextureDesc)],
            ctx: MetalTypedContext<'a>,
        ) -> Self {
            let atlas_cursor = ctx.atlas_staging_offset;
            Self {
                // SAFETY: the live staging MTLBuffer covers the ring and all per-slot atlas slices.
                state: MetalPassState {
                    ring_capacity: staging_capacity,
                    ..unsafe {
                        MetalPassState::new(staging_ptr, ctx.staging_buf.length(), atlas_cursor)
                    }
                },
                encoder: None,
                pending_pass: None,
                enc_cache: MetalEncoderCache::new(),
                command_buffer,
                pipelines,
                blend_pipes,
                atlases,
                ctx,
                glyph_bake: None,
                origin: LayerOrigin::ZERO,
                active_pipe: None,
                active_profile: MetalBindProfile::Quad,
                cur_pipe: None,
                multiply_pass2: None,
                active_target: None,
                image_atlas_override: None,
                mfx: None,
                layers: Vec::new(),
                chunk_buffers: Vec::new(),
            }
        }

        fn take_chunk_buffers(&mut self) -> Vec<MtlBuf> {
            core::mem::take(&mut self.chunk_buffers)
        }

        #[inline]
        const fn metal_scissor(&self) -> MetalScissorRect {
            MetalScissorRect {
                x: self.state.scissor.x,
                y: self.state.scissor.y,
                width: self.state.scissor.width,
                height: self.state.scissor.height,
            }
        }

        #[inline]
        fn root_extent(&self) -> [u32; 2] {
            self.layers
                .first()
                .map_or(self.state.pass_extent, |l| l.2.pass_extent)
        }

        fn quad_push(&self) -> [u32; 4] {
            let [w, h] = self.state.pass_extent;
            [
                (w as f32).to_bits(),
                (h as f32).to_bits(),
                (self.origin.x as f32).to_bits(),
                (self.origin.y as f32).to_bits(),
            ]
        }

        fn open_encoder_now(
            cb: &ProtocolObject<dyn MTLCommandBuffer>,
            pass: PendingMetalPass,
        ) -> Result<ActiveRenderEnc, FfiError> {
            let enc = open_color_encoder(
                cb,
                &pass.tex,
                Some(pass.extent),
                pass.clear,
                pass.load_existing,
                "Metal renderCommandEncoderWithDescriptor failed",
            )?;
            enc.setCullMode(MTLCullMode::None);
            Ok(enc)
        }

        fn ensure_encoder(&mut self) -> Result<(), FfiError> {
            if self.encoder.is_some() {
                return Ok(());
            }
            let pass = self
                .pending_pass
                .take()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            self.encoder = Some(Self::open_encoder_now(self.command_buffer, pass)?);
            self.enc_cache.reset();
            Ok(())
        }

        fn end_current_encoder(&mut self) -> Result<(), FfiError> {
            if let Some(enc) = self.encoder.take() {
                enc.end();
            } else if let Some(pass) = self.pending_pass.take()
                && pass.clear.is_some()
            {
                // Preserve required clears even when no draw calls followed.
                let enc = Self::open_encoder_now(self.command_buffer, pass)?;
                enc.end();
            }
            self.enc_cache.reset();
            Ok(())
        }

        fn open_target_pass(
            &mut self,
            tex: Retained<ProtocolObject<dyn MTLTexture>>,
            extent: [u32; 2],
            clear: Option<[f32; 4]>,
            load_existing: bool,
        ) -> Result<(), FfiError> {
            // Defer encoder creation until the first draw so empty Load/DontCare passes
            // never trigger `endEncoding` without draw validation warnings.
            self.active_target = Some(tex.clone());
            self.pending_pass = Some(PendingMetalPass {
                tex,
                extent,
                clear,
                load_existing,
            });
            self.enc_cache.reset();
            Ok(())
        }

        fn bind_resources<const N: usize>(
            &mut self,
            pipe: &ProtocolObject<dyn MTLRenderPipelineState>,
            profile: MetalBindProfile,
            push: [u32; N],
            backdrop_override: Option<&ProtocolObject<dyn MTLTexture>>,
        ) -> Result<(), FfiError> {
            self.ensure_encoder()?;
            let enc = self
                .encoder
                .as_deref()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            let sc = [
                self.state.scissor.x,
                self.state.scissor.y,
                self.state.scissor.width,
                self.state.scissor.height,
            ];
            if self.enc_cache.needs_scissor(sc) {
                enc.setScissorRect(self.metal_scissor());
            }
            let pipe_ptr = core::ptr::from_ref(pipe).cast::<()>() as usize;
            if self.enc_cache.needs_pipe(pipe_ptr) {
                enc.setRenderPipelineState(pipe);
            }
            let staging_ptr = core::ptr::from_ref(self.ctx.staging_buf).cast::<()>() as usize;
            let (p_off, _) = self.ctx.ssbo[0];
            let (s_off, _) = self.ctx.ssbo[1];
            // SAFETY: `staging_buf` outlives the command buffer and offsets are validated.
            unsafe {
                if self.enc_cache.needs_vbuf(0, staging_ptr, p_off) {
                    enc.setVertexBuffer_offset_atIndex(Some(self.ctx.staging_buf), p_off, 0);
                }
                if profile.is_stroke() && self.enc_cache.needs_vbuf(1, staging_ptr, s_off) {
                    enc.setVertexBuffer_offset_atIndex(Some(self.ctx.staging_buf), s_off, 1);
                }
                if !profile.is_stroke() && self.enc_cache.needs_fbuf(0, staging_ptr, p_off) {
                    enc.setFragmentBuffer_offset_atIndex(Some(self.ctx.staging_buf), p_off, 0);
                }
                if self.enc_cache.needs_fbuf(1, staging_ptr, s_off) {
                    enc.setFragmentBuffer_offset_atIndex(Some(self.ctx.staging_buf), s_off, 1);
                }
            }
            // SAFETY: encoder immediately copies all four quad or eight stroke push words.
            unsafe {
                if self.enc_cache.needs_vbytes(&push) {
                    enc.setVertexBytes_length_atIndex(
                        NonNull::from(&push).cast(),
                        core::mem::size_of_val(&push),
                        2,
                    );
                }
                if self.enc_cache.needs_fbytes(&push) {
                    enc.setFragmentBytes_length_atIndex(
                        NonNull::from(&push).cast(),
                        core::mem::size_of_val(&push),
                        2,
                    );
                }
            }
            if let Some(records_buf) = self.ctx.records_buf {
                let rec_ptr = core::ptr::from_ref(records_buf).cast::<()>() as usize;
                // SAFETY: `records_buf` outlives the command buffer.
                unsafe {
                    if profile.is_stroke() && self.enc_cache.needs_vbuf(3, rec_ptr, 0) {
                        enc.setVertexBuffer_offset_atIndex(Some(records_buf), 0, 3);
                    }
                    if self.enc_cache.needs_fbuf(3, rec_ptr, 0) {
                        enc.setFragmentBuffer_offset_atIndex(Some(records_buf), 0, 3);
                    }
                }
            }
            for &i in profile.fragment_texture_slots() {
                let slot_tex = if i == 2 {
                    backdrop_override.unwrap_or(self.ctx.tex_slots[i])
                } else if i == 3 {
                    self.image_atlas_override.unwrap_or(self.ctx.tex_slots[i])
                } else {
                    self.ctx.tex_slots[i]
                };
                // Avoid Metal validation R/W hazards whenever a sampled slot aliases the active render target
                // (e.g. `glyph_atlas` during glyph bake or `blur_scratch` during union stroke Pass 1).
                let t = if self
                    .active_target
                    .as_deref()
                    .is_some_and(|tgt| core::ptr::eq(slot_tex, tgt))
                {
                    self.ctx.dummy_tex
                } else {
                    slot_tex
                };
                let t_ptr = core::ptr::from_ref(t).cast::<()>() as usize;
                if self.enc_cache.needs_ftex(i, t_ptr) {
                    // SAFETY: `t` outlives the command buffer.
                    unsafe {
                        enc.setFragmentTexture_atIndex(Some(t), i);
                    }
                }
            }
            if profile.uses_fragment_sampler() {
                let samp_ptr = core::ptr::from_ref(self.ctx.sampler).cast::<()>() as usize;
                if self.enc_cache.needs_fsamp(samp_ptr) {
                    // SAFETY: `sampler` outlives the command buffer.
                    unsafe {
                        enc.setFragmentSamplerState_atIndex(Some(self.ctx.sampler), 0);
                    }
                }
            }
            Ok(())
        }

        fn draw_quads<const N: usize>(
            &mut self,
            pipe: &ProtocolObject<dyn MTLRenderPipelineState>,
            profile: MetalBindProfile,
            push: [u32; N],
            backdrop_override: Option<&ProtocolObject<dyn MTLTexture>>,
            instance_count: u32,
            first_instance: u32,
        ) -> Result<(), FfiError> {
            self.bind_resources(pipe, profile, push, backdrop_override)?;
            let enc = self
                .encoder
                .as_deref()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            draw_triangles(enc, 0, 6, instance_count, first_instance);
            Ok(())
        }

        fn save_parent(&self) -> effects::MetalSavedTarget {
            effects::MetalSavedTarget {
                tex: self.ctx.target.clone(),
                pass_extent: self.state.pass_extent,
                origin: self.origin.as_array(),
                scissor: self.metal_scissor(),
            }
        }

        fn enter_target_pass(
            &mut self,
            tex: Retained<ProtocolObject<dyn MTLTexture>>,
            extent: [u32; 2],
            origin: LayerOrigin,
            scissor: MTLScissorRect,
            clear: Option<[f32; 4]>,
            load_existing: bool,
        ) -> Result<(), FfiError> {
            self.ctx.target = tex.clone();
            self.ctx.target_extent = extent;
            self.state.pass_extent = extent;
            self.origin = origin;
            self.state.scissor = scissor;
            self.open_target_pass(tex, extent, clear, load_existing)?;
            let first = self
                .pipelines
                .first()
                .ok_or(FfiError::UnknownPipeline(PipelineId(0)))?
                .clone();
            self.active_pipe = Some(first);
            self.active_profile = MetalBindProfile::Quad;
            self.cur_pipe = None;
            self.multiply_pass2 = None;
            Ok(())
        }

        fn reopen_parent_pass(
            &mut self,
            parent: effects::MetalSavedTarget,
        ) -> Result<(), FfiError> {
            let sc = MTLScissorRect {
                x: parent.scissor.x,
                y: parent.scissor.y,
                width: parent.scissor.width,
                height: parent.scissor.height,
            };
            self.enter_target_pass(
                parent.tex,
                parent.pass_extent,
                LayerOrigin::new(parent.origin[0], parent.origin[1]),
                sc,
                None,
                true,
            )
        }
    }

    impl FfiExecutor for MetalTypedExecutor<'_> {
        fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
            self.state.validate_begin_pass(desc)?;
            if let Some((atlas_tex, bake_pipe, first, count, clear)) = self.glyph_bake.take()
                && (count > 0 || clear)
            {
                let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
                self.open_target_pass(
                    atlas_tex.retain(),
                    [side, side],
                    clear.then_some([0.0; 4]),
                    !clear,
                )?;
                self.state.set_full_scissor(side, side);
                if count > 0 {
                    self.draw_quads(
                        bake_pipe,
                        MetalBindProfile::Quad,
                        [
                            (side as f32).to_bits(),
                            (side as f32).to_bits(),
                            (-1.0f32).to_bits(),
                            0,
                        ],
                        None,
                        count,
                        first,
                    )?;
                }
                self.end_current_encoder()?;
            }
            let target = self.ctx.target.clone();
            self.open_target_pass(target, [desc.width, desc.height], desc.clear_color, true)?;
            // Commit `in_pass = true` only after fallible glyph bake and target pass open succeed.
            self.state.enter_pass_unchecked(desc);
            self.cur_pipe = None;
            self.multiply_pass2 = None;
            self.image_atlas_override = None;
            self.origin = LayerOrigin::ZERO;
            Ok(())
        }

        fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
            let pso = self
                .pipelines
                .get(pipeline.0 as usize)
                .ok_or(FfiError::UnknownPipeline(pipeline))?
                .clone();
            self.active_pipe = Some(pso);
            self.active_profile = if pipeline.0 == 0 {
                MetalBindProfile::Quad
            } else {
                MetalBindProfile::CustomShader
            };
            self.cur_pipe = None;
            self.multiply_pass2 = None;
            self.state.bound = true;
            Ok(())
        }

        fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
            let r = self.state.set_scissor(rect)?;
            if let Some(enc) = self.encoder.as_deref()
                && self.enc_cache.needs_scissor([r.x, r.y, r.width, r.height])
            {
                enc.setScissorRect(self.metal_scissor());
            }
            Ok(())
        }

        fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
            self.state.upload_slice(offset, bytes, true)
        }

        fn upload_atlas_rect(&mut self, up: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
            let (tex, desc, row_bytes) = self.state.prepare_atlas_upload(self.atlases, &up)?;
            let required = row_bytes.saturating_mul(up.rect.height as usize);
            if required == 0 {
                return Ok(());
            }
            let aligned_cursor = self.state.atlas_cursor().next_multiple_of(16);
            if !self.state.staging_ptr.is_null()
                && aligned_cursor
                    .checked_add(required)
                    .is_some_and(|end| end <= self.ctx.atlas_staging_end)
            {
                let (offset, staged) = self.state.stage_atlas_upload(
                    self.ctx.atlas_staging_end,
                    row_bytes,
                    &up,
                    &desc,
                )?;
                return encode_atlas_blit(
                    self.command_buffer,
                    self.ctx.staging_buf,
                    tex,
                    offset,
                    row_bytes,
                    staged,
                    up.rect,
                );
            }
            // Chunk oversized uploads (e.g. exceeding `maxBufferLength / 4` on 256 MiB Intel Macs)
            // into bounded row-band staging buffers retained for the active command buffer.
            let chunk_limit = self.ctx.max_atlas_chunk_bytes.max(row_bytes);
            for chunk in AtlasRowChunks::try_new(up.rect, row_bytes, chunk_limit)? {
                let chunk_buf = self
                    .ctx
                    .device
                    .newBufferWithLength_options(
                        chunk.staged_bytes,
                        MTLResourceOptions::StorageModeShared,
                    )
                    .ok_or(FfiError::Backend(
                        "Metal atlas chunk staging buffer allocation failed (out of memory)",
                    ))?;
                let dst_ptr = chunk_buf.contents().as_ptr().cast::<u8>();
                // SAFETY: `chunk_buf` is a freshly allocated `StorageModeShared` buffer of `chunk.staged_bytes` writable bytes.
                let staged =
                    unsafe { stage_atlas_chunk_rows(dst_ptr, row_bytes, &up, &desc, chunk)? };
                encode_atlas_blit(
                    self.command_buffer,
                    &chunk_buf,
                    tex,
                    0,
                    row_bytes,
                    staged,
                    chunk.rect,
                )?;
                self.chunk_buffers.push(chunk_buf);
            }
            Ok(())
        }

        fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
            self.state.require_in_pass("DrawInstanced")?;
            let active = self
                .active_pipe
                .as_ref()
                .ok_or(FfiError::NoPipelineBound)?
                .clone();
            if draw.vertex_count == 0 || draw.instance_count == 0 {
                return Ok(());
            }
            let needs_rebind = self.encoder.is_none()
                || self
                    .cur_pipe
                    .as_deref()
                    .is_none_or(|cur| !core::ptr::eq(cur, &*active));
            if needs_rebind {
                let push = self.quad_push();
                self.bind_resources(&active, self.active_profile, push, None)?;
                self.cur_pipe = Some(active.clone());
            } else if let Some(enc) = self.encoder.as_deref() {
                let sc = [
                    self.state.scissor.x,
                    self.state.scissor.y,
                    self.state.scissor.width,
                    self.state.scissor.height,
                ];
                if self.enc_cache.needs_scissor(sc) {
                    enc.setScissorRect(self.metal_scissor());
                }
            }
            let enc = self
                .encoder
                .as_deref()
                .ok_or(FfiError::Backend("null Metal render encoder"))?;
            encode_draw_instanced(enc, Some(&active), self.multiply_pass2.as_deref(), draw);
            Ok(())
        }

        fn draw_stroke(&mut self, stroke: StrokeDraw) -> Result<(), FfiError> {
            self.state.require_bound_in_pass("DrawStroke")?;
            let stroke_direct = self
                .ctx
                .stroke_direct
                .ok_or(FfiError::Backend("Metal stroke pipeline missing"))?;
            let [pw, ph] = self.state.pass_extent;
            if !stroke.union {
                if stroke.segs == 0 {
                    return Ok(());
                }
                let push = [
                    (pw as f32).to_bits(),
                    (ph as f32).to_bits(),
                    stroke.target,
                    if stroke.batch { 3 } else { 0 },
                    self.origin.x,
                    self.origin.y,
                    0,
                    0,
                ];
                self.draw_quads(
                    stroke_direct,
                    MetalBindProfile::Stroke {
                        grad: self.ctx.has_stroke_grad,
                    },
                    push,
                    None,
                    stroke.segs,
                    0,
                )?;
                self.cur_pipe = Some(stroke_direct.retain());
                return Ok(());
            }
            let scratch_extent = self.ctx.blur_scratch.map_or([0; 2], |(_, ext)| ext);
            let win = validate_stroke_window(stroke.window, self.root_extent(), scratch_extent)?;
            let Some((blur_scratch, _)) = self.ctx.blur_scratch else {
                return Err(FfiError::InvalidDimensions {
                    width: win.width,
                    height: win.height,
                });
            };
            if stroke.segs == 0 {
                return Ok(());
            }
            let stroke_cov = self
                .ctx
                .stroke_cov
                .ok_or(FfiError::Backend("Metal stroke coverage pipeline missing"))?;
            let (ww, wh) = (win.width, win.height);
            let saved_scissor = self.state.scissor;
            self.end_current_encoder()?;
            // Pass 1: MAX-blend coverage into scratch (cleared to 0).
            self.open_target_pass(blur_scratch.retain(), [ww, wh], Some([0.0; 4]), false)?;
            self.state.set_full_scissor(ww, wh);
            self.draw_quads(
                stroke_cov,
                MetalBindProfile::Stroke { grad: false },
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
                None,
                stroke.segs,
                0,
            )?;
            self.end_current_encoder()?;
            // Pass 2: composite scratch coverage into target (load existing).
            self.state.scissor = saved_scissor;
            let target = self.ctx.target.clone();
            self.open_target_pass(target, [pw, ph], None, true)?;
            self.draw_quads(
                stroke_direct,
                MetalBindProfile::Stroke {
                    grad: self.ctx.has_stroke_grad,
                },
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
                Some(blur_scratch),
                1,
                0,
            )?;
            self.cur_pipe = Some(stroke_direct.retain());
            Ok(())
        }

        fn backdrop_blur(&mut self, barrier: BackdropBarrier) -> Result<(), FfiError> {
            self.state.require_bound_in_pass("BackdropBlur")?;
            let parent = self.save_parent();
            self.end_current_encoder()?;
            let mfx = self
                .mfx
                .as_mut()
                .ok_or(FfiError::Backend("backdrop effect without MetalFx"))?;
            let bd = *mfx
                .fx
                .backdrops
                .iter()
                .find(|b| b.prim == barrier.prim)
                .ok_or(FfiError::Backend("missing GpuBackdrop for barrier"))?;
            mfx.backdrop_effect(bd, &parent)?;
            self.reopen_parent_pass(parent)
        }

        fn push_layer(&mut self, layer_id: u32) -> Result<(), FfiError> {
            self.state.require_in_pass("PushLayer")?;
            let parent = self.save_parent();
            self.end_current_encoder()?;
            let mfx = self
                .mfx
                .as_mut()
                .ok_or(FfiError::Backend("PushLayer without MetalFx"))?;
            let layer = *mfx
                .fx
                .layers
                .get(layer_id as usize)
                .ok_or(FfiError::Backend("layer index out of range"))?;
            let (pool_idx, tex, extent) = mfx.push_layer(layer)?;
            self.layers.push((pool_idx, layer, parent));
            self.enter_target_pass(
                tex,
                extent,
                LayerOrigin::new(layer.rect[0], layer.rect[1]),
                MTLScissorRect {
                    x: 0,
                    y: 0,
                    width: extent[0] as usize,
                    height: extent[1] as usize,
                },
                Some([0.0; 4]),
                false,
            )?;
            self.state.bound = true;
            Ok(())
        }

        fn pop_layer(&mut self, _layer_id: u32) -> Result<(), FfiError> {
            self.state.require_in_pass("PopLayer")?;
            let (pool_idx, layer, parent) = self
                .layers
                .pop()
                .ok_or(FfiError::Backend("PopLayer without matching PushLayer"))?;
            self.end_current_encoder()?;
            let mfx = self
                .mfx
                .as_mut()
                .ok_or(FfiError::Backend("PopLayer without MetalFx"))?;
            mfx.pop_layer(pool_idx, layer, &parent)?;
            self.reopen_parent_pass(parent)
        }

        fn bind_image_atlas(&mut self, atlas: AtlasTextureId) -> Result<(), FfiError> {
            self.state.require_in_pass("BindImageAtlas")?;
            if atlas == AtlasTextureId::IMAGES {
                self.image_atlas_override = None;
            } else {
                let tex = self
                    .atlases
                    .iter()
                    .find(|(_, d)| d.id == atlas)
                    .map(|(t, _)| &**t)
                    .ok_or(FfiError::UnknownAtlas(atlas))?;
                self.image_atlas_override = Some(tex);
            }
            self.cur_pipe = None;
            Ok(())
        }

        fn bind_shader(&mut self, slot: Option<u32>, blend: BlendMode) -> Result<(), FfiError> {
            self.state.require_in_pass("BindShader")?;
            let (pso, pass2) =
                morf_hal_core::frame::binding(self.pipelines, self.blend_pipes, slot, blend)?;
            self.active_pipe = Some(pso);
            self.active_profile = if slot.is_none() {
                MetalBindProfile::Quad
            } else {
                MetalBindProfile::CustomShader
            };
            self.cur_pipe = None;
            self.multiply_pass2 = pass2;
            self.state.bound = true;
            Ok(())
        }

        fn end_render_pass(&mut self) -> Result<(), FfiError> {
            self.state.exit_pass()?;
            self.active_target = None;
            self.end_current_encoder()
        }

        fn present(&mut self, _surface: SurfaceId) -> Result<(), FfiError> {
            if self.state.in_pass {
                return Err(FfiError::PresentInsideRenderPass);
            }
            Ok(())
        }

        fn finish(&mut self) -> Result<(), FfiError> {
            self.state.finish()
        }
    }

    // Explicit `CATransaction` scope for Apple's `CAMetalLayer.presentsWithTransaction` contract:
    // opens `CATransaction::begin()` + `setDisableActions(true)` before enabling transactional
    // presentation, and commits the transaction BEFORE resetting `presentsWithTransaction = false`
    // so remote `CALayerHost` compositors never see the flag cleared mid-transaction.
    struct ResizeTransaction {
        layer: Retained<CAMetalLayer>,
        tx_open: bool,
    }

    impl ResizeTransaction {
        fn begin(layer: &Retained<CAMetalLayer>) -> Option<Self> {
            if !layer.respondsToSelector(sel!(setPresentsWithTransaction:)) {
                return None;
            }
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            layer.setPresentsWithTransaction(true);
            Some(Self {
                layer: layer.clone(),
                tx_open: true,
            })
        }
    }

    impl Drop for ResizeTransaction {
        fn drop(&mut self) {
            if self.tx_open {
                self.tx_open = false;
                CATransaction::commit();
            }
            self.layer.setPresentsWithTransaction(false);
        }
    }

    #[test]
    fn resize_transaction_ends_even_without_another_frame() {
        autoreleasepool(|_| {
            let layer = CAMetalLayer::layer();
            assert!(!layer.presentsWithTransaction());
            {
                let _scope = ResizeTransaction::begin(&layer).expect("transaction API");
                assert!(layer.presentsWithTransaction());
            }
            assert!(!layer.presentsWithTransaction());
        });
    }

    #[derive(Debug)]
    struct MetalSurface {
        ns_view: NonNull<AnyObject>,
        layer: Retained<CAMetalLayer>,
        layer_addr: usize,
        drawable_prefetch: Option<MetalDrawablePrefetcher>,
        format: MTLPixelFormat,
        extent: [u32; 2],
        transparent: bool,
        last_present_mode: MetalPresentMode,
        tracker: DrawableTracker,
        has_been_visible: AtomicBool,
        presented_frames: u64,
        consecutive_nil_drawables: u32,
    }

    /// Acquires exclusive per-layer-address quiescence for main-thread `CAMetalLayer` mutations,
    /// `presentsWithTransaction`, or synchronous `nextDrawable()`, covering both the current
    /// prefetcher worker and any abandoned worker from a prior detach of the same `CAMetalLayer`.
    fn quiesce_surface_layer(
        surf: &MetalSurface,
        max_wait: core::time::Duration,
    ) -> Option<LayerOpGuard> {
        if let Some(pf) = surf.drawable_prefetch.as_ref() {
            pf.invalidate_and_quiesce_guard(max_wait)
        } else {
            METAL_LAYER_QUIESCENCE.try_acquire_sync(surf.layer_addr, max_wait)
        }
    }

    #[derive(Clone, Default)]
    struct DebugStageHook(Option<Arc<dyn HalStageHook>>);

    impl core::fmt::Debug for DebugStageHook {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str(if self.0.is_some() {
                "Some(<stage_hook>)"
            } else {
                "None"
            })
        }
    }

    #[derive(Debug, Default)]
    struct MetalPost {
        extent: [u32; 2],
        cap: [u32; 2],
        bloom: [Option<Retained<ProtocolObject<dyn MTLTexture>>>; 3],
        output: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
        presented: bool,
    }

    #[derive(Debug, Default)]
    struct MetalSlot {
        reads: morf_hal_core::device::StagingReads,
        cb: Option<MtlCmdBuf>,
        frame: u64,
        error_claimed: Option<Arc<FrameErrorClaim>>,
    }

    /// Owns an `MTLBinaryArchive` strictly serialized behind `SharedMetal::pipelines`.
    #[derive(Debug)]
    struct SendArchive(MtlArchive);

    // SAFETY: `MTLBinaryArchive` uses atomic ObjC retain/release and is accessed exclusively
    // under `SharedMetal::pipelines` (never concurrently across threads), and released inside
    // an `autoreleasepool` when `SharedMetal` drops.
    unsafe impl Send for SendArchive {}

    type MetalPipelineStore = SharedPipelineStore<MtlLib, MtlFn, MtlPso, MtlComputePso>;

    #[derive(Debug)]
    struct SharedMetalPipelines {
        store: MetalPipelineStore,
        binary_archive: Option<SendArchive>,
        pipeline_cache_tracker: CacheSaveTracker,
    }

    /// Process-local shared Metal device, command queue, sampler, binary archive, and immutable
    /// library/pipeline cache owned by [`SHARED_METAL`] keyed by `device.registryID()` while at
    /// least one [`MetalDevice`] instance is alive for that GPU.
    ///
    /// Lock order: `archive_io_lock` -> `pipelines` (strictly never reversed).
    ///
    /// Queue sharing rationale: Apple's Metal Best Practices Guide recommends a single shared
    /// long-lived `MTLCommandQueue` per `MTLDevice` because macOS enforces a finite per-device
    /// queue pool (~64 queues); sharing one queue avoids exhausting queue handles across 64+
    /// open plugin editors while preserving strict FIFO ordering for async texture clears.
    #[derive(Debug)]
    struct SharedMetal {
        registry_id: u64,
        archive_io_lock: Mutex<()>,
        core_warm: morf_hal_core::CoreWarm,
        pipelines: Mutex<SharedMetalPipelines>,
        pipeline_cache_path: Option<PathBuf>,
        pipeline_cache_loaded_bytes: usize,
        sampler: MtlSampler,
        queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        adapter_name: String,
        driver_version: String,
        low_power: bool,
        unified: bool,
        apple_gpu: bool,
        vram: u64,
        stable_device_id: u32,
        cache_key: u64,
        max_texture_dim_2d: u32,
    }

    fn select_metal_device() -> Option<Retained<ProtocolObject<dyn MTLDevice>>> {
        let all = MTLCopyAllDevices();
        let count = all.count();
        if count > 0 {
            let mut candidates = Vec::with_capacity(count);
            for i in 0..count {
                let dev = all.objectAtIndex(i);
                candidates.push(MetalDeviceCandidate {
                    low_power: dev.isLowPower(),
                    headless: dev.isHeadless(),
                    removable: dev.isRemovable(),
                });
            }
            if let Some(best) = select_preferred_metal_device_index(&candidates) {
                return Some(all.objectAtIndex(best));
            }
        }
        MTLCreateSystemDefaultDevice()
    }

    fn inspect_metal_device(
        device: &ProtocolObject<dyn MTLDevice>,
    ) -> (String, String, bool, bool, bool, u64, u32, u64) {
        let raw_name = device.name().to_string();
        let adapter_name = if raw_name.is_empty() {
            String::from("Metal GPU")
        } else {
            raw_name
        };
        let low_power = device.isLowPower();
        let unified =
            device.respondsToSelector(sel!(hasUnifiedMemory)) && device.hasUnifiedMemory();
        let supports_family = device.respondsToSelector(sel!(supportsFamily:));
        let family_label = if supports_family {
            const FAMILIES: &[(MTLGPUFamily, &str)] = &[
                (MTLGPUFamily::Apple9, "Apple9"),
                (MTLGPUFamily::Apple8, "Apple8"),
                (MTLGPUFamily::Apple7, "Apple7"),
                (MTLGPUFamily::Apple6, "Apple6"),
                (MTLGPUFamily::Apple5, "Apple5"),
                (MTLGPUFamily::Mac2, "Mac2"),
            ];
            FAMILIES
                .iter()
                .find(|&&(fam, _)| device.supportsFamily(fam))
                .map_or("Metal", |&(_, label)| label)
        } else {
            "Metal"
        };
        let apple_gpu = if supports_family {
            family_label.starts_with("Apple")
        } else {
            cfg!(target_arch = "aarch64")
        };
        let base_driver_version = if family_label == "Metal" {
            String::from("Metal")
        } else if unified {
            format!("Metal {family_label} (Unified)")
        } else if low_power {
            format!("Metal {family_label} (Integrated)")
        } else {
            format!("Metal {family_label} (Discrete)")
        };
        let os_version = read_sysctl_str(c"kern.osversion");
        let driver_version =
            format_metal_driver_version(&base_driver_version, os_version.as_deref());
        let vram = device.recommendedMaxWorkingSetSize().max(256 << 20);
        let stable_device_id =
            stable_metal_device_id(&adapter_name, family_label, low_power, unified);
        let cache_key = metal_pipeline_cache_key(
            &adapter_name,
            family_label,
            low_power,
            unified,
            os_version.as_deref(),
        );
        (
            adapter_name,
            driver_version,
            low_power,
            unified,
            apple_gpu,
            vram,
            stable_device_id,
            cache_key,
        )
    }

    fn read_sysctl_str(name: &core::ffi::CStr) -> Option<String> {
        unsafe extern "C" {
            fn sysctlbyname(
                name: *const core::ffi::c_char,
                oldp: *mut core::ffi::c_void,
                oldlenp: *mut usize,
                newp: *const core::ffi::c_void,
                newlen: usize,
            ) -> core::ffi::c_int;
        }
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        // SAFETY: `name` is a NUL-terminated C string, `buf` is a writable 64-byte buffer,
        // `newp` is null with `newlen == 0` (read-only query), and `sysctlbyname` is a
        // standard `libSystem` C function on macOS.
        let rc = unsafe {
            sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                core::ptr::null(),
                0,
            )
        };
        if rc != 0 || len == 0 {
            return None;
        }
        let slice = &buf[..len.min(buf.len())];
        let nul_pos = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        core::str::from_utf8(&slice[..nul_pos])
            .ok()
            .map(str::to_owned)
    }

    fn macos_major_version() -> Option<u32> {
        if let Some(prod) = read_sysctl_str(c"kern.osproductversion")
            && let Some(major) = parse_macos_product_major(&prod)
        {
            return Some(major);
        }
        read_sysctl_str(c"kern.osrelease")
            .as_deref()
            .and_then(parse_darwin_release_macos_major)
    }

    fn macos_gpu_supported() -> bool {
        macos_major_version().is_some_and(macos_supports_metal_gpu)
    }

    pub(super) fn probe_metal_driver_fingerprint() -> AdapterProbeInfo {
        if !macos_gpu_supported() {
            return AdapterProbeInfo::no_hardware("metal");
        }
        autoreleasepool(|_| {
            let Some(device) = select_metal_device() else {
                return AdapterProbeInfo::no_hardware("metal");
            };
            let (adapter_name, driver_version, _, _, _, _, stable_device_id, _) =
                inspect_metal_device(&device);
            let probe_driver_version =
                format_metal_probe_driver_version(&driver_version, &adapter_name);
            AdapterProbeInfo {
                backend: "metal",
                has_hw_adapter: true,
                fingerprint: DriverFingerprint {
                    backend: String::from("metal"),
                    vendor_id: 0x106B,
                    device_id: stable_device_id,
                    driver_version: probe_driver_version,
                },
            }
        })
    }

    impl SharedMetal {
        fn acquire() -> Result<Arc<Self>, FfiError> {
            if !macos_gpu_supported() {
                return Err(FfiError::NoHardwareAdapter(FallbackReason::NoAdaptersFound));
            }
            autoreleasepool(|_| {
                let device = select_metal_device()
                    .ok_or(FfiError::NoHardwareAdapter(FallbackReason::NoAdaptersFound))?;
                let registry_id = device.registryID();
                SHARED_METAL.acquire_if(
                    registry_id,
                    |existing| existing.matches_cache_dir(),
                    || Self::from_device(device, registry_id),
                )
            })
        }

        fn from_device(
            device: Retained<ProtocolObject<dyn MTLDevice>>,
            registry_id: u64,
        ) -> Result<Self, FfiError> {
            let (
                adapter_name,
                driver_version,
                low_power,
                unified,
                apple_gpu,
                vram,
                stable_device_id,
                cache_key,
            ) = inspect_metal_device(&device);
            let max_texture_dim_2d = metal_device_max_texture_dim_2d(&device);
            let queue = device
                .newCommandQueue()
                .ok_or(FfiError::Backend("Metal newCommandQueue failed"))?;
            let sd = MTLSamplerDescriptor::new();
            sd.setMinFilter(MTLSamplerMinMagFilter::Linear);
            sd.setMagFilter(MTLSamplerMinMagFilter::Linear);
            sd.setSAddressMode(MTLSamplerAddressMode::ClampToEdge);
            sd.setTAddressMode(MTLSamplerAddressMode::ClampToEdge);
            let sampler = device
                .newSamplerStateWithDescriptor(&sd)
                .ok_or(FfiError::Backend("Metal sampler creation failed"))?;
            let cache_path = pipeline_cache_path(cache_key, builtin_shader_fingerprint());
            let (binary_archive, pipeline_cache_loaded_bytes) =
                open_binary_archive(&device, cache_path.as_deref());
            Ok(Self {
                registry_id,
                archive_io_lock: Mutex::new(()),
                core_warm: morf_hal_core::CoreWarm::new(),
                pipelines: Mutex::new(SharedMetalPipelines {
                    store: SharedPipelineStore::new(),
                    binary_archive: binary_archive.map(SendArchive),
                    pipeline_cache_tracker: CacheSaveTracker::new(),
                }),
                pipeline_cache_path: cache_path,
                pipeline_cache_loaded_bytes,
                sampler,
                queue,
                device,
                adapter_name,
                driver_version,
                low_power,
                unified,
                apple_gpu,
                vram,
                stable_device_id,
                cache_key,
                max_texture_dim_2d,
            })
        }

        fn matches_cache_dir(&self) -> bool {
            pipeline_cache_path(self.cache_key, builtin_shader_fingerprint())
                == self.pipeline_cache_path
        }

        fn adapter_info(&self) -> AdapterInfo {
            let dev_type = if self.unified || self.low_power {
                DeviceType::IntegratedGpu
            } else {
                DeviceType::DiscreteGpu
            };
            AdapterInfo {
                name: self.adapter_name.clone(),
                driver_name: self.driver_version.clone(),
                device_type: dev_type,
                vendor_id: 0x106B,
                device_id: self.stable_device_id,
                vram_bytes: self.vram,
            }
        }

        fn compiled_pipeline_count(&self) -> usize {
            self.pipelines
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .store
                .compiled_pipeline_count()
        }

        fn ensure_quad_lib_locked(
            &self,
            st: &mut SharedMetalPipelines,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<(MtlLib, MtlFn), FfiError> {
            if let Some((lib, vs)) = st.store.quad_lib.as_ref() {
                return Ok((lib.clone(), vs.clone()));
            }
            let lib = with_hal_stage(stage_hook, HalWatchdogStage::ShaderCompile, || {
                compile_lib(&self.device, QUAD_MSL_SRC)
            })?;
            let vs = lib_fn_spec(&lib, "vs_main", &[])?;
            st.store.quad_lib = Some((lib.clone(), vs.clone()));
            Ok((lib, vs))
        }

        fn ensure_post_lib_locked(
            &self,
            st: &mut SharedMetalPipelines,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<(MtlLib, MtlFn, MtlFn), FfiError> {
            if let Some((lib, vs, fs)) = st.store.post_lib.as_ref() {
                return Ok((lib.clone(), vs.clone(), fs.clone()));
            }
            let lib = with_hal_stage(stage_hook, HalWatchdogStage::ShaderCompile, || {
                compile_lib(&self.device, POST_MSL_SRC)
            })?;
            let vs = lib_fn_spec(&lib, "post_vs", &[])?;
            let fs = lib_fn_spec(&lib, "post_fs", &[])?;
            st.store.post_lib = Some((lib.clone(), vs.clone(), fs.clone()));
            Ok((lib, vs, fs))
        }

        fn ensure_stroke_lib_locked(
            &self,
            st: &mut SharedMetalPipelines,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<(MtlLib, MtlFn), FfiError> {
            if let Some((lib, vs)) = st.store.stroke_lib.as_ref() {
                return Ok((lib.clone(), vs.clone()));
            }
            let lib = with_hal_stage(stage_hook, HalWatchdogStage::ShaderCompile, || {
                compile_lib(&self.device, STROKE_MSL_SRC)
            })?;
            let vs = lib_fn_spec(&lib, "stroke_vs", &[])?;
            st.store.stroke_lib = Some((lib.clone(), vs.clone()));
            Ok((lib, vs))
        }

        fn build_pso_att_locked(
            &self,
            st: &mut SharedMetalPipelines,
            stage_hook: Option<&dyn HalStageHook>,
            vs: &ProtocolObject<dyn MTLFunction>,
            fs: &ProtocolObject<dyn MTLFunction>,
            fmt: MTLPixelFormat,
            att: MetalBlendAtt,
        ) -> Result<MtlPso, FfiError> {
            let mut raw_archive = st.binary_archive.take().map(|a| a.0);
            let res = with_hal_stage(stage_hook, HalWatchdogStage::PsoCreate, || {
                make_pso_att(
                    &self.device,
                    &mut raw_archive,
                    self.pipeline_cache_path.as_deref(),
                    &mut st.pipeline_cache_tracker,
                    vs,
                    fs,
                    fmt,
                    att,
                )
            });
            st.binary_archive = raw_archive.map(SendArchive);
            res
        }

        fn build_pso_locked(
            &self,
            st: &mut SharedMetalPipelines,
            stage_hook: Option<&dyn HalStageHook>,
            vs: &ProtocolObject<dyn MTLFunction>,
            fs: &ProtocolObject<dyn MTLFunction>,
            fmt: MTLPixelFormat,
            blend: Option<(MTLBlendFactor, MTLBlendFactor, MTLBlendOperation)>,
        ) -> Result<MtlPso, FfiError> {
            let mut raw_archive = st.binary_archive.take().map(|a| a.0);
            let res = with_hal_stage(stage_hook, HalWatchdogStage::PsoCreate, || {
                make_pso(
                    &self.device,
                    &mut raw_archive,
                    self.pipeline_cache_path.as_deref(),
                    &mut st.pipeline_cache_tracker,
                    vs,
                    fs,
                    fmt,
                    blend,
                )
            });
            st.binary_archive = raw_archive.map(SendArchive);
            res
        }

        fn quad_pipe(
            &self,
            fmt: MTLPixelFormat,
            spec: u32,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<MtlPso, FfiError> {
            let key = QuadPipeKey {
                pixel_format: fmt.0 as u64,
                spec,
                sample_count: 1,
            };
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = st.store.quad_pipes.get(&key) {
                return Ok(p.clone());
            }
            let (lib, vs) = self.ensure_quad_lib_locked(&mut st, stage_hook)?;
            let fs = lib_fn_spec(&lib, "fs_main", &[(spec & 1) != 0, (spec & 2) != 0])?;
            let pso = self.build_pso_locked(
                &mut st,
                stage_hook,
                &vs,
                &fs,
                fmt,
                Some((
                    MTLBlendFactor::One,
                    MTLBlendFactor::OneMinusSourceAlpha,
                    MTLBlendOperation::Add,
                )),
            )?;
            st.store.quad_pipes.insert(key, pso.clone());
            Ok(pso)
        }

        fn stroke_pipe(
            &self,
            fmt: MTLPixelFormat,
            spec: u32,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<MtlPso, FfiError> {
            let key = StrokePipeKey {
                pixel_format: fmt.0 as u64,
                spec,
                sample_count: 1,
            };
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = st.store.stroke_pipes.get(&key) {
                return Ok(p.clone());
            }
            let (lib, vs) = self.ensure_stroke_lib_locked(&mut st, stage_hook)?;
            let fs = lib_fn_spec(
                &lib,
                "stroke_fs",
                &[(spec & 1) != 0, (spec & 2) != 0, (spec & 4) != 0],
            )?;
            let pso = self.build_pso_locked(
                &mut st,
                stage_hook,
                &vs,
                &fs,
                fmt,
                Some((
                    MTLBlendFactor::One,
                    MTLBlendFactor::OneMinusSourceAlpha,
                    MTLBlendOperation::Add,
                )),
            )?;
            st.store.stroke_pipes.insert(key, pso.clone());
            Ok(pso)
        }

        fn stroke_cov_pipe(
            &self,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<MtlPso, FfiError> {
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = st.store.stroke_cov_pipe.as_ref() {
                return Ok(p.clone());
            }
            let (lib, vs) = self.ensure_stroke_lib_locked(&mut st, stage_hook)?;
            let fs = lib_fn_spec(&lib, "stroke_fs", &[false, false, false])?;
            let pso = self.build_pso_locked(
                &mut st,
                stage_hook,
                &vs,
                &fs,
                MTLPixelFormat::RGBA16Float,
                Some((
                    MTLBlendFactor::One,
                    MTLBlendFactor::One,
                    MTLBlendOperation::Max,
                )),
            )?;
            st.store.stroke_cov_pipe = Some(pso.clone());
            Ok(pso)
        }

        fn glyph_bake_pipe(
            &self,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<MtlPso, FfiError> {
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = st.store.glyph_bake_pipe.as_ref() {
                return Ok(p.clone());
            }
            let (lib, vs) = self.ensure_quad_lib_locked(&mut st, stage_hook)?;
            let fs = lib_fn_spec(&lib, "fs_main", &[false, false])?;
            let pso = self.build_pso_locked(
                &mut st,
                stage_hook,
                &vs,
                &fs,
                MTLPixelFormat::R16Float,
                None,
            )?;
            st.store.glyph_bake_pipe = Some(pso.clone());
            Ok(pso)
        }

        fn post_pipes(
            &self,
            need_additive: bool,
            need_over: bool,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<[Option<MtlPso>; 3], FfiError> {
            let need = post_pipe_needed_mask(need_additive, need_over);
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if !(0..3).all(|i| !need[i] || st.store.post_pipes[i].is_some()) {
                let (_, vs, fs) = self.ensure_post_lib_locked(&mut st, stage_hook)?;
                let blends = [
                    None,
                    Some((
                        MTLBlendFactor::One,
                        MTLBlendFactor::One,
                        MTLBlendOperation::Add,
                    )),
                    Some((
                        MTLBlendFactor::One,
                        MTLBlendFactor::OneMinusSourceAlpha,
                        MTLBlendOperation::Add,
                    )),
                ];
                for i in 0..3 {
                    if need[i] && st.store.post_pipes[i].is_none() {
                        st.store.post_pipes[i] = Some(self.build_pso_locked(
                            &mut st,
                            stage_hook,
                            &vs,
                            &fs,
                            MTLPixelFormat::RGBA16Float,
                            blends[i],
                        )?);
                    }
                }
            }
            Ok([
                st.store.post_pipes[0].clone(),
                st.store.post_pipes[1].clone(),
                st.store.post_pipes[2].clone(),
            ])
        }

        fn present_pipe(
            &self,
            fmt: MTLPixelFormat,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<MtlPso, FfiError> {
            let fmt_key = fmt.0 as u64;
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = st.store.present_pipes.get(&fmt_key) {
                return Ok(p.clone());
            }
            let (_, vs, fs) = self.ensure_post_lib_locked(&mut st, stage_hook)?;
            let pso = self.build_pso_locked(&mut st, stage_hook, &vs, &fs, fmt, None)?;
            st.store.present_pipes.insert(fmt_key, pso.clone());
            Ok(pso)
        }

        /// Builds every pipeline that built-in drawing on a window can need, then saves the
        /// archive. The pipeline lock is released between pipelines.
        fn warm_core(&self) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                const WINDOW: MTLPixelFormat = MTLPixelFormat::BGRA8Unorm_sRGB;
                // `HAS_CLIP | STROKE_GRAD` in each combination; the one that draws everything first.
                for spec in [DEFAULT_FRAME_SPEC, 4, 2, 0] {
                    let (clip, grad) = ((spec & 2) != 0, (spec & 4) != 0);
                    for (format, ldr) in [(WINDOW, true), (MTLPixelFormat::RGBA16Float, false)] {
                        self.quad_pipe(format, quad_spec_flags(ldr, clip), None)?;
                        self.stroke_pipe(format, stroke_spec_flags(ldr, clip, grad), None)?;
                    }
                }
                self.glyph_bake_pipe(None)?;
                self.stroke_cov_pipe(None)?;
                self.post_pipes(true, true, None)?;
                self.present_pipe(WINDOW, None)?;
                self.save_binary_archive(false);
                Ok(())
            })
        }

        #[allow(clippy::too_many_arguments)]
        fn blend_pipe(
            &self,
            msl: Option<&str>,
            fmt: MTLPixelFormat,
            blend: BlendMode,
            uncovered: bool,
            ldr: bool,
            has_clip: bool,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<MtlPso, FfiError> {
            let clip = has_clip && msl.is_none();
            if msl.is_none() && blend == BlendMode::SrcOver && !uncovered {
                return self.quad_pipe(fmt, quad_spec_flags(ldr, clip), stage_hook);
            }
            let shader_hash = msl.map(ShaderContentHash::of_source);
            let key = BlendedPipeCacheKey {
                shader: shader_hash,
                pixel_format: fmt.0 as u64,
                blend,
                uncovered,
                clip,
                sample_count: 1,
            };
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pipe) = st.store.blended_pipes.get(&key) {
                return Ok(pipe.clone());
            }
            let (qlib, qvs) = self.ensure_quad_lib_locked(&mut st, stage_hook)?;
            let fs = match (msl, shader_hash) {
                (Some(src), Some(hash)) => st.store.get_or_insert_custom_fill_lib(hash, || {
                    let lib = with_hal_stage(stage_hook, HalWatchdogStage::ShaderCompile, || {
                        compile_lib(&self.device, src)
                    })
                    .map_err(|_| FfiError::Backend("custom MSL shader rejected by Metal"))?;
                    let func = lib_fn_spec(&lib, "fs_main", &[])?;
                    Ok((lib, func))
                })?,
                _ => lib_fn_spec(&qlib, "fs_main", &[ldr, clip])?,
            };
            let pso = self
                .build_pso_att_locked(
                    &mut st,
                    stage_hook,
                    &qvs,
                    &fs,
                    fmt,
                    metal_blend_att(blend, uncovered),
                )
                .map_err(|_| FfiError::Backend("custom Metal blend pipeline failed"))?;
            st.store.blended_pipes.insert(key, pso.clone());
            Ok(pso)
        }

        fn effect_pipes(
            &self,
            shaders: &[GpuShader<'_>],
            stage_hook: Option<&dyn HalStageHook>,
            out: &mut Vec<MtlPso>,
        ) -> Result<(), FfiError> {
            out.clear();
            if shaders.is_empty() {
                return Ok(());
            }
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            let (_, post_vs, _) = self.ensure_post_lib_locked(&mut st, stage_hook)?;
            let fmt = MTLPixelFormat::RGBA16Float;
            for sh in shaders {
                let key = EffectPipeCacheKey {
                    shader: ShaderContentHash::of_source(sh.msl),
                    pixel_format: fmt.0 as u64,
                };
                if let Some((_, pso)) = st.store.effect_pipes.get(&key) {
                    out.push(pso.clone());
                    continue;
                }
                let lib = with_hal_stage(stage_hook, HalWatchdogStage::ShaderCompile, || {
                    compile_lib(&self.device, sh.msl)
                })
                .map_err(|_| FfiError::Backend("custom MSL effect shader rejected by Metal"))?;
                let fs = lib_fn_spec(&lib, "effect_fs", &[])?;
                let pso = self
                    .build_pso_locked(&mut st, stage_hook, &post_vs, &fs, fmt, None)
                    .map_err(|_| FfiError::Backend("custom Metal effect pipeline failed"))?;
                st.store.effect_pipes.insert(key, (lib, pso.clone()));
                out.push(pso);
            }
            Ok(())
        }

        fn compute_pipe(
            &self,
            msl: &str,
            entry_point: &str,
            stage_hook: Option<&dyn HalStageHook>,
        ) -> Result<MtlComputePso, FfiError> {
            let key = ComputePipeCacheKey {
                shader: ShaderContentHash::of_source(msl),
                entry_point: entry_point.to_owned(),
            };
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, pso)) = st.store.compute_pipes.get(&key) {
                return Ok(pso.clone());
            }
            let lib = with_hal_stage(stage_hook, HalWatchdogStage::ShaderCompile, || {
                compile_lib(&self.device, msl)
            })?;
            let entry = NSString::from_str(entry_point);
            let func = lib.newFunctionWithName(&entry).ok_or(FfiError::Backend(
                "Metal compute entry point missing in MSL library",
            ))?;
            let pso = with_hal_stage(stage_hook, HalWatchdogStage::PsoCreate, || {
                self.device
                    .newComputePipelineStateWithFunction_error(&func)
                    .map_err(|err| {
                        log_ns_error("newComputePipelineStateWithFunction:error: failed", &err);
                        FfiError::Backend("Metal compute pipeline state creation failed")
                    })
            })?;
            st.store.compute_pipes.insert(key, (lib, pso.clone()));
            Ok(pso)
        }

        fn save_binary_archive(&self, force: bool) {
            if METAL_BINARY_ARCHIVE_QUARANTINED.load(Ordering::Acquire) {
                let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
                st.binary_archive = None;
                drop(st);
                if let Some(path) = self.pipeline_cache_path.as_deref() {
                    let _ = std::fs::remove_file(path);
                }
                return;
            }
            let Some(path) = self.pipeline_cache_path.as_ref() else {
                return;
            };
            // Fast-path check without contending on `archive_io_lock`.
            let needs_save = {
                let st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
                st.binary_archive.is_some()
                    && if force {
                        st.pipeline_cache_tracker
                            .pending_generation_force()
                            .is_some()
                    } else {
                        st.pipeline_cache_tracker.pending_generation().is_some()
                    }
            };
            if !needs_save {
                return;
            }
            let _io_guard = if force {
                self.archive_io_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
            } else {
                match self.archive_io_lock.try_lock() {
                    Ok(g) => g,
                    Err(std::sync::TryLockError::WouldBlock) => return,
                    Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                }
            };
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let tmp = unique_cache_tmp_path(path);
            let (generation, serialized_ok) = autoreleasepool(|_| {
                let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
                if METAL_BINARY_ARCHIVE_QUARANTINED.load(Ordering::Acquire) {
                    st.binary_archive = None;
                    return (None, false);
                }
                let pending_gen = if force {
                    st.pipeline_cache_tracker.pending_generation_force()
                } else {
                    st.pipeline_cache_tracker.pending_generation()
                };
                let (Some(generation), Some(arch)) = (pending_gen, st.binary_archive.as_ref())
                else {
                    return (None, false);
                };
                let Some(url) = file_url(&tmp) else {
                    return (Some(generation), false);
                };
                let ok = arch.0.serializeToURL_error(&url).is_ok();
                (Some(generation), ok)
            });
            let Some(generation) = generation else {
                return;
            };
            let wrote_ok = if serialized_ok {
                commit_cache_file_if_changed(&tmp, path).is_ok()
            } else {
                let _ = std::fs::remove_file(&tmp);
                false
            };
            let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            st.pipeline_cache_tracker
                .finish_attempt(generation, wrote_ok);
        }
    }

    impl Drop for SharedMetal {
        fn drop(&mut self) {
            autoreleasepool(|_| {
                self.save_binary_archive(true);
                let mut st = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
                st.store.clear();
                st.binary_archive = None;
            });
        }
    }

    static SHARED_METAL: SharedMetalRegistry<SharedMetal> = SharedMetalRegistry::new();

    /// Full native Metal device owned by `GpuPresenter` on macOS.
    /// Shares the underlying per-`MTLDevice::registryID()` `MTLDevice`, `MTLCommandQueue`,
    /// `MTLSamplerState`, `MTLBinaryArchive`, and compiled `MTLLibrary`/`MTLRenderPipelineState`/
    /// `MTLComputePipelineState` cache safely across open editor instances.
    #[derive(Debug)]
    pub struct MetalDevice {
        shared: Arc<SharedMetal>,
        dummy_tex: MtlTex,
        dummy_tex_clear_failed: AsyncClearFlag,
        zero_tile: AsyncClearedTex<MtlTex>,
        frame_pipes: morf_hal_core::device::FramePipelines<MtlPso>,
        slots: [MetalSlot; FRAMES_IN_FLIGHT],
        fx_pools: [effects::MetalFxPool; FRAMES_IN_FLIGHT],
        active_slot: usize,
        done: u64,
        graveyard: Vec<(u64, MtlTex)>,
        retired_buffers: Vec<(u64, MtlBuf)>,
        pending_record_grows: Vec<(MtlBuf, MtlBuf, usize)>,
        staging: MetalStagingPool<MtlBuf>,
        records_buf: Option<MtlBuf>,
        records_capacity: usize,
        records_used: usize,
        atlases: Vec<(MtlTex, AtlasTextureDesc)>,
        glyph_atlas: Option<MtlTex>,
        glyph_atlas_invalidated: bool,
        compute: compute::MetalComputeState,
        #[cfg(feature = "scene3d")]
        scene3d: scene3d::MetalScene3dState,
        target: Option<([u32; 2], MTLPixelFormat, MtlTex)>,
        target_cap: [u32; 2],
        grown_from: Option<([u32; 2], MtlTex)>,
        fresh_target: bool,
        skipped_covered_draw: CoveredSkipLatch,
        blur: ([u32; 2], Option<MtlTex>),
        post: MetalPost,
        surface: Option<MetalSurface>,
        config: Option<PresentConfig>,
        ages: PresentAges,
        opaque: bool,
        last_clear_color: [f32; 4],
        hdr_until: u64,
        frames: u64,
        direct: bool,
        last_gpu_frame: u64,
        last_gpu_ns: Option<u64>,
        device_lost: bool,
        tier_label: &'static str,
        async_cb_error: Arc<AsyncCbErrorState>,
        aux_device_lost: Arc<AtomicBool>,
        in_flight_drawables: Arc<AtomicUsize>,
        completed_present_frames: Arc<AtomicU64>,
        completed_shared: Arc<MetalCompletedShared>,
        stage_hook: DebugStageHook,
        last_error_meta: Option<(&'static str, Option<u64>)>,
    }

    impl MetalDevice {
        pub fn new(filter: &AdapterFilter) -> Result<Self, FfiError> {
            if !macos_gpu_supported() {
                return Err(FfiError::NoHardwareAdapter(FallbackReason::NoAdaptersFound));
            }
            autoreleasepool(|_| Self::init_inner(filter))
        }

        fn init_inner(filter: &AdapterFilter) -> Result<Self, FfiError> {
            let shared = SharedMetal::acquire()?;
            let info = shared.adapter_info();
            if let HardwareSelection::FallbackToCpu { reason, .. } = filter.select_hardware(&[info])
            {
                return Err(FfiError::NoHardwareAdapter(reason));
            }
            let device = &*shared.device;
            let queue = &*shared.queue;
            // Construct async completion error state BEFORE submitting the initial dummy-texture
            // clear so any submission or completion error propagates cleanly and `dummy_tex` is
            // never cached on failure.
            let async_cb_error = Arc::new(AsyncCbErrorState::new());
            let aux_device_lost = Arc::new(AtomicBool::new(false));
            let in_flight_drawables = Arc::new(AtomicUsize::new(0));
            let completed_present_frames = Arc::new(AtomicU64::new(0));
            let completed_shared = Arc::new(MetalCompletedShared {
                state: Arc::clone(&async_cb_error),
                aux_device_lost: Arc::clone(&aux_device_lost),
                in_flight_drawables: Arc::clone(&in_flight_drawables),
                completed_present_frames: Arc::clone(&completed_present_frames),
                wake: None,
            });
            let dummy_tex = make_tex(device, 1, 1, MTLPixelFormat::RGBA16Float, true)?;
            let dummy_tex_clear_failed = AsyncClearFlag::new();
            let mut clear_lost = false;
            if let Err(e) = clear_tex_async(
                queue,
                &dummy_tex,
                &completed_shared,
                &dummy_tex_clear_failed.clone_arc(),
                &mut clear_lost,
            ) {
                if clear_lost {
                    SHARED_METAL.invalidate(&shared.registry_id, &shared);
                }
                return Err(e);
            }
            let tier_label = metal_tier_label(shared.unified, shared.low_power, shared.apple_gpu);
            let compute = compute::MetalComputeState::new(device);
            #[cfg(feature = "scene3d")]
            let scene3d = scene3d::MetalScene3dState::new(device)?;
            // Zero eager MTLLibrary / PSO compilation during device creation (lazy on first frame).
            Ok(Self {
                shared,
                dummy_tex,
                dummy_tex_clear_failed,
                zero_tile: AsyncClearedTex::default(),
                frame_pipes: Default::default(),
                slots: core::array::from_fn(|_| MetalSlot::default()),
                fx_pools: core::array::from_fn(|_| effects::MetalFxPool::default()),
                active_slot: 0,
                done: 0,
                graveyard: Vec::new(),
                retired_buffers: Vec::new(),
                pending_record_grows: Vec::new(),
                staging: MetalStagingPool::new(),
                records_buf: None,
                records_capacity: 0,
                records_used: 0,
                atlases: Vec::new(),
                glyph_atlas: None,
                glyph_atlas_invalidated: false,
                compute,
                #[cfg(feature = "scene3d")]
                scene3d,
                target: None,
                target_cap: [0; 2],
                grown_from: None,
                fresh_target: true,
                skipped_covered_draw: CoveredSkipLatch::new(),
                blur: ([0; 2], None),
                post: MetalPost::default(),
                surface: None,
                config: None,
                ages: PresentAges::default(),
                opaque: false,
                last_clear_color: [0.0, 0.0, 0.0, 1.0],
                hdr_until: 0,
                frames: 0,
                direct: false,
                last_gpu_frame: 0,
                last_gpu_ns: None,
                device_lost: false,
                tier_label,
                async_cb_error,
                aux_device_lost,
                in_flight_drawables,
                completed_present_frames,
                completed_shared,
                stage_hook: DebugStageHook::default(),
                last_error_meta: None,
            })
        }

        #[must_use]
        pub const fn tier_label(&self) -> &'static str {
            self.tier_label
        }
        #[must_use]
        pub fn adapter_name(&self) -> &str {
            &self.shared.adapter_name
        }
        #[must_use]
        pub fn adapter_driver_version(&self) -> &str {
            &self.shared.driver_version
        }
        #[must_use]
        pub fn adapter_memory_mb(&self) -> (u64, u64) {
            let mb = self.shared.vram / (1024 * 1024);
            if self.shared.unified {
                (0, mb)
            } else {
                (mb, 0)
            }
        }
        #[must_use]
        pub fn local_budget_remaining(&self) -> Option<u64> {
            let device = &self.shared.device;
            let limit = device.recommendedMaxWorkingSetSize();
            (limit > 0).then(|| limit.saturating_sub(device.currentAllocatedSize() as u64))
        }
        #[must_use]
        pub fn adapter_pci_ids(&self) -> (u32, u32) {
            (0x106B, self.shared.stable_device_id)
        }

        /// Evicts transient render pools and bloom/blur scratch textures under memory pressure.
        pub fn shrink_caches_for_oom(&mut self) {
            let _ = self.finish();
            for pool in &mut self.fx_pools {
                *pool = effects::MetalFxPool::default();
            }
            self.post.bloom = [None, None, None];
            self.post.output = None;
            self.post.extent = [0; 2];
            self.post.cap = [0; 2];
            self.post.presented = false;
            self.blur = ([0; 2], None);
            self.grown_from = None;
            self.ages.invalidate();
        }

        /// Immediately drops all idle cached FX targets across every frame slot without waiting
        /// for the frame-based idle timeout.
        pub fn trim_fx_pools(&mut self) {
            if self.fx_pools.iter().all(|p| p.targets.is_empty()) {
                return;
            }
            for pool in &mut self.fx_pools {
                pool.trim_idle();
            }
        }

        /// Resident RGBA16F bytes currently held across all per-slot FX target pools.
        #[must_use]
        pub fn fx_pool_resident_bytes(&self) -> u64 {
            self.fx_pools.iter().fold(0u64, |acc, p| {
                acc.saturating_add(p.targets.resident_bytes())
            })
        }

        /// Marks swapchain drawable tracking stale so the next frame redraws fully.
        pub fn invalidate_swapchain(&mut self) {
            if let Some(surface) = self.surface.as_mut() {
                surface.tracker.reset();
                if let Some(pf) = surface.drawable_prefetch.as_ref() {
                    pf.invalidate();
                }
            }
            self.ages.invalidate();
        }
        #[must_use]
        pub fn swapchain_mode_name(&self) -> &'static str {
            match self.surface.as_ref() {
                Some(s) if s.last_present_mode == MetalPresentMode::Transaction => {
                    "CAMetalLayer/Transaction"
                }
                Some(_) => "CAMetalLayer/Async",
                None => "Metal/Offscreen",
            }
        }
        #[must_use]
        pub const fn compute_capability(&self) -> ComputeCapability {
            self.compute.capability()
        }
        #[must_use]
        pub const fn supports_compute(&self) -> bool {
            self.compute.capability().supported
        }
        #[must_use]
        pub fn has_pending_compute(&self) -> bool {
            !self.compute.pending.is_empty()
        }
        #[must_use]
        pub const fn last_gpu_ns(&self) -> Option<u64> {
            self.last_gpu_ns
        }
        #[must_use]
        pub const fn direct(&self) -> bool {
            self.direct
        }
        #[must_use]
        pub const fn is_device_lost(&self) -> bool {
            self.device_lost
        }
        #[must_use]
        pub fn pipeline_cache_loaded_bytes(&self) -> usize {
            self.shared.pipeline_cache_loaded_bytes
        }
        #[must_use]
        pub fn in_flight_slots(&self) -> usize {
            self.slots.iter().filter(|s| s.cb.is_some()).count()
        }
        #[must_use]
        pub fn atlas_staging_slice(&self, slot: usize) -> (usize, usize) {
            self.staging.atlas_staging_slice(slot)
        }
        #[must_use]
        pub const fn atlas_slot_bytes(&self) -> usize {
            self.staging.atlas_slot_bytes()
        }
        #[must_use]
        pub fn compiled_pipeline_count(&self) -> usize {
            self.shared.compiled_pipeline_count()
        }
        pub fn set_present_config(&mut self, config: Option<PresentConfig>) {
            if self.config != config {
                self.ages.invalidate();
                self.config = config;
            }
        }
        #[must_use]
        pub const fn keeps_target(&self, _viewport: [u32; 2]) -> bool {
            self.skipped_covered_draw
                .keeps_target(self.target.is_some())
        }

        fn ldr_format(&self) -> Option<MTLPixelFormat> {
            Some(
                self.surface
                    .as_ref()
                    .map_or(MTLPixelFormat::RGBA8Unorm_sRGB, |s| s.format),
            )
        }
        fn target_state(&self) -> morf_hal_core::frame::TargetState<MTLPixelFormat> {
            morf_hal_core::frame::TargetState {
                current: self.target.as_ref().map(|t| t.1),
                direct: self.ldr_format(),
                hdr: MTLPixelFormat::RGBA16Float,
                config: self
                    .config
                    .or_else(|| self.surface.is_some().then(PresentConfig::default)),
                opaque: self.opaque,
                frames: self.frames,
                hdr_until: self.hdr_until,
            }
        }
        #[must_use]
        pub fn switches_target(
            &self,
            hdr_peak: f32,
            effects: bool,
            damage: Option<[u32; 4]>,
        ) -> bool {
            self.skipped_covered_draw
                .requires_full_frame(damage.is_some())
                || self.target_state().switches(hdr_peak, effects, damage)
        }
        fn retire(&mut self, tex: Retained<ProtocolObject<dyn MTLTexture>>) {
            if self.frames > self.done {
                self.graveyard.push((self.frames, tex));
            }
        }
        fn retire_buf(&mut self, buf: MtlBuf) {
            if self.frames > self.done {
                self.retired_buffers.push((self.frames, buf));
            }
        }
        fn drain_graveyard(&mut self) {
            while let Some(i) = self
                .graveyard
                .iter()
                .position(|(last, _)| *last <= self.done)
            {
                let _ = self.graveyard.swap_remove(i);
            }
            while let Some(i) = self
                .retired_buffers
                .iter()
                .position(|(last, _)| *last <= self.done)
            {
                let _ = self.retired_buffers.swap_remove(i);
            }
            self.staging.drain_retired(self.done);
        }

        fn slot_status(&self, k: usize) -> super::MetalSlotStatus {
            match self.slots[k].cb.as_ref() {
                None => super::MetalSlotStatus::Empty,
                Some(cb)
                    if matches!(
                        cb.status(),
                        MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error
                    ) =>
                {
                    super::MetalSlotStatus::Finished
                }
                Some(_) => super::MetalSlotStatus::InFlight,
            }
        }

        /// Non-blocking preflight check: returns `true` iff `slot`'s previous GPU command buffer
        /// is still executing on a live window surface and recycling it would stall the main thread.
        pub fn ring_slot_is_busy(&self, slot: usize) -> bool {
            if self.surface.is_none() {
                return false;
            }
            super::classify_metal_slot_preflight(self.slot_status(slot % FRAMES_IN_FLIGHT), true)
                == super::MetalSlotPreflight::DeferBusy
        }

        fn invalidate_glyph_atlas_and_target(&mut self) {
            self.glyph_atlas = None;
            self.glyph_atlas_invalidated = true;
            self.zero_tile.clear();
            self.ages.invalidate();
            self.fresh_target = true;
        }

        pub fn take_glyph_atlas_invalidated(&mut self) -> bool {
            core::mem::take(&mut self.glyph_atlas_invalidated)
        }

        fn check_async_cb_error(&mut self) -> Result<(), FfiError> {
            let aux_lost = self.aux_device_lost.swap(false, Ordering::AcqRel);
            if aux_lost {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
            }
            let Some(async_err) = self.async_cb_error.take() else {
                if aux_lost {
                    return Err(FfiError::Metal {
                        call: "auxiliary clear device lost",
                        code: MTL_CB_ERROR_DEVICE_REMOVED,
                    });
                }
                return Ok(());
            };
            // R2-01: Retire matching render slot ONLY when this error belongs to a render frame
            // submission; auxiliary clear failures have `render_frame_no() == None` and never
            // retire unrelated render slots or advance `self.done`.
            if async_err.render_frame_no().is_some() {
                for slot in &mut self.slots {
                    if retire_matching_render_slot(&async_err, slot.frame) {
                        slot.cb = None;
                        self.done = self.done.max(slot.frame);
                    }
                }
            }
            self.drain_graveyard();
            self.invalidate_glyph_atlas_and_target();
            if self.last_error_meta.is_none() {
                self.last_error_meta = Some((async_err.domain, async_err.render_frame_no()));
            }
            eprintln!(
                "[morf-hal-metal] async command buffer failure (frame={:?} status={} domain={} code={})",
                async_err.render_frame_no(),
                async_err.status,
                async_err.domain,
                async_err.error_code
            );
            let ffi_err = FfiError::Metal {
                call: "command buffer async completion failed",
                code: async_err.error_code,
            };
            if ffi_err.classify() == GpuErrorClass::DeviceLost {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
            }
            Err(ffi_err)
        }

        /// J12: Re-allocates and re-clears `dummy_tex` if its prior async clear command buffer
        /// failed on the GPU so uninitialized texture contents are never bound.
        fn ensure_valid_dummy_tex(&mut self) -> Result<(), FfiError> {
            if !self.dummy_tex_clear_failed.is_failed() {
                return Ok(());
            }
            let fresh = make_tex(&self.shared.device, 1, 1, MTLPixelFormat::RGBA16Float, true)?;
            let fresh_flag = AsyncClearFlag::new();
            self.clear_tex_async_checked(&fresh, &fresh_flag.clone_arc())?;
            let old = core::mem::replace(&mut self.dummy_tex, fresh);
            self.retire(old);
            self.dummy_tex_clear_failed = fresh_flag;
            Ok(())
        }

        fn rebuild_completed_shared(&mut self, wake: Option<HalAsyncErrorWake>) {
            self.completed_shared = Arc::new(MetalCompletedShared {
                state: Arc::clone(&self.async_cb_error),
                aux_device_lost: Arc::clone(&self.aux_device_lost),
                in_flight_drawables: Arc::clone(&self.in_flight_drawables),
                completed_present_frames: Arc::clone(&self.completed_present_frames),
                wake,
            });
        }

        pub fn set_async_error_wake(&mut self, wake: Option<HalAsyncErrorWake>) {
            self.rebuild_completed_shared(wake);
        }

        #[must_use]
        pub fn has_pending_async_error(&self) -> bool {
            self.async_cb_error.has_error()
        }

        #[must_use]
        pub fn confirmed_present_frames(&self) -> Option<u64> {
            self.surface
                .as_ref()
                .map(|_| self.completed_present_frames.load(Ordering::Acquire))
        }

        pub fn set_stage_hook(&mut self, hook: Option<Arc<dyn HalStageHook>>) {
            self.stage_hook = DebugStageHook(hook);
        }

        #[must_use]
        pub fn take_last_error_domain_and_frame(&mut self) -> Option<(&'static str, Option<u64>)> {
            self.last_error_meta.take()
        }

        /// Notifies the Metal surface of an explicit visibility transition (e.g. editor hide),
        /// immediately releasing any prefetched drawable without waiting for another render frame.
        pub fn set_visible(&self, visible: bool) {
            if let Some(surf) = self.surface.as_ref()
                && let Some(pf) = surf.drawable_prefetch.as_ref()
            {
                pf.on_visibility_changed(visible);
            }
        }

        fn clear_tex_async_checked(
            &mut self,
            tex: &ProtocolObject<dyn MTLTexture>,
            failed_flag: &Arc<AtomicBool>,
        ) -> Result<(), FfiError> {
            let mut lost = false;
            let res = clear_tex_async(
                &self.shared.queue,
                tex,
                &self.completed_shared,
                failed_flag,
                &mut lost,
            );
            if lost {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
            }
            res
        }

        #[must_use]
        pub fn surface_visibility_snapshot(&self) -> Option<SurfaceVisibilitySnapshot> {
            let surf = self.surface.as_ref()?;
            autoreleasepool(|_| {
                // SAFETY: `surf.ns_view` was attached as a live `NSView` and stays valid until `detach_surface`.
                let view = unsafe { surf.ns_view.as_ref() };
                let (
                    view_hidden,
                    has_window,
                    raw_occlusion_bits,
                    is_out_of_process,
                    view_w,
                    view_h,
                ) = query_view_visibility(view);
                let hidden = metal_surface_is_hidden_or_placeholder(
                    view_hidden,
                    has_window,
                    raw_occlusion_bits,
                    is_out_of_process,
                    view_w,
                    view_h,
                    &surf.has_been_visible,
                );
                if hidden && let Some(pf) = surf.drawable_prefetch.as_ref() {
                    // Release any parked prefetched drawable immediately on occlusion even while
                    // idle so a hidden editor never holds a CAMetalLayer pool slot hostage.
                    pf.on_visibility_changed(false);
                }
                let occlusion_bits = effective_metal_occlusion_bits(
                    has_window,
                    raw_occlusion_bits,
                    is_out_of_process,
                    surf.has_been_visible.load(Ordering::Acquire),
                );
                let layer_bounds = surf.layer.bounds();
                let drawable_size = surf.layer.drawableSize();
                Some(SurfaceVisibilitySnapshot {
                    view_hidden,
                    has_window,
                    occlusion_bits,
                    view_w,
                    view_h,
                    layer_w: f64_dim_to_u32(layer_bounds.size.width),
                    layer_h: f64_dim_to_u32(layer_bounds.size.height),
                    drawable_w: f64_dim_to_u32(drawable_size.width),
                    drawable_h: f64_dim_to_u32(drawable_size.height),
                })
            })
        }

        fn wait_slot(&mut self, k: usize) -> Result<(), FfiError> {
            let async_err = self.check_async_cb_error().err();
            let slot = core::mem::take(&mut self.slots[k]);
            let Some(cb) = slot.cb else {
                return match async_err {
                    Some(err) => Err(err),
                    None => Ok(()),
                };
            };
            let mut status = cb.status();
            if status != MTLCommandBufferStatus::Completed
                && status != MTLCommandBufferStatus::Error
            {
                let hook = self.stage_hook.0.clone();
                with_hal_stage(hook.as_deref(), HalWatchdogStage::WaitCompleted, || {
                    cb.waitUntilCompleted();
                });
                status = cb.status();
            }
            if cb.respondsToSelector(sel!(GPUStartTime)) && cb.respondsToSelector(sel!(GPUEndTime))
            {
                let t0 = cb.GPUStartTime();
                let t1 = cb.GPUEndTime();
                if t1 > t0 && slot.frame > self.last_gpu_frame {
                    self.last_gpu_ns = Some(((t1 - t0) * 1e9) as u64);
                    self.last_gpu_frame = slot.frame;
                }
            }
            let mut observed_error = false;
            let cb_err = if status == MTLCommandBufferStatus::Error {
                observed_error = true;
                let claimed = slot
                    .error_claimed
                    .as_ref()
                    .is_none_or(|claim| claim.try_claim());
                if claimed {
                    self.async_cb_error.clear_if_frame(slot.frame);
                    Some(handle_cb_error_detailed(
                        "command buffer execution failed",
                        &cb,
                    ))
                } else {
                    None
                }
            } else {
                None
            };
            drop(cb);
            self.done = self.done.max(slot.frame);
            self.drain_graveyard();
            if let Some((class, domain, err)) = cb_err {
                self.invalidate_glyph_atlas_and_target();
                if self.last_error_meta.is_none() {
                    self.last_error_meta = Some((domain, Some(slot.frame)));
                }
                if class == GpuErrorClass::DeviceLost {
                    self.device_lost = true;
                    SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
                }
                return Err(async_err.unwrap_or(err));
            }
            if let Some(err) = async_err {
                return Err(err);
            }
            if observed_error {
                // The async completion handler won the claim right after our initial check;
                // drain it now if it has already published `READY`, otherwise it will wake & deliver once.
                return self.check_async_cb_error();
            }
            Ok(())
        }

        #[cfg(feature = "scene3d")]
        fn wait_scene3d(&mut self) -> Result<(), FfiError> {
            let mut lost = false;
            let res = self.scene3d.wait_pending(&mut lost);
            if lost {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
            }
            res
        }

        pub fn finish(&mut self) -> Result<(), FfiError> {
            self.last_error_meta = None;
            let mut first_err = None;
            for k in 0..FRAMES_IN_FLIGHT {
                if let Err(e) = self.wait_slot(k)
                    && first_err.is_none()
                {
                    first_err = Some(e);
                }
            }
            #[cfg(feature = "scene3d")]
            if let Err(e) = self.wait_scene3d()
                && first_err.is_none()
            {
                first_err = Some(e);
            }
            if let Err(e) = self.check_async_cb_error()
                && first_err.is_none()
            {
                first_err = Some(e);
            }
            match first_err {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }

        fn ensure_staging(
            &mut self,
            ring_len: usize,
            atlas_slot_len: usize,
            preserve_ring_bytes: usize,
        ) -> Result<(), FfiError> {
            let max_buffer_len = self.shared.device.maxBufferLength();
            let max_atlas_slot = max_atlas_slot_bytes_for_device(max_buffer_len);
            let clamped_atlas_slot = if max_atlas_slot >= ATLAS_STAGING_BYTES {
                atlas_slot_len.min(max_atlas_slot)
            } else {
                atlas_slot_len
            };
            let device = &self.shared.device;
            self.staging.ensure(
                ring_len,
                clamped_atlas_slot,
                preserve_ring_bytes,
                self.frames,
                self.done,
                max_buffer_len,
                |total_cap| {
                    device
                        .newBufferWithLength_options(
                            total_cap,
                            MTLResourceOptions::StorageModeShared,
                        )
                        .ok_or(FfiError::Backend(
                            "Metal staging buffer allocation failed (out of memory)",
                        ))
                },
            )
        }

        fn ensure_records(&mut self, needed: usize) -> Result<(), FfiError> {
            let need = needed.max(256);
            if need <= self.records_capacity && self.records_buf.is_some() {
                return Ok(());
            }
            let cap = need.max(192 * 1024).next_power_of_two();
            let buf = self
                .shared
                .device
                .newBufferWithLength_options(cap, MTLResourceOptions::StorageModePrivate)
                .ok_or(FfiError::Backend(
                    "Metal persistent records buffer allocation failed (out of memory)",
                ))?;
            if let Some(old_buf) = self.records_buf.replace(buf.clone()) {
                if self.records_used > 0 {
                    self.pending_record_grows
                        .push((old_buf, buf, self.records_used));
                } else {
                    self.retire_buf(old_buf);
                }
            }
            self.records_capacity = cap;
            Ok(())
        }

        /// Waits for `slot`'s previous GPU frame so the CPU can safely write into `TripleRingBuffer` slot `slot`,
        /// keeping the current per-slot atlas staging capacity.
        pub fn ring_slot_mut(&mut self, len: usize, slot: usize) -> Result<&mut [u8], FfiError> {
            self.ring_slot_mut_with_atlas(len, slot, self.staging.atlas_slot_bytes())
        }

        /// Waits for `slot`'s previous GPU frame and ensures each in-flight slot's atlas staging slice
        /// holds at least `atlas_bytes` before the CPU writes SSBO data into `TripleRingBuffer` slot `slot`.
        pub fn ring_slot_mut_with_atlas(
            &mut self,
            len: usize,
            slot: usize,
            atlas_bytes: usize,
        ) -> Result<&mut [u8], FfiError> {
            self.last_error_meta = None;
            self.active_slot = slot % FRAMES_IN_FLIGHT;
            self.ring_mut_with_atlas(len, atlas_bytes)
        }

        fn lease_slot(
            &mut self,
            len: usize,
            slot: usize,
            atlas_bytes: usize,
        ) -> Result<&mut [u8], FfiError> {
            let range = morf_hal_core::device::slot_range(len, slot)?;
            self.last_error_meta = None;
            self.ensure_staging(len, atlas_bytes, 0)?;
            self.active_slot = slot;
            for k in 0..FRAMES_IN_FLIGHT {
                if k == slot || self.slots[k].reads.overlaps(&range) {
                    self.wait_slot(k)?;
                }
            }
            // SAFETY: `staging.ptr()` maps `ring_capacity >= len` writable bytes in shared storage; all overlapping readers are idle.
            Ok(unsafe {
                core::slice::from_raw_parts_mut(self.staging.ptr().add(range.start), range.len())
            })
        }

        /// Conservative staging access when the caller does not supply a `TripleRingBuffer` slot index:
        /// waits for all in-flight GPU slots so caller slot counters cannot race with `self.frames % 3`.
        pub fn ring_mut(&mut self, len: usize) -> Result<&mut [u8], FfiError> {
            self.ring_mut_with_atlas(len, self.staging.atlas_slot_bytes())
        }

        /// Like [`Self::ring_mut`], also ensuring each in-flight slot's atlas staging slice holds at least
        /// `atlas_bytes`.
        pub fn ring_mut_with_atlas(
            &mut self,
            len: usize,
            atlas_bytes: usize,
        ) -> Result<&mut [u8], FfiError> {
            self.ensure_staging(len, atlas_bytes, 0)?;
            self.finish()?;
            // SAFETY: `staging.ptr()` maps `ring_capacity >= len` writable bytes in shared storage; all GPU slots are idle.
            Ok(unsafe { core::slice::from_raw_parts_mut(self.staging.ptr(), len) })
        }

        pub fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
            validate_texture_extent_2d(desc.width, desc.height, self.shared.max_texture_dim_2d)?;
            #[cfg(feature = "scene3d")]
            if self.scene3d.owns_atlas_id(desc.id) {
                return Err(FfiError::Backend(
                    "atlas id is owned by a live scene3d target",
                ));
            }
            if desc.storage && !desc.format.supports_storage_image() {
                return Err(FfiError::AtlasFormatMismatch(desc.id));
            }
            autoreleasepool(|_| {
                let usage = if desc.storage {
                    MTLTextureUsage::ShaderRead
                        | MTLTextureUsage::ShaderWrite
                        | MTLTextureUsage::RenderTarget
                } else {
                    MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget
                };
                let tex = make_tex_with_usage(
                    &self.shared.device,
                    desc.width,
                    desc.height,
                    atlas_fmt(desc.format),
                    usage,
                )?;
                let clear_failed = AsyncClearFlag::new();
                self.clear_tex_async_checked(&tex, &clear_failed.clone_arc())?;
                if let Some((old, _)) =
                    morf_hal_core::atlas::replace_slot(&mut self.atlases, (tex, desc), |s| s.1.id)
                {
                    self.retire(old);
                }
                Ok(())
            })
        }

        pub fn register_compute_pipeline(
            &mut self,
            desc: ComputePipelineDesc,
        ) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                if self.compute.has_pipeline(desc.id) {
                    self.finish()?;
                }
                let shared = Arc::clone(&self.shared);
                let hook = self.stage_hook.0.clone();
                self.compute.register_pipeline(
                    |msl, entry| shared.compute_pipe(msl, entry, hook.as_deref()),
                    desc,
                )
            })
        }

        pub fn destroy_compute_pipeline(&mut self, id: ComputePipelineId) -> Result<(), FfiError> {
            if !self.compute.has_pipeline(id) {
                return Ok(());
            }
            self.finish()?;
            autoreleasepool(|_| {
                self.compute.destroy_pipeline(id);
            });
            Ok(())
        }

        pub fn create_compute_buffer(&mut self, desc: ComputeBufferDesc) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                if self.compute.has_buffer(desc.id) {
                    self.finish()?;
                }
                self.compute.create_buffer(&self.shared.device, desc)
            })
        }

        pub fn destroy_compute_buffer(&mut self, id: ComputeBufferId) -> Result<(), FfiError> {
            if !self.compute.has_buffer(id) {
                return Ok(());
            }
            self.finish()?;
            autoreleasepool(|_| {
                self.compute.destroy_buffer(id);
            });
            Ok(())
        }

        fn apply_compute_management(&mut self, op: ComputeOp) -> Result<(), FfiError> {
            match op {
                ComputeOp::RegisterPipeline(desc) => self.register_compute_pipeline(desc),
                ComputeOp::DestroyPipeline(id) => self.destroy_compute_pipeline(id),
                ComputeOp::CreateBuffer(desc) => self.create_compute_buffer(desc),
                ComputeOp::DestroyBuffer(id) => self.destroy_compute_buffer(id),
                ComputeOp::UploadBuffer(_) | ComputeOp::Dispatch(_) => Ok(()),
            }
        }

        pub fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
            if !self.supports_compute() {
                return Err(FfiError::Backend("Metal device lacks compute support"));
            }
            if let Some(batch) = self.compute.pending.enqueue(op)? {
                self.execute_compute_ops(batch)?;
            }
            Ok(())
        }
        pub fn clear_queued_compute(&mut self) {
            self.compute.pending.clear();
        }

        fn execute_compute_batch_sync(
            &mut self,
            ops: &[ComputeOp],
        ) -> Result<Option<u64>, FfiError> {
            if ops.is_empty() {
                return Ok(None);
            }
            self.finish()?;
            autoreleasepool(|_| {
                let Some(cb) = self.shared.queue.commandBuffer() else {
                    self.device_lost = true;
                    SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
                    return Err(FfiError::Backend("Metal commandBuffer failed"));
                };
                self.compute
                    .encode_batch(&self.shared.device, &cb, 0, &self.atlases, ops)?;
                cb.commit();
                cb.waitUntilCompleted();
                if cb.status() == MTLCommandBufferStatus::Error {
                    let (class, err) = handle_cb_error("compute command buffer failed", &cb);
                    if class == GpuErrorClass::DeviceLost {
                        self.device_lost = true;
                        SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
                    }
                    return Err(err);
                }
                let mut gpu_ns = None;
                if cb.respondsToSelector(sel!(GPUStartTime))
                    && cb.respondsToSelector(sel!(GPUEndTime))
                {
                    let t0 = cb.GPUStartTime();
                    let t1 = cb.GPUEndTime();
                    if t1 > t0 {
                        gpu_ns = Some(((t1 - t0) * 1e9) as u64);
                    }
                }
                Ok(gpu_ns)
            })
        }

        pub fn execute_compute_ops(
            &mut self,
            ops: Vec<ComputeOp>,
        ) -> Result<Option<u64>, FfiError> {
            let ops = self.compute.pending.before_management(ops);
            if ops.is_empty() {
                return Ok(None);
            }
            if !self.supports_compute() {
                return Err(FfiError::Backend("Metal device lacks compute support"));
            }
            morf_hal_core::compute::run_compute_batches(
                self,
                ops,
                morf_hal_core::compute::MAX_COMPUTE_BATCH_DISPATCHES,
                Self::apply_compute_management,
                Self::execute_compute_batch_sync,
            )
        }

        #[must_use]
        pub fn compute_buffer_bytes(&self) -> (usize, usize) {
            self.compute.buffer_bytes()
        }

        pub fn read_compute_buffer(
            &mut self,
            id: ComputeBufferId,
            offset: u64,
            size: usize,
        ) -> Result<Vec<u8>, FfiError> {
            self.finish()?;
            autoreleasepool(|_| {
                let mut lost = false;
                let res = self.compute.read_buffer(
                    &self.shared.device,
                    &self.shared.queue,
                    id,
                    offset,
                    size,
                    &mut lost,
                );
                if lost {
                    self.device_lost = true;
                    SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
                }
                res
            })
        }

        pub fn read_atlas_rgba8(&mut self, id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
            let (tex, desc) = self
                .atlases
                .iter()
                .find(|(_, d)| d.id == id)
                .map(|(t, d)| (t.clone(), *d))
                .ok_or(FfiError::UnknownAtlas(id))?;
            if desc.format != AtlasFormat::Rgba8Unorm
                || (!desc.storage && !desc.id.is_valid_scene3d_target())
            {
                return Err(FfiError::AtlasFormatMismatch(id));
            }
            self.readback_tex(&tex, [desc.width, desc.height], 4)
        }

        pub fn read_atlas_rgba16f(
            &mut self,
            id: AtlasTextureId,
        ) -> Result<Vec<[f32; 4]>, FfiError> {
            let (tex, desc) = self
                .atlases
                .iter()
                .find(|(_, d)| d.id == id)
                .map(|(t, d)| (t.clone(), *d))
                .ok_or(FfiError::UnknownAtlas(id))?;
            if desc.format != AtlasFormat::Rgba16Float
                || (!desc.storage && !desc.id.is_valid_scene3d_target())
            {
                return Err(FfiError::AtlasFormatMismatch(id));
            }
            let raw = self.readback_tex(&tex, [desc.width, desc.height], 8)?;
            Ok(raw
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| {
                    [
                        morf_hal_core::ffi::f16_to_f32(u16::from_le_bytes([c[0], c[1]])),
                        morf_hal_core::ffi::f16_to_f32(u16::from_le_bytes([c[2], c[3]])),
                        morf_hal_core::ffi::f16_to_f32(u16::from_le_bytes([c[4], c[5]])),
                        morf_hal_core::ffi::f16_to_f32(u16::from_le_bytes([c[6], c[7]])),
                    ]
                })
                .collect())
        }

        pub fn attach_surface(
            &mut self,
            surface: NativeSurface,
            width: u32,
            height: u32,
        ) -> Result<(), FfiError> {
            self.attach_surface_with_alpha(surface, width, height, false)
        }

        pub fn attach_surface_with_alpha(
            &mut self,
            surface: NativeSurface,
            width: u32,
            height: u32,
            transparent: bool,
        ) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                let NativeSurface::Metal { ns_view } = surface else {
                    return Err(FfiError::Backend("Metal requires NativeSurface::Metal"));
                };
                let view_ptr = NonNull::new(ns_view as *mut AnyObject)
                    .ok_or(FfiError::Backend("null NSView"))?;
                self.detach_surface();
                // SAFETY: caller passed a live `NSView` in `NativeSurface::Metal`.
                let view = unsafe { view_ptr.as_ref() };
                // Adopt an existing `CAMetalLayer` (provided by a layer-backed `NSView`'s
                // `makeBackingLayer`) in place instead of thrashing `setWantsLayer:NO -> setLayer:
                // -> setWantsLayer:YES`.
                // SAFETY: `-[NSView layer]` returns an optional `CALayer`.
                let existing_layer: Option<Retained<AnyObject>> = unsafe { msg_send![view, layer] };
                let (layer, adopted_existing) = match existing_layer
                    .and_then(|existing| existing.downcast::<CAMetalLayer>().ok())
                {
                    Some(metal) => (metal, true),
                    None => (CAMetalLayer::layer(), false),
                };
                let layer_addr = Retained::as_ptr(&layer) as usize;
                // J08: Never mutate an adopted `CAMetalLayer` while an abandoned worker from a
                // prior detach is still executing `nextDrawable()` on this exact layer pointer.
                let Some(_layer_guard) =
                    METAL_LAYER_QUIESCENCE.try_acquire_sync(layer_addr, SYNC_QUIESCE_WAIT)
                else {
                    return Err(FfiError::Backend(
                        "Metal layer busy with in-flight drawable fetch",
                    ));
                };
                layer.setDevice(Some(&self.shared.device));
                layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm_sRGB);
                if layer.respondsToSelector(sel!(setColorspace:))
                    && let Some(srgb) = create_srgb_colorspace()
                {
                    // SAFETY: `CAMetalLayer.setColorspace:` retains the `CGColorSpaceRef`;
                    // `srgb` releases our owning reference on drop (zero leaks).
                    unsafe {
                        let _: () = msg_send![&*layer, setColorspace: srgb.as_ptr()];
                    }
                }
                layer.setFramebufferOnly(METAL_LAYER_FRAMEBUFFER_ONLY);
                layer.setOpaque(!transparent);
                layer.setMaximumDrawableCount(FRAMES_IN_FLIGHT);
                layer.setDisplaySyncEnabled(true);
                // Keep Apple's default 1-second `allowsNextDrawableTimeout` safety net so visible
                // drawable exhaustion cannot deadlock the DAW main thread indefinitely.
                if layer.respondsToSelector(sel!(setPresentsWithTransaction:)) {
                    layer.setPresentsWithTransaction(false);
                }
                {
                    let _tx = DisableActionsTransaction::begin();
                    layer.setNeedsDisplayOnBoundsChange(true);
                    layer.setAutoresizingMask(
                        CAAutoresizingMask::LayerWidthSizable
                            | CAAutoresizingMask::LayerHeightSizable,
                    );
                    layer.setFrame(query_view_bounds(view));
                    layer.setMasksToBounds(true);
                    layer.setDrawableSize(CoreCGSize::new(f64::from(width), f64::from(height)));
                    sync_layer_scale(view, &layer);
                    // Until the next frame lands, keep the last one at 1:1 in the corner. The default
                    // gravity stretches it to the new bounds.
                    // SAFETY: a `CALayer` property set to a framework constant.
                    unsafe { layer.setContentsGravity(objc2_quartz_core::kCAGravityTopLeft) };
                    // Remove any prior CPU-fallback sublayer before presenting Metal drawables.
                    // SAFETY: `sublayers` returns an optional `NSArray<CALayer>`; we collect matching
                    // sublayers before mutating the layer hierarchy.
                    if let Some(sublayers) = unsafe { layer.sublayers() } {
                        let stale: Vec<Retained<CALayer>> = sublayers
                            .iter()
                            .filter(|sub| {
                                sub.name()
                                    .is_some_and(|n| n.to_string() == "morf.cpu_fallback")
                            })
                            .collect();
                        for sub in stale {
                            sub.removeFromSuperlayer();
                        }
                    }
                    if !adopted_existing {
                        // External non-`CAMetalLayer`-backed `NSView`: install our `CAMetalLayer`.
                        // SAFETY: `view` is a live `NSView` and `layer` is a live `CAMetalLayer`.
                        unsafe {
                            let _: () = msg_send![view, setWantsLayer: false];
                            let _: () = msg_send![view, setLayer: &*layer];
                            let _: () = msg_send![view, setWantsLayer: true];
                        }
                    }
                }
                drop(_layer_guard);
                let drawable_prefetch = spawn_metal_drawable_prefetcher(layer.clone());
                self.surface = Some(MetalSurface {
                    ns_view: view_ptr,
                    layer,
                    layer_addr,
                    drawable_prefetch,
                    format: MTLPixelFormat::BGRA8Unorm_sRGB,
                    extent: [width, height],
                    transparent,
                    last_present_mode: MetalPresentMode::Async,
                    tracker: DrawableTracker::default(),
                    has_been_visible: AtomicBool::new(false),
                    presented_frames: 0,
                    consecutive_nil_drawables: 0,
                });
                self.in_flight_drawables = Arc::new(AtomicUsize::new(0));
                let wake = self.completed_shared.wake.clone();
                self.rebuild_completed_shared(wake);
                self.ages.reset(4, [width, height]);
                Ok(())
            })
        }

        pub fn set_surface_transparent(&mut self, transparent: bool) -> Result<(), FfiError> {
            if let Some(s) = self.surface.as_mut()
                && s.transparent != transparent
            {
                let Some(_layer_guard) = quiesce_surface_layer(s, SYNC_QUIESCE_WAIT) else {
                    return Err(FfiError::Backend(
                        "Metal layer busy with in-flight drawable fetch",
                    ));
                };
                s.transparent = transparent;
                s.layer.setOpaque(!transparent);
                self.ages.invalidate();
            }
            Ok(())
        }

        pub fn detach_surface(&mut self) {
            autoreleasepool(|_| {
                let _ = self.finish();
                if let Some(mut s) = self.surface.take() {
                    // Stop and hand off any parked drawable before touching the layer.
                    drop(s.drawable_prefetch.take());
                    // J08: Only mutate layer properties on detach when no abandoned worker is
                    // still mid-`nextDrawable()` on this exact `CAMetalLayer` pointer.
                    if let Some(_layer_guard) =
                        METAL_LAYER_QUIESCENCE.try_acquire_sync(s.layer_addr, SYNC_QUIESCE_WAIT)
                    {
                        if s.layer
                            .respondsToSelector(sel!(setPresentsWithTransaction:))
                        {
                            s.layer.setPresentsWithTransaction(false);
                        }
                        // Clear layer contents cleanly without tearing down `wantsLayer` on a
                        // layer-backed `NSView`; CPU fallback composites into a dedicated plain
                        // `CALayer` sublayer (`morf.cpu_fallback`) on the view's backing layer.
                        let _tx = DisableActionsTransaction::begin();
                        // SAFETY: Clearing `CALayer.contents` to `None` is always valid on the main thread.
                        unsafe { s.layer.setContents(None) };
                    }
                }
            });
        }

        fn ensure_target(
            &mut self,
            extent: [u32; 2],
            format: MTLPixelFormat,
            bloom: bool,
        ) -> Result<(), FfiError> {
            let ([cw, ch], [vw, vh]) = (self.target_cap.map(u64::from), extent.map(u64::from));
            if let Some((e, f, _)) = self.target.as_mut()
                && *f == format
                && vw <= cw
                && vh <= ch
                && 4 * vw * vh >= cw * ch
                && (!bloom || self.target_cap == extent)
            {
                *e = extent;
                return Ok(());
            }
            let cap = if bloom {
                extent
            } else {
                [
                    extent[0].div_ceil(256).max(1) * 256,
                    extent[1].div_ceil(256).max(1) * 256,
                ]
            };
            let tex = make_tex(&self.shared.device, cap[0], cap[1], format, true)?;
            match self.target.replace((extent, format, tex)) {
                Some((pe, pf, pt)) if pf == format => {
                    if let Some((_, stale)) = self.grown_from.replace((pe, pt)) {
                        self.retire(stale);
                    }
                }
                Some((_, _, pt)) => {
                    self.retire(pt);
                    if let Some((_, stale)) = self.grown_from.take() {
                        self.retire(stale);
                    }
                }
                None => {}
            }
            self.target_cap = cap;
            self.fresh_target = true;
            Ok(())
        }

        fn ensure_blur(&mut self, need: [u32; 2]) -> Result<(), FfiError> {
            let have = if self.blur.1.is_some() {
                self.blur.0
            } else {
                [0; 2]
            };
            let Some([w, h]) = grow_stroke_scratch_extent(have, need) else {
                return Ok(());
            };
            let tex = make_tex(&self.shared.device, w, h, MTLPixelFormat::RGBA16Float, true)?;
            if let Some(old) = core::mem::replace(&mut self.blur, ([w, h], Some(tex))).1 {
                self.retire(old);
            }
            Ok(())
        }

        fn ensure_glyph_atlas(
            &mut self,
        ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, FfiError> {
            if let Some(tex) = self.glyph_atlas.as_ref() {
                return Ok(tex.clone());
            }
            let side = morf_gpu::glyph::GLYPH_ATLAS_SIDE;
            let tex = make_tex(
                &self.shared.device,
                side,
                side,
                MTLPixelFormat::R16Float,
                true,
            )?;
            let clear_failed = AsyncClearFlag::new();
            self.clear_tex_async_checked(&tex, &clear_failed.clone_arc())?;
            self.glyph_atlas = Some(tex.clone());
            Ok(tex)
        }

        fn ensure_post(&mut self, extent: [u32; 2], bloom: bool) -> Result<(), FfiError> {
            let ([cw, ch], [vw, vh]) = (self.post.cap.map(u64::from), extent.map(u64::from));
            let fits = self.post.output.is_some()
                && vw <= cw
                && vh <= ch
                && 4 * vw * vh >= cw * ch
                && (!bloom || self.post.cap == extent);
            if fits && (!bloom || (self.post.extent == extent && self.post.bloom[0].is_some())) {
                if self.post.extent != extent {
                    self.post.extent = extent;
                    if self.surface.is_none() {
                        self.ages.set_extent(extent);
                    }
                }
                return Ok(());
            }
            if !fits {
                if let Some(old_out) = self.post.output.take() {
                    self.retire(old_out);
                }
                for t in core::mem::take(&mut self.post.bloom).into_iter().flatten() {
                    self.retire(t);
                }
                let cap = if bloom {
                    extent
                } else {
                    [
                        extent[0].div_ceil(256).max(1) * 256,
                        extent[1].div_ceil(256).max(1) * 256,
                    ]
                };
                self.post.output = Some(make_tex(
                    &self.shared.device,
                    cap[0],
                    cap[1],
                    MTLPixelFormat::RGBA8Unorm_sRGB,
                    true,
                )?);
                self.post.extent = extent;
                self.post.cap = cap;
                self.post.presented = false;
                if self.surface.is_none() {
                    self.ages.reset(1, extent);
                }
            } else {
                for t in core::mem::take(&mut self.post.bloom).into_iter().flatten() {
                    self.retire(t);
                }
                self.post.extent = extent;
                if self.surface.is_none() {
                    self.ages.set_extent(extent);
                }
            }
            if bloom && self.post.bloom[0].is_none() {
                for (slot, [w, h]) in self
                    .post
                    .bloom
                    .iter_mut()
                    .zip(super::bloom_pyramid_dims(extent))
                {
                    *slot = Some(make_tex(
                        &self.shared.device,
                        w,
                        h,
                        MTLPixelFormat::RGBA16Float,
                        true,
                    )?);
                }
            }
            Ok(())
        }

        fn quad_pipe(&mut self, fmt: MTLPixelFormat, spec: u32) -> Result<MtlPso, FfiError> {
            self.shared
                .quad_pipe(fmt, spec, self.stage_hook.0.as_deref())
        }

        fn stroke_pipe(&mut self, fmt: MTLPixelFormat, spec: u32) -> Result<MtlPso, FfiError> {
            self.shared
                .stroke_pipe(fmt, spec, self.stage_hook.0.as_deref())
        }

        fn stroke_cov_pipe(&mut self) -> Result<MtlPso, FfiError> {
            self.shared.stroke_cov_pipe(self.stage_hook.0.as_deref())
        }

        fn glyph_bake_pipe(&mut self) -> Result<MtlPso, FfiError> {
            self.shared.glyph_bake_pipe(self.stage_hook.0.as_deref())
        }

        fn post_pipes(
            &mut self,
            need_additive: bool,
            need_over: bool,
        ) -> Result<[Option<MtlPso>; 3], FfiError> {
            self.shared
                .post_pipes(need_additive, need_over, self.stage_hook.0.as_deref())
        }

        fn present_pipe(&mut self, fmt: MTLPixelFormat) -> Result<MtlPso, FfiError> {
            self.shared.present_pipe(fmt, self.stage_hook.0.as_deref())
        }

        #[allow(clippy::too_many_arguments)]
        fn blend_pipe(
            &mut self,
            msl: Option<&str>,
            fmt: MTLPixelFormat,
            blend: BlendMode,
            uncovered: bool,
            ldr: bool,
            has_clip: bool,
        ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, FfiError> {
            self.shared.blend_pipe(
                msl,
                fmt,
                blend,
                uncovered,
                ldr,
                has_clip,
                self.stage_hook.0.as_deref(),
            )
        }

        fn effect_pipes(
            &mut self,
            shaders: &[GpuShader<'_>],
            out: &mut Vec<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        ) -> Result<(), FfiError> {
            self.shared
                .effect_pipes(shaders, self.stage_hook.0.as_deref(), out)
        }

        /// Work that builds the built-in pipelines on the shared device, or `None` once they exist.
        #[must_use]
        pub fn core_warmer(&self) -> Option<morf_hal_core::CoreWarmer> {
            if self.shared.core_warm.is_done() {
                return None;
            }
            let shared = Arc::clone(&self.shared);
            Some(Box::new(move || {
                shared.core_warm.run(|| shared.warm_core())
            }))
        }

        /// Pre-compiles custom MSL fragment shaders into the shared persistent `MTLBinaryArchive`
        /// and flushes it to disk.
        pub fn warm_shaders(&mut self, shaders: &[(u64, &str)]) -> Result<(), FfiError> {
            autoreleasepool(|_| {
                for &(_id, msl) in shaders {
                    if msl.is_empty() {
                        continue;
                    }
                    self.blend_pipe(
                        Some(msl),
                        MTLPixelFormat::RGBA16Float,
                        BlendMode::SrcOver,
                        false,
                        false,
                        false,
                    )?;
                }
                self.save_binary_archive();
                Ok(())
            })
        }

        /// Persists the shared `MTLBinaryArchive` atomically to disk when new pipelines have been added.
        pub fn save_binary_archive(&mut self) {
            self.shared.save_binary_archive(false);
        }

        fn atlas_tex(&self, id: AtlasTextureId) -> &ProtocolObject<dyn MTLTexture> {
            self.atlases
                .iter()
                .find(|(_, d)| d.id == id)
                .map_or(&*self.dummy_tex, |(t, _)| &**t)
        }

        morf_hal_core::direct_frame_method!(execute);
        fn execute_inner(
            &mut self,
            frame: &morf_hal_core::FrameExecDesc<'_, '_>,
            scratch: &mut morf_hal_core::device::FramePipelines<MtlPso>,
        ) -> Result<DispatchStats, FfiError> {
            let morf_hal_core::FrameExecDesc {
                stream,
                ssbo,
                record_copies,
                atlas,
                clear_color,
                viewport,
                damage,
                shaders,
                fx,
                glyph_bake,
                frame_spec,
                ..
            } = *frame;
            self.last_error_meta = None;
            self.check_async_cb_error()?;
            self.ensure_valid_dummy_tex()?;
            let changed = morf_hal_core::frame::changed(damage);
            let k = self.active_slot % FRAMES_IN_FLIGHT;
            let can_defer_busy = self.surface.is_some()
                && changed
                && super::should_skip_covered_encode(
                    !atlas.is_empty(),
                    !record_copies.is_empty(),
                    glyph_bake.is_some(),
                    !self.compute.pending.is_empty(),
                );
            if super::classify_metal_slot_preflight(self.slot_status(k), can_defer_busy)
                == super::MetalSlotPreflight::DeferBusy
            {
                self.skipped_covered_draw.mark_skipped();
                return Ok(DispatchStats {
                    present_outcome: PresentOutcome::Busy,
                    ..DispatchStats::default()
                });
            }
            if self.config.is_some()
                && can_defer_busy
                && let Some(surf) = self.surface.as_ref()
            {
                // SAFETY: `surf.ns_view` was attached as a live `NSView` and stays valid until `detach_surface`.
                let view = unsafe { surf.ns_view.as_ref() };
                let (view_hidden, has_window, occlusion_bits, is_out_of_process, view_w, view_h) =
                    query_view_visibility(view);
                if metal_surface_is_hidden_or_placeholder(
                    view_hidden,
                    has_window,
                    occlusion_bits,
                    is_out_of_process,
                    view_w,
                    view_h,
                    &surf.has_been_visible,
                ) {
                    if let Some(pf) = surf.drawable_prefetch.as_ref() {
                        pf.on_visibility_changed(false);
                    }
                    self.ages.invalidate();
                    self.skipped_covered_draw.mark_skipped();
                    return Ok(DispatchStats {
                        present_outcome: PresentOutcome::Hidden,
                        ..DispatchStats::default()
                    });
                }
            }
            let (reads, max_records) = frame.upload_bounds()?;
            let max_ring = reads.end();
            let max_buffer_len = self.shared.device.maxBufferLength();
            let max_atlas_chunk_bytes =
                max_atlas_slot_bytes_for_device(max_buffer_len).max(ATLAS_STAGING_BYTES);
            let atlas_bytes = atlas_uploads_bytes(atlas).min(max_atlas_chunk_bytes);
            // Preserve SSBO/record bytes already written via `ring_mut`/`ring_slot_mut` when a direct
            // caller did not pre-size atlas staging before invoking `execute`.
            let preserve_ring = max_ring.min(self.staging.ring_capacity());
            self.ensure_staging(max_ring, atlas_bytes, preserve_ring)?;

            self.ensure_records(max_records)?;
            let config = self.target_state().config;

            if let Some(c) = clear_color {
                self.last_clear_color = c;
            }
            if self
                .skipped_covered_draw
                .requires_full_frame(damage.is_some())
            {
                return Err(FfiError::NeedsFullFrame);
            }
            let plan = self.target_state().plan(frame)?;
            self.opaque = plan.opaque;
            self.hdr_until = plan.hdr_until;
            let (has_fx, bloom, format) = (plan.has_fx, plan.bloom, plan.format);
            self.ensure_target(viewport, format, bloom)?;
            let ldr = format != MTLPixelFormat::RGBA16Float;
            self.wait_slot(k)?;
            if has_fx || !self.fx_pools[k].targets.is_empty() {
                self.fx_pools[k].reset_frame();
            }

            let stroke_req = plan.strokes;
            let (has_stroke, scratch_need) =
                (stroke_req.has_stroke, stroke_req.union_scratch_extent);
            if let Some(need) = scratch_need {
                self.ensure_blur(need)?;
            }
            // Read staged glyph bake and frame spec without consuming them yet so any fallible
            // setup step (`ensure_glyph_atlas`, PSO creation, `ensure_post`, `commandBuffer()`)
            // leaves them intact for retry/recovery instead of silently dropping pending bakes.

            let glyph_tex = if glyph_bake.is_some() {
                Some(self.ensure_glyph_atlas()?)
            } else {
                self.glyph_atlas.clone()
            };

            let has_clip = (frame_spec & 2) != 0;
            let has_stroke_grad = (frame_spec & 4) != 0;
            let first = self.quad_pipe(format, quad_spec_flags(ldr, has_clip))?;
            let stroke_direct = if has_stroke {
                Some(self.stroke_pipe(format, stroke_spec_flags(ldr, has_clip, has_stroke_grad))?)
            } else {
                None
            };
            let stroke_cov = if scratch_need.is_some() {
                Some(self.stroke_cov_pipe()?)
            } else {
                None
            };
            let glyph_bake_pipe = if glyph_bake.is_some() {
                Some(self.glyph_bake_pipe()?)
            } else {
                None
            };
            let post_pipes = if bloom || has_fx {
                self.post_pipes(bloom, has_fx)?
            } else {
                [None, None, None]
            };

            let pipelines = [first];
            morf_hal_core::prepare_blends(
                stream,
                shaders,
                &mut scratch.blends,
                |shader, blend, uncovered| {
                    let msl = shader.map(|s| s.msl);
                    self.blend_pipe(msl, format, blend, uncovered, ldr, has_clip)
                },
            )?;
            self.effect_pipes(fx.effect_shaders, &mut scratch.effects)?;
            let mut drawable: Option<Retained<ProtocolObject<dyn CAMetalDrawable>>> = None;
            let mut drawable_guard: Option<InFlightDrawableGuard> = None;
            let mut present_tex: Option<Retained<ProtocolObject<dyn MTLTexture>>> = None;
            let mut present_fmt = MTLPixelFormat::RGBA8Unorm_sRGB;
            let mut present_ext = viewport;
            let mut present_img_idx = 0usize;
            let mut present_outcome = PresentOutcome::Shown;
            let mut transaction = None;
            let mut sync_layer_guard: Option<LayerOpGuard> = None;
            if config.is_some() && changed {
                if let Some(surf) = self.surface.as_mut() {
                    let extent_changed = surf.extent != viewport;
                    // SAFETY: `surf.ns_view` was attached as a live `NSView` and stays valid until `detach_surface`.
                    let view = unsafe { surf.ns_view.as_ref() };
                    let cur_drawable = surf.layer.drawableSize();
                    let need_drawable_sync = extent_changed
                        || should_sync_drawable_size(
                            cur_drawable.width,
                            cur_drawable.height,
                            viewport,
                        );
                    let target_scale = query_view_backing_scale(view);
                    let need_scale_sync = target_scale
                        .is_some_and(|s| should_sync_layer_scale(surf.layer.contentsScale(), s));
                    let mut drawable_async_busy = false;
                    let mut layer_sync_quiesced = true;
                    if need_drawable_sync || need_scale_sync {
                        // J08: Require per-layer-address quiescence (including any abandoned
                        // worker from a prior detach) before mutating `CAMetalLayer` geometry.
                        if let Some(_geom_guard) = quiesce_surface_layer(surf, SYNC_QUIESCE_WAIT) {
                            let _tx = DisableActionsTransaction::begin();
                            if need_drawable_sync {
                                surf.layer.setDrawableSize(CoreCGSize::new(
                                    f64::from(viewport[0]),
                                    f64::from(viewport[1]),
                                ));
                            }
                            if let Some(scale) = target_scale
                                && need_scale_sync
                            {
                                surf.layer.setContentsScale(scale);
                            }
                            if extent_changed {
                                surf.extent = viewport;
                                surf.tracker.reset();
                                self.ages.reset(4, viewport);
                            }
                        } else {
                            layer_sync_quiesced = false;
                            drawable_async_busy = true;
                        }
                    }
                    let (
                        view_hidden,
                        has_window,
                        occlusion_bits,
                        is_out_of_process,
                        view_w,
                        view_h,
                    ) = query_view_visibility(view);
                    let hidden = metal_surface_is_hidden_or_placeholder(
                        view_hidden,
                        has_window,
                        occlusion_bits,
                        is_out_of_process,
                        view_w,
                        view_h,
                        &surf.has_been_visible,
                    );
                    if hidden && let Some(pf) = surf.drawable_prefetch.as_ref() {
                        pf.on_visibility_changed(false);
                    }
                    let request_drawable = !hidden && layer_sync_quiesced;
                    let mut drawable_pool_exhausted = false;
                    let next = if request_drawable {
                        if let Some(guard) = InFlightDrawableGuard::try_acquire(
                            &self.in_flight_drawables,
                            FRAMES_IN_FLIGHT,
                        ) {
                            let mode =
                                resolve_present_mode(extent_changed, view_in_live_resize(view));
                            let use_sync = should_use_sync_drawable(
                                mode == MetalPresentMode::Transaction,
                                metal_sync_drawable_env_enabled(),
                            ) || surf.drawable_prefetch.is_none();
                            let hook = self.stage_hook.0.clone();
                            let acquired = if use_sync {
                                // J08: Hold exclusive per-layer-address quiescence guard across
                                // `presentsWithTransaction = YES` and synchronous `nextDrawable()`.
                                if let Some(layer_guard) =
                                    quiesce_surface_layer(surf, SYNC_QUIESCE_WAIT)
                                {
                                    sync_layer_guard = Some(layer_guard);
                                    if mode == MetalPresentMode::Transaction {
                                        transaction = ResizeTransaction::begin(&surf.layer);
                                    }
                                    with_hal_stage(
                                        hook.as_deref(),
                                        HalWatchdogStage::NextDrawable,
                                        || surf.layer.nextDrawable(),
                                    )
                                } else {
                                    drawable_async_busy = true;
                                    None
                                }
                            } else {
                                // J10: On-demand bounded 2 ms off-main-thread acquisition: lands
                                // on the same frame on healthy macOS with zero drawables held at
                                // idle, and returns `Busy` within <= 2 ms under WindowServer stall.
                                let pf = surf
                                    .drawable_prefetch
                                    .as_ref()
                                    .expect("checked is_some above");
                                match with_hal_stage(
                                    hook.as_deref(),
                                    HalWatchdogStage::NextDrawable,
                                    || pf.acquire_async(ASYNC_ACQUIRE_WAIT),
                                ) {
                                    DrawablePoll::Ready(d) => Some(d.into_inner()),
                                    DrawablePoll::Busy => {
                                        drawable_async_busy = true;
                                        None
                                    }
                                    DrawablePoll::Empty => None,
                                }
                            };
                            if acquired.is_some() {
                                drawable_guard = Some(guard);
                            }
                            acquired
                        } else {
                            drawable_pool_exhausted = true;
                            None
                        }
                    } else {
                        None
                    };
                    let drawable_busy = drawable_pool_exhausted || drawable_async_busy;
                    if !drawable_busy
                        && track_nil_drawable_escalation(
                            &mut surf.consecutive_nil_drawables,
                            next.is_some(),
                            hidden,
                        )
                    {
                        self.ages.invalidate();
                        drop(transaction);
                        return Err(FfiError::Backend(
                            "Metal nextDrawable returned nil repeatedly",
                        ));
                    }
                    present_outcome = if drawable_busy {
                        PresentOutcome::Busy
                    } else {
                        classify_metal_present_outcome(true, hidden, next.is_some())
                    };
                    if let Some(d) = next {
                        let tex = d.texture();
                        let tex_ext = [tex.width() as u32, tex.height() as u32];
                        let tex_addr = Retained::as_ptr(&tex) as usize;
                        let (idx, evicted) = surf.tracker.slot_for(tex_addr);
                        present_img_idx = idx;
                        if evicted {
                            self.ages.invalidate();
                        }
                        present_tex = Some(tex);
                        present_fmt = surf.format;
                        present_ext = if tex_ext[0] > 0 && tex_ext[1] > 0 {
                            tex_ext
                        } else {
                            surf.extent
                        };
                        drawable = Some(d);
                    } else {
                        // Window occluded/minimized or drawable unavailable: mark swapchain stale
                        // and drop any resize transaction before skipping or encoding offscreen.
                        self.ages.invalidate();
                        transaction = None;
                        sync_layer_guard = None;
                        let has_atlas = !atlas.is_empty();
                        let has_record_copies = record_copies.iter().any(|&(_, _, l)| l > 0);
                        let has_glyph_bake = glyph_bake.is_some();
                        let has_pending_compute = !self.compute.pending.is_empty();
                        if should_skip_covered_encode(
                            has_atlas,
                            has_record_copies,
                            has_glyph_bake,
                            has_pending_compute,
                        ) {
                            // Latch so the next non-skipped frame repaints the full target instead
                            // of applying partial damage on top of skipped-frame stale pixels.
                            self.skipped_covered_draw.mark_skipped();
                            return Ok(DispatchStats {
                                present_outcome,
                                ..DispatchStats::default()
                            });
                        }
                    }
                } else {
                    self.ensure_post(viewport, bloom)?;
                    present_tex = self.post.output.clone();
                    present_fmt = MTLPixelFormat::RGBA8Unorm_sRGB;
                }
                if bloom {
                    self.ensure_post(viewport, true)?;
                }
            } else if let Some(surf) = self.surface.as_ref() {
                // J10: Release any parked prefetched drawable on idle (`!changed`) frames if the
                // view transitioned to hidden or occluded.
                // SAFETY: `surf.ns_view` was attached as a live `NSView` and stays valid until `detach_surface`.
                let view = unsafe { surf.ns_view.as_ref() };
                let (view_hidden, has_window, occlusion_bits, is_out_of_process, _, _) =
                    query_view_visibility(view);
                let hidden = metal_surface_is_hidden(
                    view_hidden,
                    has_window,
                    occlusion_bits,
                    is_out_of_process,
                    &surf.has_been_visible,
                );
                if hidden && let Some(pf) = surf.drawable_prefetch.as_ref() {
                    pf.on_visibility_changed(false);
                }
            }

            let Some(cb) = self.shared.queue.commandBuffer() else {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
                return Err(FfiError::Backend("Metal commandBuffer failed"));
            };
            if !self.compute.pending.is_empty() {
                let ops = self.compute.pending.take();
                self.compute
                    .encode_batch(&self.shared.device, &cb, k, &self.atlases, &ops)?;
            }
            let tgt_tex = self
                .target
                .as_ref()
                .map(|(_, _, t)| t.clone())
                .ok_or(FfiError::Backend("missing Metal target"))?;
            if self.fresh_target {
                if let Some(([ow, oh], old_tex)) = self.grown_from.as_ref() {
                    if *ow < viewport[0] || *oh < viewport[1] {
                        clear_tex_in_cb(&cb, &tgt_tex)?;
                    }
                    let copy_ext = [(*ow).min(viewport[0]), (*oh).min(viewport[1])];
                    blit_copy_tex_rects(
                        &cb,
                        old_tex,
                        &tgt_tex,
                        copy_ext,
                        &[[0, 0, copy_ext[0], copy_ext[1]]],
                    )
                    .inspect_err(|_| self.skipped_covered_draw.mark_skipped())?;
                } else if !plan.pass_clears_target {
                    clear_tex_in_cb(&cb, &tgt_tex)?;
                }
            }
            let mut pending_zero_tile: Option<(
                Retained<ProtocolObject<dyn MTLTexture>>,
                AsyncClearFlag,
            )> = None;
            if !plan.clear_tiles.is_empty() {
                // J12: Drop & re-initialize `zero_tile` if its clearing CB failed asynchronously.
                self.zero_tile.invalidate_if_failed();
                // Transparent frames always use RGBA16F. Keep one immutable zero source per device,
                // caching it on `self` strictly after `cb.commit()` succeeds so an early encode
                // error before commit never leaves an uninitialized texture cached.
                let zero: &ProtocolObject<dyn MTLTexture> =
                    if let Some(existing) = self.zero_tile.as_deref() {
                        existing
                    } else {
                        let zero = make_tex(
                            &self.shared.device,
                            256,
                            256,
                            MTLPixelFormat::RGBA16Float,
                            true,
                        )?;
                        clear_tex_in_cb(&cb, &zero)?;
                        let (tex, _) = pending_zero_tile.insert((zero, AsyncClearFlag::new()));
                        tex
                    };
                let blit = cb
                    .blitCommandEncoder()
                    .map(ActiveBlitEnc::new)
                    .ok_or(FfiError::Backend("Metal clear encoder unavailable"))?;
                for [x, y, w, h] in morf_hal_core::frame::clear_blocks(plan.clear_tiles, viewport) {
                    // SAFETY: blocks are clipped to both the 256-square source and the target viewport.
                    unsafe {
                        blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
 zero,0,0,MetalOrigin{x:0,y:0,z:0},MetalSize{width:w as usize,height:h as usize,depth:1},&tgt_tex,0,0,MetalOrigin{x:x as usize,y:y as usize,z:0});
                    }
                }
                blit.end();
            }
            // GPU-timeline copy for persistent record uploads (no CPU/GPU race across 3 in-flight frames).
            let staging_buf = self
                .staging
                .buffer()
                .map(|b| &**b)
                .ok_or(FfiError::Backend("Metal staging buffer missing"))?;
            let pending_grows = core::mem::take(&mut self.pending_record_grows);
            let has_record_copies = record_copies.iter().any(|&(_, _, l)| l > 0);
            if !pending_grows.is_empty() || has_record_copies {
                let Some(blit) = cb.blitCommandEncoder().map(ActiveBlitEnc::new) else {
                    self.pending_record_grows = pending_grows;
                    return Err(FfiError::Backend("Metal blitCommandEncoder failed"));
                };
                for (old_buf, dst_buf, used) in &pending_grows {
                    // SAFETY: `used <= old_buf.length() <= dst_buf.length()`; both buffers remain retained until this cb finishes.
                    unsafe {
                        blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                            old_buf, 0, dst_buf, 0, *used,
                        );
                    }
                }
                if has_record_copies {
                    let Some(records_buf) = self.records_buf.as_deref() else {
                        blit.end();
                        self.pending_record_grows = pending_grows;
                        return Err(FfiError::Backend("Metal records buffer missing"));
                    };
                    for &(src, dst, len) in record_copies {
                        if len > 0 {
                            // SAFETY: `src + len <= ring_capacity` and `dst + len <= records_capacity` ensured above.
                            unsafe {
                                blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                                    staging_buf,
                                    src,
                                    records_buf,
                                    dst,
                                    len,
                                );
                            }
                        }
                    }
                }
                blit.end();
            }

            let mut fx_pool = core::mem::take(&mut self.fx_pools[k]);
            let ramp_tex = self.atlas_tex(AtlasTextureId::COLOR_RAMP);
            let glyph_slot: &ProtocolObject<dyn MTLTexture> =
                glyph_tex.as_deref().unwrap_or(&*self.dummy_tex);
            let tex_slots = [
                self.atlas_tex(AtlasTextureId::GLYPH_CURVES),
                ramp_tex,
                self.blur.1.as_deref().unwrap_or(&*self.dummy_tex),
                self.atlas_tex(AtlasTextureId::IMAGES),
                self.atlas_tex(AtlasTextureId::SHADER_DATA),
                glyph_slot,
            ];
            let (atlas_off, atlas_end) = self.staging.atlas_staging_slice(k);
            let ctx = MetalTypedContext {
                device: &self.shared.device,
                target: tgt_tex.clone(),
                target_extent: viewport,
                staging_buf,
                records_buf: self.records_buf.as_deref(),
                ssbo,
                atlas_staging_offset: atlas_off,
                atlas_staging_end: atlas_end,
                max_atlas_chunk_bytes,
                sampler: &self.shared.sampler,
                dummy_tex: &self.dummy_tex,
                tex_slots,
                blur_scratch: self.blur.1.as_deref().map(|t| (t, self.blur.0)),
                stroke_direct: stroke_direct.as_deref(),
                stroke_cov: stroke_cov.as_deref(),
                has_stroke_grad,
            };
            let mut exec = MetalTypedExecutor::new(
                &cb,
                &pipelines,
                &scratch.blends,
                self.staging.ptr(),
                self.staging.ring_capacity(),
                &self.atlases,
                ctx,
            );
            if let (Some((first_p, count_p, clear_p)), Some(gt), Some(bp)) =
                (glyph_bake, glyph_tex.as_deref(), glyph_bake_pipe.as_deref())
            {
                exec.glyph_bake = Some((gt, bp, first_p, count_p, clear_p));
            }
            if has_fx {
                exec.mfx = Some(effects::MetalFx {
                    device: &self.shared.device,
                    cb: &cb,
                    pool: &mut fx_pool,
                    post_pipes: [
                        post_pipes[0].as_deref(),
                        post_pipes[1].as_deref(),
                        post_pipes[2].as_deref(),
                    ],
                    effect_pipes: &scratch.effects,
                    staging_buf: self.staging.buffer().map(|b| &**b),
                    styles_off: ssbo[1].0,
                    sampler: &self.shared.sampler,
                    ramp_tex,
                    dummy_tex: &self.dummy_tex,
                    fx: *fx,
                });
            }
            // SAFETY: `staging.ptr()` maps `ring_capacity` bytes in shared storage.
            let ring = unsafe {
                core::slice::from_raw_parts(self.staging.ptr(), self.staging.ring_capacity())
            };
            let stats = dispatch_stream(&mut exec, stream, ring, atlas, clear_color, SurfaceId(0));
            let chunk_buffers = exec.take_chunk_buffers();
            drop(exec);
            self.fx_pools[k] = fx_pool;

            let mut pending_grows = pending_grows;
            let mut stats = match stats {
                Ok(s) => s,
                Err(e) => {
                    if !pending_grows.is_empty() {
                        pending_grows.append(&mut self.pending_record_grows);
                        self.pending_record_grows = pending_grows;
                    }
                    self.ages.invalidate();
                    return Err(e);
                }
            };

            if let Some(cfg) = config
                && let Some(ptex) = present_tex.as_deref()
            {
                let region = plan.present(
                    &mut self.ages,
                    present_img_idx,
                    present_ext,
                    self.surface.is_none() && !self.post.presented,
                );
                let area = region.area;
                let copy_tiles = region.tiles();
                let present_path =
                    select_metal_present_path(ldr, present_ext, viewport, drawable.is_some());
                let encoded = match present_path {
                    MetalPresentPath::OffscreenBlitCopy => {
                        blit_copy_tex_rects(&cb, &tgt_tex, ptex, viewport, region.rects())
                    }
                    MetalPresentPath::RenderPassLdrCopy => self.record_ldr_present(
                        &cb,
                        &tgt_tex,
                        viewport,
                        ptex,
                        present_fmt,
                        present_ext,
                        area,
                        copy_tiles,
                    ),
                    MetalPresentPath::RenderPassHdrPost => self.record_post(
                        &cb,
                        cfg,
                        bloom,
                        &tgt_tex,
                        viewport,
                        ptex,
                        present_fmt,
                        present_ext,
                        area,
                        copy_tiles,
                        &post_pipes,
                    ),
                };
                if let Err(e) = encoded {
                    // No command buffer will be committed. execute_frame also invalidates ages.
                    self.skipped_covered_draw.mark_skipped();
                    if !pending_grows.is_empty() {
                        pending_grows.append(&mut self.pending_record_grows);
                        self.pending_record_grows = pending_grows;
                    }
                    return Err(e);
                }
            }
            // All fallible setup and encoding succeeded: consume staged glyph bake & frame spec,
            // attach a lock-free async completion error handler, then commit/present.

            let next_frame_no = self.frames + 1;
            let error_claimed = Arc::new(FrameErrorClaim::new());
            let has_drawable = drawable_guard.is_some();
            let counts_as_visible_present = has_drawable;
            let zero_tile_failed_arc = pending_zero_tile.as_ref().map(|(_, flag)| flag.clone_arc());
            attach_completed_handler(
                &cb,
                &self.completed_shared,
                &error_claimed,
                zero_tile_failed_arc.as_ref(),
                next_frame_no,
                has_drawable,
                counts_as_visible_present,
            );
            let present_hook = self.stage_hook.0.clone();
            if let Some(d) = drawable.as_deref() {
                let mode =
                    with_hal_stage(present_hook.as_deref(), HalWatchdogStage::Present, || {
                        if transaction.is_some() {
                            // Apple CAMetalLayer.presentsWithTransaction contract: commit, waitUntilScheduled, then present drawable.
                            cb.commit();
                            cb.waitUntilScheduled();
                            d.present();
                            MetalPresentMode::Transaction
                        } else {
                            cb.presentDrawable(ProtocolObject::from_ref(d));
                            cb.commit();
                            MetalPresentMode::Async
                        }
                    });
                if let Some(guard) = drawable_guard.take() {
                    guard.disarm();
                }
                if let Some(surface) = &mut self.surface {
                    surface.last_present_mode = mode;
                    surface.presented_frames = surface.presented_frames.saturating_add(1);
                }
            } else {
                if config.is_some() && changed && self.surface.is_none() {
                    self.post.presented = true;
                }
                with_hal_stage(present_hook.as_deref(), HalWatchdogStage::Present, || {
                    cb.commit();
                });
                if let Some(guard) = drawable_guard.take() {
                    guard.disarm();
                }
            }
            drop(transaction);
            drop(sync_layer_guard);
            if let Some((zero, zero_flag)) = pending_zero_tile {
                self.zero_tile.insert(zero, zero_flag);
            }
            self.frames = next_frame_no;
            for (old_buf, _, _) in pending_grows {
                self.retired_buffers.push((self.frames, old_buf));
            }
            for chunk_buf in chunk_buffers {
                self.retired_buffers.push((self.frames, chunk_buf));
            }
            self.slots[k] = MetalSlot {
                reads,
                cb: Some(cb),
                frame: self.frames,
                error_claimed: Some(error_claimed),
            };
            self.active_slot = (k + 1) % FRAMES_IN_FLIGHT;
            if let Some((_, old_tex)) = self.grown_from.take() {
                self.retire(old_tex);
            }
            self.records_used = self.records_used.max(max_records);
            self.fresh_target = false;
            self.skipped_covered_draw
                .on_committed_draw(damage.is_none());
            self.direct = ldr;
            stats.present_outcome = self.ages.commit_outcome(present_outcome);
            Ok(stats)
        }

        /// Presents an already-rendered LDR target onto a `framebufferOnly = true` swapchain
        /// drawable via a lightweight fullscreen-triangle copy render pass (`post_fs` mode 4),
        /// preserving sRGB/gamma and alpha semantics identically without `MTLBlitCommandEncoder`.
        #[allow(clippy::too_many_arguments)]
        fn record_ldr_present(
            &mut self,
            cb: &ProtocolObject<dyn MTLCommandBuffer>,
            tgt_tex: &ProtocolObject<dyn MTLTexture>,
            viewport: [u32; 2],
            out_tex: &ProtocolObject<dyn MTLTexture>,
            out_fmt: MTLPixelFormat,
            present_ext: [u32; 2],
            area: [u32; 4],
            copy_tiles: &[[u32; 4]],
        ) -> Result<(), FfiError> {
            let pipe = self.present_pipe(out_fmt)?;
            let srgb_hw = out_fmt == MTLPixelFormat::RGBA8Unorm_sRGB
                || out_fmt == MTLPixelFormat::BGRA8Unorm_sRGB;
            let uncovered = present_ext[0] > viewport[0] || present_ext[1] > viewport[1];
            let scissor_bound = [
                viewport[0].min(present_ext[0]),
                viewport[1].min(present_ext[1]),
            ];
            let fallback = [if area[2] > 0 && area[3] > 0 {
                area
            } else {
                [0, 0, present_ext[0], present_ext[1]]
            }];
            let load = ldr_present_uses_load_action(area, present_ext, copy_tiles);
            let full = !load;
            let clear = if full && uncovered {
                Some(encode_clear_for_metal_ldr_output(
                    self.last_clear_color,
                    srgb_hw,
                ))
            } else {
                None
            };
            let clamped_rect = if full && uncovered {
                [0, 0, scissor_bound[0], scissor_bound[1]]
            } else {
                [
                    fallback[0][0].min(scissor_bound[0]),
                    fallback[0][1].min(scissor_bound[1]),
                    fallback[0][2].min(scissor_bound[0].saturating_sub(fallback[0][0])),
                    fallback[0][3].min(scissor_bound[1].saturating_sub(fallback[0][1])),
                ]
            };
            let rects: &[[u32; 4]] = if !copy_tiles.is_empty() {
                copy_tiles
            } else {
                core::slice::from_ref(&clamped_rect)
            };
            self.post_pass_rects(
                cb,
                out_tex,
                present_ext,
                rects,
                &pipe,
                tgt_tex,
                &self.dummy_tex,
                ldr_present_push(viewport),
                load,
                clear,
            )
        }

        #[allow(clippy::too_many_arguments)]
        fn record_post(
            &mut self,
            cb: &ProtocolObject<dyn MTLCommandBuffer>,
            cfg: PresentConfig,
            bloom: bool,
            tgt_tex: &ProtocolObject<dyn MTLTexture>,
            viewport: [u32; 2],
            out_tex: &ProtocolObject<dyn MTLTexture>,
            out_fmt: MTLPixelFormat,
            ext: [u32; 2],
            area: [u32; 4],
            copy_tiles: &[[u32; 4]],
            post_pipes: &[Option<MtlPso>; 3],
        ) -> Result<(), FfiError> {
            let present_ext = ext;
            let pipe = self.present_pipe(out_fmt)?;
            let mut bloom_src = &*self.dummy_tex;
            if bloom {
                let mut src = tgt_tex;
                for (level, size, load, push) in
                    morf_hal_core::frame::bloom_passes(viewport, cfg.bloom_threshold)
                {
                    let dst = self.post.bloom[level]
                        .as_deref()
                        .ok_or(FfiError::Backend("missing Metal bloom texture"))?;
                    let pipe = post_pipes[usize::from(load)]
                        .as_deref()
                        .ok_or(FfiError::Backend("missing Metal bloom pipeline"))?;
                    self.post_pass_rects(
                        cb,
                        dst,
                        size,
                        &[[0, 0, size[0], size[1]]],
                        pipe,
                        src,
                        &self.dummy_tex,
                        push,
                        load,
                        None,
                    )?;
                    src = dst;
                }
                bloom_src = src;
            }

            let srgb_hw = out_fmt == MTLPixelFormat::RGBA8Unorm_sRGB
                || out_fmt == MTLPixelFormat::BGRA8Unorm_sRGB;
            let uv_scale = present_uv_scale(viewport, self.target_cap, present_ext);
            let is_post_out = self
                .post
                .output
                .as_deref()
                .is_some_and(|p| core::ptr::eq(out_tex, p));
            let premul = !is_post_out && self.surface.as_ref().is_some_and(|s| s.transparent);
            let push = cfg.present_push(uv_scale, bloom, premul, srgb_hw);
            let uncovered = present_ext[0] > viewport[0] || present_ext[1] > viewport[1];
            let scissor_bound = [
                viewport[0].min(present_ext[0]),
                viewport[1].min(present_ext[1]),
            ];
            let fallback = [if area[2] > 0 && area[3] > 0 {
                area
            } else {
                [0, 0, present_ext[0], present_ext[1]]
            }];
            let full =
                copy_tiles.is_empty() && fallback[0] == [0, 0, present_ext[0], present_ext[1]];
            let clear = if full && uncovered {
                Some(super::encode_clear_for_metal_output(
                    self.last_clear_color,
                    cfg,
                    srgb_hw,
                    premul,
                ))
            } else {
                None
            };
            let clamped_rect = if full && uncovered {
                [0, 0, scissor_bound[0], scissor_bound[1]]
            } else {
                [
                    fallback[0][0].min(scissor_bound[0]),
                    fallback[0][1].min(scissor_bound[1]),
                    fallback[0][2].min(scissor_bound[0].saturating_sub(fallback[0][0])),
                    fallback[0][3].min(scissor_bound[1].saturating_sub(fallback[0][1])),
                ]
            };
            let rects: &[[u32; 4]] = if !copy_tiles.is_empty() {
                copy_tiles
            } else {
                core::slice::from_ref(&clamped_rect)
            };
            let load = !full;
            self.post_pass_rects(
                cb,
                out_tex,
                present_ext,
                rects,
                &pipe,
                tgt_tex,
                bloom_src,
                push,
                load,
                clear,
            )
        }

        #[allow(clippy::too_many_arguments)]
        fn post_pass_rects(
            &self,
            cb: &ProtocolObject<dyn MTLCommandBuffer>,
            dst: &ProtocolObject<dyn MTLTexture>,
            [w, h]: [u32; 2],
            rects: &[[u32; 4]],
            pipe: &ProtocolObject<dyn MTLRenderPipelineState>,
            src: &ProtocolObject<dyn MTLTexture>,
            bloom: &ProtocolObject<dyn MTLTexture>,
            push: [f32; 8],
            load: bool,
            clear: Option<[f32; 4]>,
        ) -> Result<(), FfiError> {
            let has_rect = rects.iter().any(|&[sx, sy, sw, sh]| {
                sw.min(w.saturating_sub(sx)) > 0 && sh.min(h.saturating_sub(sy)) > 0
            });
            if !has_rect && clear.is_none() {
                return Ok(());
            }
            let enc = open_color_encoder(
                cb,
                dst,
                Some([w, h]),
                clear,
                load,
                "Metal post render encoder failed",
            )?;
            if !has_rect {
                enc.end();
                return Ok(());
            }
            enc.setRenderPipelineState(pipe);
            // SAFETY: `push` is a 32-byte `[f32; 8]` copied immediately into the command encoder.
            unsafe {
                enc.setFragmentBytes_length_atIndex(
                    NonNull::from(&push).cast(),
                    core::mem::size_of_val(&push),
                    0,
                );
            }
            if let Some(staging_buf) = self.staging.buffer().map(|b| &**b) {
                // SAFETY: `staging_buf` outlives the command buffer.
                unsafe {
                    enc.setFragmentBuffer_offset_atIndex(Some(staging_buf), 0, 1);
                }
            }
            // SAFETY: all bound textures and sampler outlive the command buffer.
            unsafe {
                enc.setFragmentTexture_atIndex(Some(src), 0);
                enc.setFragmentTexture_atIndex(Some(bloom), 1);
                enc.setFragmentTexture_atIndex(Some(&self.dummy_tex), 2);
                enc.setFragmentSamplerState_atIndex(Some(&self.shared.sampler), 0);
            }
            let mut last_scissor: Option<[usize; 4]> = None;
            for &[sx, sy, sw, sh] in rects {
                let (rw, rh) = (sw.min(w.saturating_sub(sx)), sh.min(h.saturating_sub(sy)));
                if rw == 0 || rh == 0 {
                    continue;
                }
                let sc = [sx as usize, sy as usize, rw as usize, rh as usize];
                if last_scissor != Some(sc) {
                    enc.setScissorRect(MetalScissorRect {
                        x: sc[0],
                        y: sc[1],
                        width: sc[2],
                        height: sc[3],
                    });
                    last_scissor = Some(sc);
                }
                // SAFETY: fullscreen triangle draws 3 vertices.
                unsafe {
                    enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
                }
            }
            enc.end();
            Ok(())
        }

        /// Reads back `w x h` pixels (`bpp` bytes/pixel) from a `Private` texture via a shared staging blit.
        fn readback_tex(
            &mut self,
            tex: &ProtocolObject<dyn MTLTexture>,
            [w, h]: [u32; 2],
            bpp: usize,
        ) -> Result<Vec<u8>, FfiError> {
            self.finish()?;
            autoreleasepool(|_| {
                let row = (w as usize) * bpp;
                let total = row * (h as usize);
                if total == 0 {
                    return Ok(Vec::new());
                }
                let buf = self
                    .shared
                    .device
                    .newBufferWithLength_options(total, MTLResourceOptions::StorageModeShared)
                    .ok_or(FfiError::Backend(
                        "Metal readback staging buffer allocation failed (out of memory)",
                    ))?;
                let cb = self
                    .shared
                    .queue
                    .commandBuffer()
                    .ok_or(FfiError::Backend("Metal commandBuffer failed"))?;
                let blit = ActiveBlitEnc::new(
                    cb.blitCommandEncoder()
                        .ok_or(FfiError::Backend("Metal blitCommandEncoder failed"))?,
                );
                let orig = MetalOrigin { x: 0, y: 0, z: 0 };
                let sz = MetalSize {
                    width: w as usize,
                    height: h as usize,
                    depth: 1,
                };
                // SAFETY: `buf` holds `total == row * h` bytes and `sz` matches the texture region.
                unsafe {
                    blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                        tex, 0, 0, orig, sz, &buf, 0, row, total,
                    );
                }
                blit.end();
                cb.commit();
                cb.waitUntilCompleted();
                if cb.status() == MTLCommandBufferStatus::Error {
                    let (class, err) = handle_cb_error("texture readback blit failed", &cb);
                    if class == GpuErrorClass::DeviceLost {
                        self.device_lost = true;
                        SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
                    }
                    return Err(err);
                }
                let ptr = buf.contents().as_ptr().cast::<u8>();
                // SAFETY: GPU completed the blit above; `ptr` holds `total` readable bytes.
                Ok(unsafe { core::slice::from_raw_parts(ptr, total) }.to_vec())
            })
        }

        /// Reads back the linear RGBA16F offscreen target (macOS GPU-vs-CPU parity oracle).
        pub fn read_target_linear(
            &mut self,
            viewport: [u32; 2],
        ) -> Result<Vec<[f32; 4]>, FfiError> {
            let (fmt, tex) = self
                .target
                .as_ref()
                .map(|(_, f, t)| (*f, t.clone()))
                .ok_or(FfiError::Backend("no Metal render target"))?;
            if fmt != MTLPixelFormat::RGBA16Float {
                return Err(FfiError::Backend("Metal target is not RGBA16Float"));
            }
            let raw = self.readback_tex(&tex, viewport, 8)?;
            Ok(raw
                .as_chunks::<8>()
                .0
                .iter()
                .map(|px| {
                    [
                        f16_to_f32(u16::from_le_bytes([px[0], px[1]])),
                        f16_to_f32(u16::from_le_bytes([px[2], px[3]])),
                        f16_to_f32(u16::from_le_bytes([px[4], px[5]])),
                        f16_to_f32(u16::from_le_bytes([px[6], px[7]])),
                    ]
                })
                .collect())
        }

        /// Reads back the RGBA8 offscreen present image (macOS GPU-vs-CPU parity oracle).
        pub fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
            let Some(out) = self.post.output.clone() else {
                return Err(FfiError::Backend("no Metal offscreen present output"));
            };
            if !self.post.presented {
                return Err(FfiError::Backend("no Metal offscreen present output"));
            }
            self.readback_tex(&out, self.post.extent, 4)
        }

        /// Reads back a tight rectangle `[x, y, width, height]` from the internal linear
        /// premultiplied `RGBA16Float` render target directly into `dst` (8 bytes/pixel).
        pub fn read_target_rgba16f_rect(
            &mut self,
            rect: [u32; 4],
            dst: &mut Vec<u8>,
        ) -> Result<(), FfiError> {
            let (extent, fmt, tex) = self
                .target
                .as_ref()
                .map(|(e, f, t)| (*e, *f, t.clone()))
                .ok_or(FfiError::Backend("no Metal render target"))?;
            if self.fresh_target {
                return Err(FfiError::Backend(
                    "Metal render target has not been rendered yet",
                ));
            }
            if fmt != MTLPixelFormat::RGBA16Float {
                return Err(FfiError::Backend("Metal target is not RGBA16Float"));
            }
            if rect[2] == 0 || rect[3] == 0 {
                return morf_hal_core::crop_packed_rect(&[], extent, rect, 8, dst);
            }
            let raw = self.readback_tex(&tex, extent, 8)?;
            morf_hal_core::crop_packed_rect(&raw, extent, rect, 8, dst)
        }

        /// Reads back a tight rectangle `[x, y, width, height]` from the offscreen `RGBA8`
        /// present image directly into `dst` (4 bytes/pixel).
        pub fn read_present_rgba8_rect(
            &mut self,
            rect: [u32; 4],
            dst: &mut Vec<u8>,
        ) -> Result<(), FfiError> {
            let Some(out) = self.post.output.clone() else {
                return Err(FfiError::Backend("no Metal offscreen present output"));
            };
            if !self.post.presented {
                return Err(FfiError::Backend("no Metal offscreen present output"));
            }
            let extent = self.post.extent;
            if rect[2] == 0 || rect[3] == 0 {
                return morf_hal_core::crop_packed_rect(&[], extent, rect, 4, dst);
            }
            let raw = self.readback_tex(&out, extent, 4)?;
            morf_hal_core::crop_packed_rect(&raw, extent, rect, 4, dst)
        }
    }

    #[cfg(feature = "scene3d")]
    impl Scene3dExecutor for MetalDevice {
        fn scene3d_capability(&self) -> Scene3dCapability {
            self.scene3d.capability()
        }

        fn create_scene3d_target(
            &mut self,
            desc: Scene3dTargetDesc,
        ) -> Result<AtlasTextureId, FfiError> {
            autoreleasepool(|_| {
                let own_existing_ptr = self
                    .scene3d
                    .target(desc.id)
                    .filter(|t| t.desc.color_atlas_id == desc.color_atlas_id)
                    .map(|t| Retained::as_ptr(&t.resolved_color));
                if self.atlases.iter().any(|(tex, d)| {
                    d.id == desc.color_atlas_id && own_existing_ptr != Some(Retained::as_ptr(tex))
                }) {
                    return Err(FfiError::Backend(
                        "scene3d color_atlas_id is already occupied by an existing atlas",
                    ));
                }
                let target = self.scene3d.allocate_target(&self.shared.device, desc)?;
                let clear_failed = AsyncClearFlag::new();
                self.clear_tex_async_checked(&target.resolved_color, &clear_failed.clone_arc())?;
                let atlas_tex = target.resolved_color.clone();
                if let Some(old) = self.scene3d.insert_target(target) {
                    if let Some(pos) = self.atlases.iter().position(|(tex, d)| {
                        d.id == old.desc.color_atlas_id
                            && core::ptr::eq(
                                Retained::as_ptr(tex),
                                Retained::as_ptr(&old.resolved_color),
                            )
                    }) {
                        let (tex, _) = self.atlases.swap_remove(pos);
                        self.retire(tex);
                    }
                    self.retire(old.resolved_color);
                    if let Some(msaa) = old.msaa_color {
                        self.retire(msaa);
                    }
                    if let Some(depth) = old.depth {
                        self.retire(depth);
                    }
                }
                self.atlases.push((
                    atlas_tex,
                    AtlasTextureDesc {
                        id: desc.color_atlas_id,
                        format: desc.color_format.to_atlas_format(),
                        width: desc.width,
                        height: desc.height,
                        storage: false,
                    },
                ));
                Ok(desc.color_atlas_id)
            })
        }

        fn destroy_scene3d_target(&mut self, id: Scene3dTargetId) {
            autoreleasepool(|_| {
                if let Some(old) = self.scene3d.remove_target(id) {
                    if let Some(pos) = self.atlases.iter().position(|(tex, d)| {
                        d.id == old.desc.color_atlas_id
                            && core::ptr::eq(
                                Retained::as_ptr(tex),
                                Retained::as_ptr(&old.resolved_color),
                            )
                    }) {
                        let (tex, _) = self.atlases.swap_remove(pos);
                        self.retire(tex);
                    }
                    self.retire(old.resolved_color);
                    if let Some(msaa) = old.msaa_color {
                        self.retire(msaa);
                    }
                    if let Some(depth) = old.depth {
                        self.retire(depth);
                    }
                }
            });
        }

        fn target_color_atlas_id(&self, id: Scene3dTargetId) -> Option<AtlasTextureId> {
            self.scene3d.target_color_atlas_id(id)
        }

        fn create_mesh_buffer(&mut self, desc: MeshBufferDesc) -> Result<(), FfiError> {
            self.scene3d.create_mesh_buffer(&self.shared.device, desc)
        }

        fn destroy_mesh_buffer(&mut self, id: MeshBufferId) {
            self.scene3d.destroy_mesh_buffer(id);
        }

        fn upload_mesh_buffer(&mut self, upload: Scene3dBufferUpload<'_>) -> Result<(), FfiError> {
            self.wait_scene3d()?;
            self.scene3d.upload_mesh_buffer(upload)
        }

        fn register_scene3d_pipeline(&mut self, desc: Scene3dPipelineDesc) -> Result<(), FfiError> {
            self.scene3d.register_pipeline(&self.shared.device, &desc)
        }

        fn destroy_scene3d_pipeline(&mut self, id: Scene3dPipelineId) {
            self.scene3d.destroy_pipeline(id);
        }

        fn execute_scene3d_pass(
            &mut self,
            pass: &Scene3dPass<'_>,
        ) -> Result<Scene3dReceipt, FfiError> {
            let mut lost = false;
            let res = self.scene3d.execute_pass(
                scene3d::Scene3dSubmitCtx {
                    device: &self.shared.device,
                    queue: &self.shared.queue,
                    completed_shared: &self.completed_shared,
                },
                &self.atlases,
                pass,
                &mut lost,
            );
            if lost {
                self.device_lost = true;
                SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
            }
            res
        }
    }

    impl morf_hal_core::GpuDevice for MetalDevice {
        morf_hal_core::forward_device_methods!(mapped, msl);

        fn limits(&self) -> GpuLimits {
            GpuLimits {
                max_texture_dim_2d: self.shared.max_texture_dim_2d,
            }
        }

        fn ring_slot_is_busy(&self, slot: usize) -> bool {
            Self::ring_slot_is_busy(self, slot)
        }

        fn surface_visibility_snapshot(&self) -> Option<SurfaceVisibilitySnapshot> {
            Self::surface_visibility_snapshot(self)
        }

        fn set_async_error_wake(&mut self, wake: Option<HalAsyncErrorWake>) {
            Self::set_async_error_wake(self, wake);
        }

        fn has_pending_async_error(&self) -> bool {
            Self::has_pending_async_error(self)
        }

        fn drawable_submissions(&self) -> Option<(u64, u64)> {
            self.surface.as_ref().map(|s| (s.presented_frames, 0))
        }

        fn confirmed_present_frames(&self) -> Option<u64> {
            Self::confirmed_present_frames(self)
        }

        fn set_stage_hook(&mut self, hook: Option<Arc<dyn HalStageHook>>) {
            Self::set_stage_hook(self, hook);
        }

        fn take_last_error_domain_and_frame(&mut self) -> Option<(&'static str, Option<u64>)> {
            Self::take_last_error_domain_and_frame(self)
        }

        fn take_glyph_atlas_invalidated(&mut self) -> bool {
            Self::take_glyph_atlas_invalidated(self)
        }

        fn execute_frame(
            &mut self,
            frame: &morf_hal_core::FrameExecDesc<'_, '_>,
        ) -> Result<DispatchStats, FfiError> {
            let mut scratch = core::mem::take(&mut self.frame_pipes);
            let result = autoreleasepool(|_| self.execute_inner(frame, &mut scratch));
            self.frame_pipes = scratch;
            if result.is_err() {
                self.ages.invalidate();
            }
            result
        }

        fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
            Self::read_target_linear(self, viewport)
        }

        fn register_compute_pipeline(&mut self, desc: ComputePipelineDesc) -> Result<(), FfiError> {
            Self::register_compute_pipeline(self, desc)
        }

        fn queue_compute_op(&mut self, op: ComputeOp) -> Result<(), FfiError> {
            Self::queue_compute_op(self, op)
        }

        fn execute_compute_ops(&mut self, ops: Vec<ComputeOp>) -> Result<Option<u64>, FfiError> {
            Self::execute_compute_ops(self, ops)
        }
    }

    impl Drop for MetalDevice {
        fn drop(&mut self) {
            autoreleasepool(|_| {
                let _ = self.finish();
                // A warming thread holds the pipeline lock while it compiles, and saves at the end.
                if let Some(_idle) = self.shared.core_warm.try_idle() {
                    self.shared.save_binary_archive(true);
                }
                self.detach_surface();
                #[cfg(feature = "scene3d")]
                self.scene3d.destroy();
                self.compute.destroy();
                for p in &mut self.fx_pools {
                    p.destroy();
                }
                self.graveyard.clear();
                self.retired_buffers.clear();
                self.staging.clear();
                self.pending_record_grows.clear();
                self.atlases.clear();
                self.target = None;
                self.grown_from = None;
                self.glyph_atlas = None;
                self.blur = ([0; 2], None);
                self.post.output = None;
                for t in &mut self.post.bloom {
                    *t = None;
                }
                if self.device_lost {
                    SHARED_METAL.invalidate(&self.shared.registry_id, &self.shared);
                }
            });
        }
    }
}

#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
pub use device::MetalDevice;

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn darwin_dlopen_flags_combine_rtld_now_and_rtld_local() {
        assert_eq!(DARWIN_RTLD_NOW, 0x2);
        assert_eq!(DARWIN_RTLD_LOCAL, 0x4);
        assert_eq!(DARWIN_DLOPEN_FLAGS, 0x6);
        assert_ne!(DARWIN_DLOPEN_FLAGS & DARWIN_RTLD_NOW, 0);
        assert_ne!(DARWIN_DLOPEN_FLAGS & DARWIN_RTLD_LOCAL, 0);
    }

    #[test]
    fn resolve_present_mode_uses_transaction_during_live_resize_only() {
        for (extent_changed, in_live_resize) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let want = if extent_changed || in_live_resize {
                MetalPresentMode::Transaction
            } else {
                MetalPresentMode::Async
            };
            assert_eq!(resolve_present_mode(extent_changed, in_live_resize), want);
        }
    }

    #[test]
    fn shared_device_registry_shares_instances_invalidates_and_cleans_up_on_last_drop() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        struct DummyDev(usize);
        impl Drop for DummyDev {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::SeqCst);
            }
        }

        let reg: SharedDeviceRegistry<DummyDev> = SharedDeviceRegistry::new();
        let inits = AtomicUsize::new(0);
        let a = reg
            .acquire::<()>((), || Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("a");
        let b = reg
            .acquire::<()>((), || Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("b");
        assert!(
            Arc::ptr_eq(&a, &b),
            "multiple editor instances must share one device/queue"
        );
        assert_eq!(a.0, 0);
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(reg.live_count(&()), 2);

        // Invalidation evicts the lost device for future editors without dropping while `b` still holds it.
        reg.invalidate(&(), &a);
        assert_eq!(reg.live_count(&()), 0);
        let c = reg
            .acquire::<()>((), || Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("c");
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.0, 1);
        assert_eq!(DROPS.load(Ordering::SeqCst), 0);

        drop(a);
        assert_eq!(
            DROPS.load(Ordering::SeqCst),
            0,
            "old device must stay alive while second editor holds it"
        );
        drop(b);
        assert_eq!(
            DROPS.load(Ordering::SeqCst),
            1,
            "old device must drop once its last holder closes"
        );
        drop(c);
        assert_eq!(
            DROPS.load(Ordering::SeqCst),
            2,
            "replacement device must drop once its last holder closes"
        );
        assert_eq!(reg.live_count(&()), 0);
    }

    #[test]
    fn metal_bind_profile_matches_specialized_shader_slots() {
        assert!(!MetalBindProfile::Quad.is_stroke());
        assert_eq!(
            MetalBindProfile::Quad.fragment_texture_slots(),
            &[0, 1, 3, 5]
        );
        assert!(MetalBindProfile::Quad.uses_fragment_sampler());

        assert!(!MetalBindProfile::CustomShader.is_stroke());
        assert_eq!(
            MetalBindProfile::CustomShader.fragment_texture_slots(),
            &[0, 1, 2, 3, 4, 5]
        );
        assert!(MetalBindProfile::CustomShader.uses_fragment_sampler());

        let stroke_flat = MetalBindProfile::Stroke { grad: false };
        assert!(stroke_flat.is_stroke());
        assert_eq!(stroke_flat.fragment_texture_slots(), &[2]);
        assert!(!stroke_flat.uses_fragment_sampler());

        let stroke_grad = MetalBindProfile::Stroke { grad: true };
        assert!(stroke_grad.is_stroke());
        assert_eq!(stroke_grad.fragment_texture_slots(), &[1, 2]);
        assert!(stroke_grad.uses_fragment_sampler());
    }

    #[test]
    fn macos_metal_gpu_floor_and_version_parsers() {
        assert_eq!(MIN_METAL_MACOS_MAJOR, 11);
        assert!(!macos_supports_metal_gpu(0));
        assert!(!macos_supports_metal_gpu(10));
        assert!(macos_supports_metal_gpu(11));
        assert!(macos_supports_metal_gpu(12));
        assert!(macos_supports_metal_gpu(13));
        assert!(macos_supports_metal_gpu(15));
        assert!(macos_supports_metal_gpu(26));

        assert_eq!(parse_macos_product_major("10.15.8"), Some(10));
        assert_eq!(parse_macos_product_major("10.16"), None);
        assert_eq!(parse_macos_product_major("11.0"), Some(11));
        assert_eq!(parse_macos_product_major("13.6.1"), Some(13));
        assert_eq!(parse_macos_product_major("15.2"), Some(15));
        assert_eq!(parse_macos_product_major(""), None);
        assert_eq!(parse_macos_product_major("invalid"), None);

        assert_eq!(parse_darwin_release_macos_major("19.6.0"), Some(10));
        assert_eq!(parse_darwin_release_macos_major("20.0.0"), Some(11));
        assert_eq!(parse_darwin_release_macos_major("21.6.0"), Some(12));
        assert_eq!(parse_darwin_release_macos_major("22.6.0"), Some(13));
        assert_eq!(parse_darwin_release_macos_major("24.2.0"), Some(15));
        assert_eq!(parse_darwin_release_macos_major(""), None);
    }

    #[test]
    fn metal_tier_label_distinguishes_apple_silicon_from_intel_unified() {
        assert_eq!(
            metal_tier_label(true, false, true),
            "Metal (Apple Silicon Unified)"
        );
        assert_eq!(
            metal_tier_label(true, true, true),
            "Metal (Apple Silicon Unified)"
        );
        assert_eq!(metal_tier_label(true, true, false), "Metal (Unified)");
        assert_eq!(metal_tier_label(true, false, false), "Metal (Unified)");
        assert_eq!(
            metal_tier_label(false, true, false),
            "Metal (Integrated GPU)"
        );
        assert_eq!(
            metal_tier_label(false, false, false),
            "Metal (Discrete GPU)"
        );
    }

    #[test]
    fn missing_blit_encoder_aborts_only_nonempty_copies() {
        let mut committed = false;
        let result =
            required_blit_encoder([20, 10], &[[20, 0, 1, 1], [19, 9, 3, 3]], || None::<()>)
                .map(|_| committed = true);
        assert!(matches!(
            result,
            Err(FfiError::Backend("Metal blitCommandEncoder failed"))
        ));
        assert!(!committed);
        assert!(matches!(
            required_blit_encoder::<()>([20, 10], &[[20, 0, 3, 1], [0, 0, 0, 4]], || panic!(
                "empty copy"
            )),
            Ok(None)
        ));
    }

    #[test]
    fn visible_present_wakes_only_on_first_completion() {
        let count = AtomicU64::new(0);
        let mut wakes = 0;
        complete_present(&count, false, || wakes += 1);
        assert_eq!((wakes, count.load(Ordering::Acquire)), (0, 0));
        for _ in 0..3 {
            complete_present(&count, true, || wakes += 1);
        }
        assert_eq!((wakes, count.load(Ordering::Acquire)), (1, 3));
    }

    #[test]
    fn async_cb_error_state_and_wgpu8309_occlusion_rules() {
        let state = AsyncCbErrorState::new();
        assert!(!state.has_error());
        assert!(state.take().is_none());

        assert!(state.record_error(5, 2, 42, "MTLCommandBufferErrorDomain"));
        // Second concurrent error does not clobber the first unconsumed error.
        assert!(!state.record_error(5, 4, 43, "AGXMetal"));
        assert!(state.has_error());

        // clear_if_frame ignores unrelated frames and clears matching frame.
        state.clear_if_frame(99);
        assert!(state.has_error());
        let snap = state.take().expect("latched error");
        assert_eq!(snap.status, 5);
        assert_eq!(snap.error_code, 2);
        assert_eq!(snap.frame_no, 42);
        assert_eq!(snap.domain, "MTLCommandBufferErrorDomain");
        assert!(!state.has_error());

        assert!(state.record_error(5, 7, 50, "MTLCommandBufferErrorDomain"));
        state.clear_if_frame(50);
        assert!(!state.has_error());
        assert!(state.take().is_none());

        // (a) Out-of-process ViewBridge host (NSServiceWindow / AUHostingService) with
        // occlusion_bits == 0 on frames 1..N renders normally (`Shown`, not hidden).
        assert!(is_out_of_process_macos_host(
            true,
            false,
            Some("NSServiceWindow"),
            Some("AUHostingServiceXPC_arrow"),
            "/System/Library/Frameworks/AudioToolbox.framework"
        ));
        let oop_visible = AtomicBool::new(false);
        for _ in 0..5 {
            let hidden = metal_surface_is_hidden(false, true, 0, true, &oop_visible);
            assert!(!hidden);
            assert_eq!(
                classify_metal_present_outcome(true, hidden, true),
                PresentOutcome::Shown
            );
            assert_ne!(
                effective_metal_occlusion_bits(true, 0, true, oop_visible.load(Ordering::Acquire))
                    & NS_WINDOW_OCCLUSION_STATE_VISIBLE,
                0
            );
        }
        // Even if an out-of-process host once reported VISIBLE and then reverted to 0, it stays live.
        assert!(!metal_surface_is_hidden(
            false,
            true,
            NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            true,
            &oop_visible
        ));
        assert!(oop_visible.load(Ordering::Acquire));
        assert!(!metal_surface_is_hidden(false, true, 0, true, &oop_visible));

        // (b) Normal top-level window with occlusion_bits == 0 before ever being visible renders
        // normally (`wgpu#8309`).
        let top_visible = AtomicBool::new(false);
        let pre_vis_hidden = metal_surface_is_hidden(false, true, 0, false, &top_visible);
        assert!(!pre_vis_hidden);
        assert!(!top_visible.load(Ordering::Acquire));
        assert_eq!(
            classify_metal_present_outcome(true, pre_vis_hidden, true),
            PresentOutcome::Shown
        );
        assert_ne!(
            effective_metal_occlusion_bits(true, 0, false, false)
                & NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            0
        );

        // (c) Normal top-level window that observed VISIBLE and then transitions to occlusion_bits == 0
        // pauses cleanly as `Hidden`.
        assert!(!metal_surface_is_hidden(
            false,
            true,
            NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            false,
            &top_visible
        ));
        assert!(top_visible.load(Ordering::Acquire));
        let post_vis_hidden = metal_surface_is_hidden(false, true, 0, false, &top_visible);
        assert!(post_vis_hidden);
        assert_eq!(
            classify_metal_present_outcome(true, post_vis_hidden, false),
            PresentOutcome::Hidden
        );
        assert_eq!(
            effective_metal_occlusion_bits(true, 0, false, true)
                & NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            0
        );

        // (d) Detached (!has_window) or view_hidden skips nextDrawable() cleanly as Hidden.
        let det_visible = AtomicBool::new(false);
        assert!(metal_surface_is_hidden(false, false, 0, true, &det_visible));
        assert!(metal_surface_is_hidden(true, true, 0, true, &det_visible));
        assert_eq!(
            classify_metal_present_outcome(true, true, false),
            PresentOutcome::Hidden
        );

        // (e) Bounded consecutive-nil escalation engages CPU fallback on non-hidden attached views.
        let mut nil_streak = 0u32;
        for _ in 1..MAX_CONSECUTIVE_NIL_DRAWABLES {
            assert!(!track_nil_drawable_escalation(
                &mut nil_streak,
                false,
                false
            ));
        }
        assert!(track_nil_drawable_escalation(&mut nil_streak, false, false));
        // A successful drawable or hidden transition resets the streak.
        assert!(!track_nil_drawable_escalation(&mut nil_streak, true, false));
        assert_eq!(nil_streak, 0);
    }

    #[test]
    fn classify_metal_cb_error_maps_apple_sdk_codes_and_ffi_error_classes() {
        use morf_hal_core::resilience::GpuErrorClass;

        // Transient / lifecycle errors must NEVER mark the device lost (typed FfiError::Metal).
        for code in [
            MTL_CB_ERROR_NONE,
            MTL_CB_ERROR_INTERNAL,
            MTL_CB_ERROR_TIMEOUT,
            MTL_CB_ERROR_PAGE_FAULT,
            MTL_CB_ERROR_NOT_PERMITTED,
            MTL_CB_ERROR_INVALID_RESOURCE,
            MTL_CB_ERROR_MEMORYLESS,
            MTL_CB_ERROR_STACK_OVERFLOW,
            999,
            -1,
        ] {
            let cls = classify_metal_cb_error(code);
            assert_eq!(cls, GpuErrorClass::TransientBackend, "code {code}");
            assert_eq!(
                FfiError::Metal {
                    call: "MTLCommandBuffer",
                    code,
                }
                .classify(),
                GpuErrorClass::TransientBackend,
                "code {code}"
            );
        }

        // OutOfMemory (code 8) must route to GpuErrorClass::OutOfMemory -> shrink_caches_for_oom().
        let oom = classify_metal_cb_error(MTL_CB_ERROR_OUT_OF_MEMORY);
        assert_eq!(oom, GpuErrorClass::OutOfMemory);
        assert_eq!(
            FfiError::Metal {
                call: "MTLCommandBuffer",
                code: MTL_CB_ERROR_OUT_OF_MEMORY,
            }
            .classify(),
            GpuErrorClass::OutOfMemory
        );

        // Only fatal device loss codes (AccessRevoked=4, DeviceRemoved=11) retire the device.
        for code in [MTL_CB_ERROR_ACCESS_REVOKED, MTL_CB_ERROR_DEVICE_REMOVED] {
            let cls = classify_metal_cb_error(code);
            assert_eq!(cls, GpuErrorClass::DeviceLost, "code {code}");
            assert_eq!(
                FfiError::Metal {
                    call: "MTLCommandBuffer",
                    code,
                }
                .classify(),
                GpuErrorClass::DeviceLost,
                "code {code}"
            );
        }

        // PresentOutcome parity for Metal surface/covered/drawable states.
        assert_eq!(
            classify_metal_present_outcome(false, false, false),
            PresentOutcome::Shown
        );
        assert_eq!(
            classify_metal_present_outcome(true, false, true),
            PresentOutcome::Shown
        );
        assert_eq!(
            classify_metal_present_outcome(true, true, false),
            PresentOutcome::Hidden
        );
        assert_eq!(
            classify_metal_present_outcome(true, false, false),
            PresentOutcome::Retry
        );

        // Non-blocking Metal slot preflight avoids main-thread `waitUntilCompleted()` on live
        // surface presents without persistent uploads, while keeping blocking waits for offscreen
        // frames and persistent GPU uploads.
        assert_eq!(
            classify_metal_slot_preflight(MetalSlotStatus::Empty, true),
            MetalSlotPreflight::Ready
        );
        assert_eq!(
            classify_metal_slot_preflight(MetalSlotStatus::Finished, true),
            MetalSlotPreflight::Ready
        );
        assert_eq!(
            classify_metal_slot_preflight(MetalSlotStatus::Finished, false),
            MetalSlotPreflight::Ready
        );
        assert_eq!(
            classify_metal_slot_preflight(
                MetalSlotStatus::InFlight,
                should_skip_covered_encode(false, false, false, false),
            ),
            MetalSlotPreflight::DeferBusy
        );
        for (atlas, rec, glyph, comp) in [
            (true, false, false, false),
            (false, true, false, false),
            (false, false, true, false),
            (false, false, false, true),
        ] {
            assert_eq!(
                classify_metal_slot_preflight(
                    MetalSlotStatus::InFlight,
                    should_skip_covered_encode(atlas, rec, glyph, comp),
                ),
                MetalSlotPreflight::WaitBlocking
            );
        }
        assert_eq!(
            classify_metal_slot_preflight(MetalSlotStatus::InFlight, false),
            MetalSlotPreflight::WaitBlocking
        );

        // Max 2D texture limits by Metal GPU family (8192 legacy vs 16384 Apple3+/Mac2+).
        assert_eq!(metal_max_texture_dim_2d(false), 8_192);
        assert_eq!(metal_max_texture_dim_2d(true), 16_384);
        assert_eq!(
            morf_hal_core::validate_texture_extent_2d(0, 16, metal_max_texture_dim_2d(true)),
            Err(FfiError::InvalidDimensions {
                width: 0,
                height: 16
            })
        );
        assert_eq!(
            morf_hal_core::validate_texture_extent_2d(
                metal_max_texture_dim_2d(false) + 1,
                16,
                metal_max_texture_dim_2d(false)
            ),
            Err(FfiError::InvalidDimensions {
                width: 8_193,
                height: 16
            })
        );

        // Verify nil allocation OOM strings route to GpuErrorClass::OutOfMemory.
        for msg in [
            "Metal texture allocation failed (out of memory)",
            "Metal staging buffer allocation failed (out of memory)",
            "Metal persistent records buffer allocation failed (out of memory)",
            "Metal atlas chunk staging buffer allocation failed (out of memory)",
            "Metal readback staging buffer allocation failed (out of memory)",
        ] {
            assert_eq!(
                FfiError::Backend(msg).classify(),
                GpuErrorClass::OutOfMemory,
                "msg {msg}"
            );
        }
    }

    #[test]
    fn metal_pso_retries_without_binary_archive_quarantines_and_classifies_permanent_failure() {
        use morf_hal_core::resilience::{GpuErrorClass, GpuRecoveryAction, PresentationPolicy};

        // 1. Archive-assisted creation fails, archive-free retry succeeds -> archive is cleared,
        //    corrupt on-disk cache file is deleted, and session quarantine flag latches so
        //    subsequent calls never pass an archive.
        let cache_file = std::env::temp_dir().join(format!(
            "morf-metal-quarantine-test-{}.metallib-cache",
            std::process::id()
        ));
        std::fs::write(&cache_file, b"corrupt-archive").expect("write mock archive file");
        assert!(cache_file.exists());
        let quarantined = AtomicBool::new(false);
        let mut archive = Some("poisoned-archive");
        let mut seen_archives = Vec::new();
        let mut failures = 0usize;
        let (pso, outcome) = build_pso_with_archive_fallback(
            &mut archive,
            Some(cache_file.as_path()),
            &quarantined,
            |arch| {
                seen_archives.push(arch.copied());
                if arch.is_some() {
                    Err("binary archive incompatible")
                } else {
                    Ok("compiled-pso")
                }
            },
            |_| failures += 1,
        )
        .expect("archive-free retry must succeed");
        assert_eq!(pso, "compiled-pso");
        assert_eq!(
            outcome,
            PsoArchiveOutcome::BuiltWithoutArchive { quarantined: true }
        );
        assert_eq!(seen_archives, vec![Some("poisoned-archive"), None]);
        assert_eq!(failures, 1);
        assert!(archive.is_none(), "archive must be dropped after fallback");
        assert!(
            quarantined.load(Ordering::Acquire),
            "session quarantine flag must latch after archive recovery"
        );
        assert!(
            !cache_file.exists(),
            "quarantining a bad Metal binary archive must delete the corrupt file on disk"
        );

        // Subsequent surface with a fresh archive option must skip it immediately when quarantined.
        let mut next_archive = Some("fresh-archive");
        seen_archives.clear();
        let (_, outcome2) = build_pso_with_archive_fallback(
            &mut next_archive,
            None,
            &quarantined,
            |arch| {
                seen_archives.push(arch.copied());
                Ok::<_, &str>("pso-2")
            },
            |_| panic!("quarantined session must not attempt binary archive"),
        )
        .expect("quarantined build must succeed directly without archive");
        assert_eq!(
            outcome2,
            PsoArchiveOutcome::BuiltWithoutArchive { quarantined: false }
        );
        assert_eq!(seen_archives, vec![None]);
        assert!(next_archive.is_none());

        // 2. When archive-free creation STILL fails, error carries domain+code and classifies as
        //    GpuErrorClass::Permanent -> immediate RetireToCpuFallback (never RetryAfterBackoff).
        let unquarantined = AtomicBool::new(false);
        let mut arch3 = Some("arch-3");
        let err = build_pso_with_archive_fallback::<(), _, FfiError>(
            &mut arch3,
            None,
            &unquarantined,
            |_| {
                Err(FfiError::PipelineCreationFailed {
                    backend: "Metal",
                    domain: classify_ns_error_domain("MTLLibraryErrorDomain"),
                    code: 3,
                })
            },
            |_| {},
        )
        .expect_err("both archive and archive-free failure must error");
        assert!(arch3.is_none());
        let formatted = format!("{err}");
        assert!(
            formatted.contains("MTLLibraryErrorDomain") && formatted.contains("code: 3"),
            "error string must include NSError domain and code; got {formatted}"
        );
        assert_eq!(err.classify(), GpuErrorClass::Permanent);
        assert_eq!(
            PresentationPolicy::recovery_action(err.classify(), 0, 3),
            GpuRecoveryAction::RetireToCpuFallback
        );
        assert_eq!(
            FfiError::Backend("Metal pipeline creation failed").classify(),
            GpuErrorClass::Permanent
        );
    }

    #[test]
    fn select_preferred_metal_device_prefers_attached_builtin_integrated_gpu() {
        assert_eq!(select_preferred_metal_device_index(&[]), None);

        let dgpu = MetalDeviceCandidate {
            low_power: false,
            headless: false,
            removable: false,
        };
        let igpu = MetalDeviceCandidate {
            low_power: true,
            headless: false,
            removable: false,
        };
        let egpu = MetalDeviceCandidate {
            low_power: false,
            headless: false,
            removable: true,
        };
        let headless_igpu = MetalDeviceCandidate {
            low_power: true,
            headless: true,
            removable: false,
        };

        // Dual-GPU Intel MacBook Pro: dGPU listed first, iGPU listed second -> picks iGPU.
        assert_eq!(select_preferred_metal_device_index(&[dgpu, igpu]), Some(1));
        assert_eq!(select_preferred_metal_device_index(&[igpu, dgpu]), Some(0));

        // Attached built-in dGPU beats removable eGPU and headless iGPU.
        assert_eq!(
            select_preferred_metal_device_index(&[headless_igpu, egpu, dgpu]),
            Some(2)
        );
        // Removable attached eGPU beats headless GPU.
        assert_eq!(
            select_preferred_metal_device_index(&[headless_igpu, egpu]),
            Some(1)
        );
        // Headless-only host still selects the headless GPU rather than failing.
        assert_eq!(
            select_preferred_metal_device_index(&[headless_igpu]),
            Some(0)
        );
    }

    #[test]
    fn atlas_staging_floor_is_2mib_and_chunks_oversized_uploads_with_stride() {
        use morf_hal_core::atlas::{AtlasFormat, AtlasTextureId};

        assert_eq!(ATLAS_STAGING_BYTES, 2 << 20);
        assert_eq!(max_atlas_slot_bytes_for_device(256 << 20), 64 << 20);

        // Simulate a padded 16x10 RGBA8 upload (row_bytes = 64, stride = 80) with a 192-byte chunk budget
        // (3 rows per chunk -> bands of 3, 3, 3, 1 rows).
        let desc = AtlasTextureDesc {
            id: AtlasTextureId(7),
            width: 32,
            height: 32,
            format: AtlasFormat::Rgba8Unorm,
            storage: false,
        };
        let rect = AtlasUploadRect {
            x: 4,
            y: 10,
            width: 16,
            height: 10,
        };
        let row_bytes = 16 * 4;
        let stride = 80usize;
        let mut src = vec![0xEEu8; stride * 10];
        for r in 0..10usize {
            for c in 0..row_bytes {
                src[r * stride + c] = ((r * 31 + c) & 0xFF) as u8;
            }
        }
        let up = AtlasUploadDesc {
            texture: AtlasTextureId(7),
            rect,
            format: AtlasFormat::Rgba8Unorm,
            bytes: &src,
            bytes_per_row: stride as u32,
        };

        let chunks: Vec<_> = AtlasRowChunks::try_new(rect, row_bytes, row_bytes * 3)
            .expect("valid chunking")
            .collect();
        assert_eq!(chunks.len(), 4);
        assert_eq!(
            chunks
                .iter()
                .map(|c| (c.row_offset, c.rect.y, c.rect.height, c.staged_bytes))
                .collect::<Vec<_>>(),
            vec![
                (0, 10, 3, 3 * row_bytes),
                (3, 13, 3, 3 * row_bytes),
                (6, 16, 3, 3 * row_bytes),
                (9, 19, 1, row_bytes),
            ]
        );

        let mut reconstructed = Vec::new();
        for chunk in chunks {
            let mut buf = vec![0u8; chunk.staged_bytes];
            // SAFETY: `buf` owns `chunk.staged_bytes` writable bytes.
            let written = unsafe {
                stage_atlas_chunk_rows(buf.as_mut_ptr(), row_bytes, &up, &desc, chunk)
                    .expect("chunk stage")
            };
            assert_eq!(written, chunk.staged_bytes);
            reconstructed.extend_from_slice(&buf);
        }
        assert_eq!(reconstructed.len(), 10 * row_bytes);
        for r in 0..10usize {
            assert_eq!(
                &reconstructed[r * row_bytes..(r + 1) * row_bytes],
                &src[r * stride..r * stride + row_bytes],
                "row {r} mismatch"
            );
        }

        // Single row exceeding max_chunk_bytes returns AtlasStagingFull.
        assert_eq!(
            AtlasRowChunks::try_new(rect, row_bytes, row_bytes - 1).unwrap_err(),
            FfiError::AtlasStagingFull {
                required: row_bytes,
                capacity: row_bytes - 1,
            }
        );

        // 256 MiB Intel Mac chunking of a 100 MiB upload (64 MiB budget -> 2 chunks).
        let big_rect = AtlasUploadRect {
            x: 0,
            y: 0,
            width: 4096,
            height: 6400,
        };
        let big_chunks: Vec<_> = AtlasRowChunks::try_new(
            big_rect,
            4096 * 4,
            max_atlas_slot_bytes_for_device(256 << 20),
        )
        .expect("100 MiB upload chunks cleanly on 256 MiB Mac")
        .collect();
        assert_eq!(big_chunks.len(), 2);
        assert_eq!(big_chunks[0].rect.height, 4096);
        assert_eq!(big_chunks[1].rect.height, 2304);
        assert!(big_chunks.iter().all(|c| c.staged_bytes <= (64 << 20)));
    }

    #[test]
    fn active_encoder_drop_guard_ends_exactly_once_on_normal_and_error_paths() {
        struct MockEnc(Arc<AtomicUsize>);
        impl CommandEncoderLifecycle for MockEnc {
            fn end_encoding(&self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let ended = Arc::new(AtomicUsize::new(0));
        {
            let enc = ActiveEncoder::new(MockEnc(ended.clone()));
            enc.end();
        }
        assert_eq!(
            ended.load(Ordering::SeqCst),
            1,
            "explicit end() must not double-end on Drop"
        );

        fn fail_mid_pass(ended: Arc<AtomicUsize>) -> Result<(), FfiError> {
            let _enc = ActiveEncoder::new(MockEnc(ended));
            Err::<(), FfiError>(FfiError::Backend("mid-pass failure"))?;
            Ok(())
        }

        let ended_err = Arc::new(AtomicUsize::new(0));
        let res = fail_mid_pass(ended_err.clone());
        assert!(res.is_err());
        assert_eq!(
            ended_err.load(Ordering::SeqCst),
            1,
            "early ? return must endEncoding exactly once via Drop"
        );
    }

    #[test]
    fn stable_metal_fingerprint_and_cache_key_avoid_registry_id_and_include_osversion() {
        use morf_hal_core::resilience::DriverFingerprint;

        let dev_id_a = stable_metal_device_id("Intel(R) UHD Graphics 630", "Mac2", true, false);
        let dev_id_b = stable_metal_device_id("Intel(R) UHD Graphics 630", "Mac2", true, false);
        assert_eq!(dev_id_a, dev_id_b);
        assert_ne!(dev_id_a, 0);

        let adapter_name = "Intel(R) UHD Graphics 630";
        let ver_old = format_metal_driver_version("Metal Mac2 (Integrated)", Some("23F79"));
        let ver_new = format_metal_driver_version("Metal Mac2 (Integrated)", Some("24D70"));
        let ver_no_os = format_metal_driver_version("Metal Mac2 (Integrated)", None);
        assert_eq!(ver_old, "Metal Mac2 (Integrated) [macOS 23F79]");
        assert_eq!(ver_no_os, "Metal Mac2 (Integrated)");

        // Runtime `GpuPresenter::driver_fingerprint()` appends `({adapter_name})` to
        // `adapter_driver_version()`. Verify `format_metal_probe_driver_version` produces the
        // exact same `DriverFingerprint` string as runtime so retired reprobe matches identically.
        let runtime_style = |ver: &str, name: &str| {
            if !ver.is_empty() && !name.is_empty() && ver != name {
                format!("{ver} ({name})")
            } else if !ver.is_empty() {
                ver.to_owned()
            } else {
                name.to_owned()
            }
        };
        assert_eq!(
            format_metal_probe_driver_version(&ver_old, adapter_name),
            runtime_style(&ver_old, adapter_name),
            "probed Metal DriverFingerprint must match runtime GpuPresenter::driver_fingerprint()"
        );
        assert_eq!(
            format_metal_probe_driver_version(&ver_no_os, adapter_name),
            runtime_style(&ver_no_os, adapter_name),
        );

        let fp_old = DriverFingerprint {
            backend: String::from("metal"),
            vendor_id: 0x106B,
            device_id: dev_id_a,
            driver_version: format_metal_probe_driver_version(&ver_old, adapter_name),
        };
        let fp_new = DriverFingerprint {
            backend: String::from("metal"),
            vendor_id: 0x106B,
            device_id: dev_id_a,
            driver_version: format_metal_probe_driver_version(&ver_new, adapter_name),
        };
        assert!(fp_old.is_hardware_identified());
        assert!(fp_old.driver_version.contains("23F79"));
        assert!(fp_new.driver_version.contains("24D70"));
        assert_eq!(
            fp_old.driver_version,
            "Metal Mac2 (Integrated) [macOS 23F79] (Intel(R) UHD Graphics 630)"
        );
        assert_ne!(
            fp_old.key(),
            fp_new.key(),
            "macOS kern.osversion update must rotate DriverFingerprint key to clear .tripped sentinels"
        );

        let key_old = metal_pipeline_cache_key(
            "Intel(R) UHD Graphics 630",
            "Mac2",
            true,
            false,
            Some("23F79"),
        );
        let key_same = metal_pipeline_cache_key(
            "Intel(R) UHD Graphics 630",
            "Mac2",
            true,
            false,
            Some("23F79"),
        );
        let key_new = metal_pipeline_cache_key(
            "Intel(R) UHD Graphics 630",
            "Mac2",
            true,
            false,
            Some("24D70"),
        );
        assert_eq!(key_old, key_same);
        assert_ne!(key_old, key_new);
    }

    #[test]
    fn compute_workgroup_limits_and_occlusion_and_scale_sync_helpers() {
        assert_eq!(
            compute_workgroup_limits(512, 512, 512),
            ([512, 512, 512], 512)
        );
        assert_eq!(
            compute_workgroup_limits(1024, 1024, 64),
            ([1024, 1024, 64], 1024)
        );
        assert_eq!(compute_workgroup_limits(0, 0, 0), ([1, 1, 1], 1));

        assert!(!should_request_drawable(true));
        assert!(should_request_drawable(false));

        // Occluded/nil-drawable frames may only skip encoding when all 4 persistent upload queues
        // are empty; otherwise they must fall through with drawable=None so GPU uploads commit.
        assert!(should_skip_covered_encode(false, false, false, false));
        assert!(!should_skip_covered_encode(true, false, false, false));
        assert!(!should_skip_covered_encode(false, true, false, false));
        assert!(!should_skip_covered_encode(false, false, true, false));
        assert!(!should_skip_covered_encode(false, false, false, true));
        assert!(!should_skip_covered_encode(true, true, true, true));

        // Covered-skip latch: arms on skipped covered frame, forces full redraw via both
        // `keeps_target` (false) and `requires_full_frame` (true for partial damage), stays
        // armed across repeated covered skips or partial commits, and clears once a full draw
        // commits into the persistent target.
        let mut latch = CoveredSkipLatch::new();
        assert!(!latch.is_stale());
        assert!(latch.keeps_target(true));
        assert!(!latch.keeps_target(false));
        assert!(!latch.requires_full_frame(true));
        assert!(!latch.requires_full_frame(false));

        latch.mark_skipped();
        assert!(latch.is_stale());
        assert!(!latch.keeps_target(true));
        assert!(latch.requires_full_frame(true));
        assert!(!latch.requires_full_frame(false));

        // Partial draw cannot clear the latch; full committed draw clears it.
        latch.on_committed_draw(false);
        assert!(latch.is_stale());
        assert!(!latch.keeps_target(true));

        latch.on_committed_draw(true);
        assert!(!latch.is_stale());
        assert!(latch.keeps_target(true));
        assert!(!latch.requires_full_frame(true));

        assert!(should_sync_layer_scale(1.0, 2.0));
        assert!(!should_sync_layer_scale(2.0, 2.0));
        assert!(!should_sync_layer_scale(2.0, 0.0));
        assert!(!should_sync_layer_scale(2.0, f64::NAN));

        assert!(!should_sync_drawable_size(800.0, 600.0, [800, 600]));
        assert!(should_sync_drawable_size(800.0, 600.0, [802, 600]));
        assert!(should_sync_drawable_size(f64::NAN, 600.0, [800, 600]));

        // ScopedColorSpace releases non-null handles exactly once on drop and returns None for null.
        let released = std::cell::RefCell::new(Vec::new());
        assert!(
            ScopedColorSpace::from_raw(core::ptr::null_mut(), |p| released.borrow_mut().push(p))
                .is_none()
        );
        assert!(released.borrow().is_empty());
        let mut dummy = 42u8;
        let ptr = (&mut dummy as *mut u8).cast::<CGColorSpace>();
        {
            let guard = ScopedColorSpace::from_raw(ptr, |p| released.borrow_mut().push(p))
                .expect("non-null colorspace handle");
            assert_eq!(guard.as_ptr(), ptr.cast_const());
            assert!(released.borrow().is_empty());
        }
        assert_eq!(*released.borrow(), vec![ptr]);
    }

    #[cfg(all(target_os = "macos", feature = "metal-ffi"))]
    #[test]
    fn cg_colorspace_ref_encoding_matches_coregraphics() {
        use objc2::encode::{Encode, Encoding};
        assert_eq!(
            <*const CGColorSpace as Encode>::ENCODING,
            Encoding::Pointer(&Encoding::Struct("CGColorSpace", &[]))
        );
    }

    #[test]
    fn present_uv_scale_is_one_to_one_and_clear_encoding_matches_post_shader() {
        let exact = present_uv_scale([300, 200], [512, 256], [300, 200]);
        let wider = present_uv_scale([300, 200], [512, 256], [420, 200]);
        let smaller = present_uv_scale([300, 200], [512, 256], [240, 160]);
        assert!((exact[0] - 1.0 / 512.0).abs() < 1e-7);
        assert!((exact[1] - 1.0 / 256.0).abs() < 1e-7);
        assert_eq!(
            wider, exact,
            "wider drawable must sample 1:1 without stretch"
        );
        assert_eq!(
            smaller, exact,
            "smaller drawable must crop 1:1 without stretch"
        );
        assert_eq!(present_uv_scale([64, 64], [0, 0], [64, 64]), [1.0, 1.0]);

        let cfg = morf_hal_core::PresentConfig {
            exposure: 2.0,
            ..morf_hal_core::PresentConfig::default()
        };
        let shoulder: f32 = 0.95 + 0.05 * (1.0 / 1.05);
        let unorm_premul = encode_clear_for_metal_output([0.4875, 0.1, 0.0, 0.5], cfg, false, true);
        let srgb_r = 1.055 * shoulder.powf(1.0 / 2.4) - 0.055;
        let srgb_g = 1.055 * 0.4f32.powf(1.0 / 2.4) - 0.055;
        assert!((unorm_premul[0] - srgb_r * 0.5).abs() < 1e-6);
        assert!((unorm_premul[1] - srgb_g * 0.5).abs() < 1e-6);
        assert_eq!(unorm_premul[2], 0.0);
        assert_eq!(unorm_premul[3], 0.5);

        let srgb_hw = encode_clear_for_metal_output([0.4875, 0.1, 0.0, 0.5], cfg, true, false);
        assert!((srgb_hw[0] - shoulder).abs() < 1e-6);
        assert!((srgb_hw[1] - 0.4).abs() < 1e-6);
        assert_eq!(srgb_hw[3], 0.5);

        // Bloom pyramid dimensions follow `viewport` strictly in BOTH drawable mismatch directions
        // (`present_ext > viewport` and `present_ext < viewport`), while the final present pass
        // keeps `present_ext`.
        let vp = [300, 200];
        let allocated_bloom = bloom_pyramid_dims(vp);
        assert_eq!(allocated_bloom, [[150, 100], [75, 50], [37, 25]]);
        for mismatched_ext in [[480, 320], [180, 120]] {
            let (pass_bloom, present_dim) = bloom_and_present_dims(vp, mismatched_ext);
            assert_eq!(present_dim, mismatched_ext);
            assert_eq!(pass_bloom, allocated_bloom);
            assert_ne!(bloom_pyramid_dims(mismatched_ext), allocated_bloom);
            for (&pass_dim, &alloc_dim) in pass_bloom.iter().zip(&allocated_bloom) {
                assert!(pass_dim[0] <= alloc_dim[0] && pass_dim[1] <= alloc_dim[1]);
            }
        }
    }

    #[test]
    fn metal_frame_error_claim_both_arrival_orders_and_in_flight_drawable_cap() {
        // M05 Order 1: synchronous `wait_slot` observes the failed CB first -> claims ownership,
        // so the delayed `addCompletedHandler:` becomes a no-op and never triggers double recovery.
        let state = AsyncCbErrorState::new();
        let claim_sync_first = FrameErrorClaim::new();
        assert!(claim_sync_first.try_claim(), "wait_slot wins first claim");
        assert!(
            !record_async_cb_error_once(&claim_sync_first, &state, 5, 101, || (
                "MTLCommandBufferErrorDomain",
                2
            )),
            "late async handler must lose claim and skip recording"
        );
        assert!(!state.has_error());
        assert!(state.take().is_none());

        // M05 Order 2: async `addCompletedHandler:` observes the failed CB first -> records once,
        // and `wait_slot`'s claim returns false so it never double-reports the same frame.
        let claim_async_first = FrameErrorClaim::new();
        assert!(
            record_async_cb_error_once(&claim_async_first, &state, 5, 102, || (
                "MTLCommandBufferErrorDomain",
                4
            )),
            "async handler wins first claim"
        );
        assert!(
            !claim_async_first.try_claim(),
            "late wait_slot must lose claim and not double-report"
        );
        let snap = state.take().expect("async error delivered once");
        assert_eq!(snap.frame_no, 102);
        assert_eq!(snap.error_code, 4);
        assert!(state.take().is_none());

        // M05 Overflow: if frames N and N+1 both fail asynchronously before a drain, frame N+1
        // finds the single async-error slot full and MUST release its claim so `wait_slot` can
        // still surface frame N+1 instead of swallowing it.
        let claim_n = FrameErrorClaim::new();
        let claim_n1 = FrameErrorClaim::new();
        assert!(record_async_cb_error_once(&claim_n, &state, 5, 201, || (
            "MTLCommandBufferErrorDomain",
            2
        )));
        assert!(
            !record_async_cb_error_once(&claim_n1, &state, 5, 202, || (
                "MTLCommandBufferErrorDomain",
                4
            )),
            "occupied slot must reject frame N+1 async store"
        );
        assert!(
            claim_n1.try_claim(),
            "released frame N+1 claim must still be claimable by synchronous wait_slot"
        );
        let snap_n = state.take().expect("frame N async error intact");
        assert_eq!(snap_n.frame_no, 201);
        assert!(state.take().is_none());

        // M03: In-flight drawable cap blocks `nextDrawable()` once 3 drawables are live,
        // releases cleanly on early-return drop, and releases once on completion after disarm.
        let counter = Arc::new(AtomicUsize::new(0));
        let g1 = InFlightDrawableGuard::try_acquire(&counter, 3).expect("slot 1");
        let g2 = InFlightDrawableGuard::try_acquire(&counter, 3).expect("slot 2");
        let g3 = InFlightDrawableGuard::try_acquire(&counter, 3).expect("slot 3");
        assert_eq!(counter.load(Ordering::Acquire), 3);
        assert!(
            InFlightDrawableGuard::try_acquire(&counter, 3).is_none(),
            "4th drawable must return Busy instead of blocking in nextDrawable()"
        );
        // Early return / error before commit drops guard and frees the slot cleanly.
        drop(g3);
        assert_eq!(counter.load(Ordering::Acquire), 2);
        let g3_retry = InFlightDrawableGuard::try_acquire(&counter, 3).expect("re-acquired");
        assert_eq!(counter.load(Ordering::Acquire), 3);
        // Committed CB disarms guard; completion handler decrements once.
        g1.disarm();
        g2.disarm();
        g3_retry.disarm();
        assert_eq!(counter.load(Ordering::Acquire), 3);
        decrement_in_flight_drawables(&counter);
        decrement_in_flight_drawables(&counter);
        decrement_in_flight_drawables(&counter);
        decrement_in_flight_drawables(&counter); // saturating floor at 0
        assert_eq!(counter.load(Ordering::Acquire), 0);
    }

    #[test]
    fn framebuffer_only_swapchain_always_presents_via_render_pass_and_preserves_ldr_hdr_semantics()
    {
        const {
            assert!(
                METAL_LAYER_FRAMEBUFFER_ONLY,
                "CAMetalLayer must enable framebufferOnly = true for Apple Silicon AFBC & direct scanout"
            );
        }

        let vp = [800, 600];
        let same = [800, 600];
        let larger = [960, 720];
        let smaller = [640, 480];

        // Live CAMetalLayer drawables (`framebufferOnly = true`) MUST NEVER use blit copy,
        // regardless of LDR/HDR or extent match/mismatch.
        for ext in [same, larger, smaller] {
            assert_eq!(
                select_metal_present_path(true, ext, vp, true),
                MetalPresentPath::RenderPassLdrCopy,
                "LDR swapchain drawable must present via render pass (never blit) for ext {ext:?}"
            );
            assert_eq!(
                select_metal_present_path(false, ext, vp, true),
                MetalPresentPath::RenderPassHdrPost,
                "HDR/transparent swapchain drawable must present via post render pass for ext {ext:?}"
            );
        }

        // Non-drawable offscreen targets may still blit on exact LDR extent match, while HDR and
        // mismatched extents route through their respective render passes.
        assert_eq!(
            select_metal_present_path(true, same, vp, false),
            MetalPresentPath::OffscreenBlitCopy
        );
        assert_eq!(
            select_metal_present_path(true, larger, vp, false),
            MetalPresentPath::RenderPassLdrCopy
        );
        assert_eq!(
            select_metal_present_path(false, same, vp, false),
            MetalPresentPath::RenderPassHdrPost
        );

        // LDR copy push selects `post_fs` mode 4 (exact 1:1 texel read bounded to `viewport`,
        // zero tonemap shoulder, zero double-dither).
        let push = ldr_present_push(vp);
        assert_eq!(push, [800.0, 600.0, 4.0, 0.0, 0.0, 0.0, 0.0, 0.0]);

        // Direct LDR clear color encoding preserves linear values on hardware sRGB attachments
        // (and applies sRGB encoding only on UNORM attachments), without HDR shoulder compression.
        let white_srgb_hw = encode_clear_for_metal_ldr_output([1.0, 1.0, 1.0, 1.0], true);
        assert_eq!(white_srgb_hw, [1.0, 1.0, 1.0, 1.0]);
        let mid_srgb_hw = encode_clear_for_metal_ldr_output([0.25, 0.5, 0.75, 1.0], true);
        assert_eq!(mid_srgb_hw, [0.25, 0.5, 0.75, 1.0]);
        let mid_unorm = encode_clear_for_metal_ldr_output([0.25, 0.5, 0.75, 1.0], false);
        assert!(mid_unorm[0] > 0.5 && mid_unorm[1] > 0.7 && mid_unorm[2] > 0.85);
        assert_eq!(mid_unorm[3], 1.0);

        // J07: Partial-damage Mode-4 copy uses MTLLoadActionLoad ONLY when DrawableTracker +
        // PresentAges confirm the drawable texture matches a previously presented frame; unseen
        // or evicted drawables fall back to full-frame copy (`load == false`, DontCare).
        let mut tracker = DrawableTracker::default();
        let mut ages = morf_hal_core::ffi::PresentAges::default();
        ages.reset(4, vp);

        // First presentation on unseen drawable 0x1000: full-frame copy (`load == false`).
        let (slot0, evicted0) = tracker.slot_for(0x1000);
        assert!(!evicted0);
        let first_area = ages.present(slot0, Some([10, 10, 64, 64]));
        assert_eq!(first_area, [0, 0, vp[0], vp[1]]);
        assert!(!ldr_present_uses_load_action(first_area, vp, &[]));
        assert_eq!(
            ages.commit_outcome(PresentOutcome::Shown),
            PresentOutcome::Shown
        );

        // Subsequent presentation on the SAME drawable 0x1000 with partial damage -> `load == true`.
        let (slot0_again, evicted0_again) = tracker.slot_for(0x1000);
        assert_eq!(slot0_again, slot0);
        assert!(!evicted0_again);
        let partial_area = ages.present(slot0_again, Some([10, 10, 64, 64]));
        assert_eq!(partial_area, [10, 10, 64, 64]);
        assert!(ldr_present_uses_load_action(partial_area, vp, &[]));
        assert!(ldr_present_uses_load_action(
            [0, 0, vp[0], vp[1]],
            vp,
            &[[10, 10, 64, 64]]
        ));
        assert_eq!(
            ages.commit_outcome(PresentOutcome::Shown),
            PresentOutcome::Shown
        );

        // New unseen drawable 0x2000 -> full-frame copy (`load == false`).
        let (slot1, evicted1) = tracker.slot_for(0x2000);
        assert!(!evicted1);
        let unseen_area = ages.present(slot1, Some([10, 10, 64, 64]));
        assert_eq!(unseen_area, [0, 0, vp[0], vp[1]]);
        assert!(!ldr_present_uses_load_action(unseen_area, vp, &[]));

        // Evicting a tracked slot (5th distinct drawable address) invalidates ages -> full-frame copy.
        let _ = tracker.slot_for(0x3000);
        let _ = tracker.slot_for(0x4000);
        let (slot_evicted, evicted) = tracker.slot_for(0x5000);
        assert!(evicted);
        ages.invalidate();
        let evicted_area = ages.present(slot_evicted, Some([10, 10, 64, 64]));
        assert_eq!(evicted_area, [0, 0, vp[0], vp[1]]);
        assert!(!ldr_present_uses_load_action(evicted_area, vp, &[]));
    }

    #[test]
    fn r2_01_auxiliary_clear_error_never_retires_render_slots_or_advances_frame_completion() {
        let error_state = AsyncCbErrorState::new();
        let aux_device_lost = AtomicBool::new(false);
        let clear_flag = AsyncClearFlag::new();

        // Successful auxiliary completion leaves flag and error state untouched.
        assert!(!handle_aux_clear_completion(
            4, // Completed
            4,
            &clear_flag.clone_arc(),
            &error_state,
            &aux_device_lost,
            || ("MTLCommandBufferErrorDomain", 0),
        ));
        assert!(!clear_flag.is_failed());
        assert!(!error_state.has_error());

        // Failed auxiliary clear records a distinct auxiliary error (render_frame_no == None).
        assert!(handle_aux_clear_completion(
            5, // Error
            4,
            &clear_flag.clone_arc(),
            &error_state,
            &aux_device_lost,
            || ("MTLCommandBufferErrorDomain", 2), // Timeout (transient)
        ));
        assert!(clear_flag.is_failed());
        assert!(!aux_device_lost.load(Ordering::Acquire));

        // Synchronous `wait_slot` clearing render frame 0 or frame 5 MUST NOT erase the aux error.
        error_state.clear_if_frame(0);
        error_state.clear_if_frame(5);
        assert!(error_state.has_error());

        let snap = error_state.take().expect("auxiliary error recorded");
        assert!(snap.is_auxiliary);
        assert_eq!(snap.render_frame_no(), None);

        // Simulated render slots (frames 0, 4, 5, 6) MUST NOT be retired by an auxiliary error.
        let mut slots = [(0u64, true), (4, true), (5, true), (6, true)];
        let mut done = 3u64;
        for (slot_frame, active) in &mut slots {
            if retire_matching_render_slot(&snap, *slot_frame) {
                *active = false;
                done = done.max(*slot_frame);
            }
        }
        assert!(
            slots.iter().all(|(_, active)| *active),
            "auxiliary clear error must NEVER retire any render slot"
        );
        assert_eq!(done, 3, "auxiliary clear error must NEVER advance `done`");

        // By contrast, a render-frame error DOES retire its exact matching slot.
        assert!(error_state.record_error(5, 2, 5, "MTLCommandBufferErrorDomain"));
        let render_snap = error_state.take().expect("render error recorded");
        assert_eq!(render_snap.render_frame_no(), Some(5));
        for (slot_frame, active) in &mut slots {
            if retire_matching_render_slot(&render_snap, *slot_frame) {
                *active = false;
                done = done.max(*slot_frame);
            }
        }
        assert!(slots[0].1 && slots[1].1 && !slots[2].1 && slots[3].1);
        assert_eq!(done, 5);
    }

    #[test]
    fn j12_async_clear_completion_error_invalidates_cached_dummy_texture_and_tracks_device_loss() {
        let error_state = AsyncCbErrorState::new();
        let aux_device_lost = AtomicBool::new(false);
        let mut cached: AsyncClearedTex<Box<&'static str>> = AsyncClearedTex::default();

        // 1. Non-device-loss completion error (e.g., transient Timeout = 2) MUST still invalidate
        //    the cached dummy texture so the next frame drops and re-initializes it.
        let flag1 = AsyncClearFlag::new();
        cached.insert(Box::new("dummy_v1"), flag1.clone());
        assert!(!cached.invalidate_if_failed());
        assert_eq!(cached.as_deref(), Some(&"dummy_v1"));

        let _ = handle_aux_clear_completion(
            5, // Error
            4, // Completed
            &flag1.clone_arc(),
            &error_state,
            &aux_device_lost,
            || ("MTLCommandBufferErrorDomain", 2),
        );
        assert!(flag1.is_failed());
        assert!(!aux_device_lost.load(Ordering::Acquire));
        assert!(
            cached.invalidate_if_failed(),
            "cached texture must be dropped on non-device-loss async clear error"
        );
        assert!(!cached.is_present());
        assert!(error_state.take().is_some());

        // 2. Any non-Completed status (even non-Error status like NotEnqueued = 0) invalidates
        //    the cached texture, and a DeviceLost error (code 7 = Blacklisted / 1 = Internal)
        //    latches `aux_device_lost` even when `error_state` is already occupied.
        let flag2 = AsyncClearFlag::new();
        cached.insert(Box::new("dummy_v2"), flag2.clone());
        assert!(error_state.record_error(5, 2, 10, "MTLCommandBufferErrorDomain"));
        let recorded = handle_aux_clear_completion(
            5,
            4,
            &flag2.clone_arc(),
            &error_state,
            &aux_device_lost,
            || ("MTLCommandBufferErrorDomain", MTL_CB_ERROR_DEVICE_REMOVED),
        );
        assert!(
            !recorded,
            "occupied error_state preserves earlier frame error"
        );
        assert!(flag2.is_failed());
        assert!(
            aux_device_lost.load(Ordering::Acquire),
            "device-loss flag must latch even if AsyncCbErrorState was already occupied"
        );
        assert!(cached.invalidate_if_failed());
        assert!(!cached.is_present());
    }

    #[test]
    fn placeholder_view_stays_hidden_without_poisoning_has_been_visible_and_recovers_on_resize() {
        let has_been_visible = AtomicBool::new(false);
        // 0×0 and 1×1 placeholder AU views must stay hidden without latching `has_been_visible`.
        assert!(is_placeholder_view_extent(0, 0));
        assert!(is_placeholder_view_extent(1, 480));
        assert!(is_placeholder_view_extent(920, 1));
        assert!(!is_placeholder_view_extent(2, 2));
        assert!(metal_surface_is_hidden_or_placeholder(
            false,
            true,
            NS_WINDOW_OCCLUSION_STATE_VISIBLE,
            true,
            1,
            1,
            &has_been_visible,
        ));
        assert!(
            !has_been_visible.load(Ordering::Acquire),
            "placeholder view must not latch has_been_visible"
        );
        // Detached remote AU view (`has_window == false`) stays hidden.
        assert!(metal_surface_is_hidden_or_placeholder(
            false,
            false,
            0,
            true,
            920,
            480,
            &has_been_visible,
        ));
        // Once attached at real bounds inside an out-of-process AU host (even with occlusionState == 0),
        // presentation unlocks immediately.
        assert!(!metal_surface_is_hidden_or_placeholder(
            false,
            true,
            0,
            true,
            920,
            480,
            &has_been_visible,
        ));
    }

    #[test]
    fn post_pipe_needed_mask_defers_bloom_additive_pso_on_effect_only_frames() {
        assert_eq!(post_pipe_needed_mask(false, false), [false, false, false]);
        // Effect-only frame: needs replace (0) and src-over (2), skips bloom additive (1).
        assert_eq!(post_pipe_needed_mask(false, true), [true, false, true]);
        // Bloom-only frame: needs replace (0) and bloom additive (1), skips src-over (2).
        assert_eq!(post_pipe_needed_mask(true, false), [true, true, false]);
        // Both active: compiles all three.
        assert_eq!(post_pipe_needed_mask(true, true), [true, true, true]);
    }
}
