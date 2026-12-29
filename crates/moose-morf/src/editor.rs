#![forbid(unsafe_code)]
//! End-to-end drop-in plugin editor (`MorfEditor`) and audio<->UI [`Bridge`] / [`TypedBridge`].

use moose_core::diagnostics::{GpuErrorDetail, UiNeverVisibleDetail, WatchdogStage};
use moose_params::ParamIndex;
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use std::{cell::RefCell, panic::AssertUnwindSafe, rc::Rc};

use crate::diagnostics;
use crate::gpu_encode::{
    Fallback, GpuSceneEncoder, gradient_stops, scan_scene_gpu_requirements, scene_has_gpu_effects,
};
use crate::guard::CallbackGuard;
use morf_hal_native::resilience::{
    AdapterProbeInfo, CrashSentinel, DriverFingerprint, FileSentinelStore, GpuErrorClass,
    GpuRecoveryAction, HardwareRetryDecision, MemSentinelStore, PresentationPath,
    PresentationPolicy, ProbeError, SentinelStore,
};
use morf_hal_native::{
    AdapterFilter, AtlasTextureDesc, AtlasTextureId, FfiError, FrameDamage, GpuFrame,
    GpuFrameEffects, GpuPresenter, GpuSubmitError, HalStageHook, HalWatchdogStage, NativeSurface,
    PresentOutcome, RecordUpload, SurfaceVisibilitySnapshot, pending_glyph_curve_uploads,
    pending_ramp_atlas_uploads,
};
pub use morf_hal_native::{
    ComputeAccess, ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc,
    ComputeBufferId, ComputeBufferUpload, ComputeCapability, ComputeDispatch, ComputeOp,
    ComputePipelineDesc, ComputePipelineId, ComputeReceipt, GpuActiveBackend, GpuSubmitReceipt,
    PresentConfig,
};

use morf::{
    Button, Buttons, Color, Edit, FileDrag, Ime, Key, Look, Mods, Rect, Size, Ui, Vec2,
    host::{Driver, View},
    renderer::{Pixmap, SoftwareRenderer},
};
use morf_os::dnd::{DragCoordinator, DropData, InboundDropEvent};
use morf_os::{
    Backdrop, UserIntent, clamp_size_to_bounds,
    native_window::{
        NativeButton, NativeEvent, NativeImeEvent, NativeKey, NativeMods, NativeWindow,
        ParentWindow, RawSurfaceHandle, WakeHandle, WindowError, WindowOpenOptions,
    },
};

macro_rules! diag_call {
    ($self:expr, $method:ident($($arg:expr),* $(,)?)) => {
        if let Some(s) = &$self.diag_session {
            s.$method($($arg),*);
        } else {
            moose_core::diagnostics::$method($($arg),*);
        }
    };
}

fn gpu_backend_label(backend: GpuActiveBackend) -> &'static str {
    match backend {
        GpuActiveBackend::Vulkan => "Vulkan",
        GpuActiveBackend::Metal => "Metal",
        GpuActiveBackend::D3d11 => "D3D11",
        GpuActiveBackend::ParallelCpu => "ParallelCpu",
    }
}

/// Bridges fine-grained HAL watchdog stages onto `moose_core::diagnostics::HangProbe` without
/// coupling HAL crates to `moose-core`.
struct WatchdogStageHook(moose_core::diagnostics::HangProbe);

impl HalStageHook for WatchdogStageHook {
    fn run_in_stage(&self, stage: HalWatchdogStage, f: &mut dyn FnMut()) {
        let ws = match stage {
            HalWatchdogStage::NextDrawable => WatchdogStage::NextDrawable,
            HalWatchdogStage::WaitCompleted => WatchdogStage::WaitCompleted,
            HalWatchdogStage::ShaderCompile => WatchdogStage::ShaderCompile,
            HalWatchdogStage::PsoCreate => WatchdogStage::PsoCreate,
            HalWatchdogStage::Present => WatchdogStage::Present,
            HalWatchdogStage::Map => WatchdogStage::Map,
            HalWatchdogStage::FenceWait => WatchdogStage::FenceWait,
        };
        let _scope = self.0.enter_static_stage(ws);
        f();
    }
}

/// Shared editor-thread slot holding the active diagnostics session for a parent editor,
/// its [`EditorWindows`](crate::EditorWindows) handle, and all child popup windows.
#[derive(Debug, Default)]
pub(crate) struct DiagSessionSlot {
    session: Option<moose_core::diagnostics::SessionHandle>,
    /// True ONLY when `session` was explicitly bound via `bind_diagnostics_session` (or
    /// propagated from an explicitly bound parent/TLS scope), NEVER when implicitly captured
    /// from `moose_core::diagnostics::current_session()` (`PROCESS_ACTIVE_SESSION` fallback).
    explicit: bool,
    generation: u64,
}

impl DiagSessionSlot {
    pub(crate) fn new_implicit(session: Option<moose_core::diagnostics::SessionHandle>) -> Self {
        let generation = u64::from(session.is_some());
        Self {
            session,
            explicit: false,
            generation,
        }
    }

    pub(crate) fn new_explicit(session: moose_core::diagnostics::SessionHandle) -> Self {
        Self {
            session: Some(session),
            explicit: true,
            generation: 1,
        }
    }

    pub(crate) fn get(&self) -> Option<moose_core::diagnostics::SessionHandle> {
        self.session.clone()
    }

    pub(crate) fn explicit_get(&self) -> Option<moose_core::diagnostics::SessionHandle> {
        self.explicit.then(|| self.session.clone()).flatten()
    }

    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn set(&mut self, session: moose_core::diagnostics::SessionHandle) {
        self.session = Some(session);
        self.explicit = true;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn set_implicit(&mut self, session: moose_core::diagnostics::SessionHandle) {
        if !self.explicit {
            self.session = Some(session);
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

thread_local! {
    static EXPLICIT_DIAG_SESSION: RefCell<Option<moose_core::diagnostics::SessionHandle>> =
        const { RefCell::new(None) };
}

pub(crate) fn explicit_tls_diag_session() -> Option<moose_core::diagnostics::SessionHandle> {
    EXPLICIT_DIAG_SESSION.with(|slot| slot.borrow().clone())
}

/// Runs `f` with `session` bound as the thread-local active diagnostics session when `Some`,
/// WITHOUT marking it as an explicit `ui_health_v1` binding (prevents implicit
/// `PROCESS_ACTIVE_SESSION` promotion).
pub(crate) fn with_opt_diag_session<R>(
    session: Option<&moose_core::diagnostics::SessionHandle>,
    f: impl FnOnce() -> R,
) -> R {
    match session {
        Some(s) => moose_core::diagnostics::with_active_session(s, f),
        None => f(),
    }
}

/// Runs `f` with `session` explicitly bound for both `moose_core::diagnostics` and `ui_health_v1`.
pub(crate) fn with_explicit_ui_health_session<R>(
    session: Option<&moose_core::diagnostics::SessionHandle>,
    f: impl FnOnce() -> R,
) -> R {
    match session {
        Some(s) => {
            struct Restore(Option<moose_core::diagnostics::SessionHandle>);
            impl Drop for Restore {
                fn drop(&mut self) {
                    let prev = self.0.take();
                    EXPLICIT_DIAG_SESSION.with(|slot| {
                        *slot.borrow_mut() = prev;
                    });
                }
            }
            let prev = EXPLICIT_DIAG_SESSION.with(|slot| slot.borrow_mut().replace(s.clone()));
            let _restore = Restore(prev);
            moose_core::diagnostics::with_active_session(s, f)
        }
        None => f(),
    }
}

/// Runs `f` with the session currently stored in `slot` bound in TLS (releasing the `RefCell`
/// borrow before invoking `f` so nested or re-entrant updates never panic).
pub(crate) fn with_diag_session_slot<R>(
    slot: &Rc<RefCell<DiagSessionSlot>>,
    f: impl FnOnce() -> R,
) -> R {
    let session = slot.borrow().get();
    with_opt_diag_session(session.as_ref(), f)
}

/// Serializes unit tests that mutate the process-global `moose_core::diagnostics` active session
/// (`SessionGuard::begin_in`) so shared-process `cargo test` runs never race on `current_session()`.
#[cfg(test)]
pub(crate) static DIAG_SESSION_TEST_LOCK: Mutex<()> = Mutex::new(());

const UI_NEVER_VISIBLE_THRESHOLD: Duration = Duration::from_secs(5);

fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
fn physical_dim(logical: u32, scale: f64) -> u32 {
    ((logical as f64) * scale).round().max(1.0) as u32
}
fn logical_dim(phys: u32, scale: f64) -> u32 {
    ((phys as f64) / scale).round().max(1.0) as u32
}
fn clamp_scale(scale: f64, fallback: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        fallback
    }
}
fn linear_to_srgb_u8(v: f32) -> u8 {
    let c = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}
fn linear_rgba_to_srgb_rgba8(linear: [f32; 4]) -> [u8; 4] {
    let a = if linear[3].is_finite() {
        linear[3].clamp(0.0, 1.0)
    } else {
        0.0
    };
    [
        linear_to_srgb_u8(linear[0]),
        linear_to_srgb_u8(linear[1]),
        linear_to_srgb_u8(linear[2]),
        (a * 255.0 + 0.5) as u8,
    ]
}
fn sync_window_bg_color(
    window: &mut NativeWindow,
    cached: &mut Option<[u8; 4]>,
    linear_rgba: [f32; 4],
) {
    let srgb = linear_rgba_to_srgb_rgba8(linear_rgba);
    if *cached != Some(srgb) {
        *cached = Some(srgb);
        window.set_background_color(srgb);
    }
}

/// Converts a UI-layout IME caret rectangle into OS logical window coordinates (`LogicalRect`).
///
/// UI layout units equal `host_logical / zoom`, so multiplying by `zoom` maps back to host logical
/// window points. Every `morf-os` backend expects logical window points: X11 (`x11.rs`) and Win32
/// (`win32.rs`) multiply by OS DPI `scale` internally, while Wayland (`wayland.rs`) and AppKit
/// (`macos.rs`) consume logical surface/view points directly.
fn ime_to_logical_rect(ime: Option<(Vec2, Size)>, zoom: f32) -> Option<morf_os::LogicalRect> {
    let (pos, size) = ime?;
    let z = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    let (x, y) = (pos.x * z, pos.y * z);
    let (w, h) = ((size.w * z).max(1.0), (size.h * z).max(1.0));
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    Some(morf_os::LogicalRect::new(x, y, w, h))
}

#[derive(Debug)]
struct BridgeInner {
    params: Box<[AtomicU32]>,
    meters: Box<[AtomicU32]>,
    dirty: AtomicBool,
    wake: crate::plugin::WakeSlot,
}

/// Lock-free `Arc`-backed audio<->UI parameter and meter bridge.
#[derive(Debug, Clone)]
pub struct Bridge(Arc<BridgeInner>);

impl Bridge {
    #[must_use]
    pub fn new(param_count: usize, meter_count: usize) -> Self {
        let zeros = |n| {
            (0..n)
                .map(|_| AtomicU32::new(0))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        };
        Self(Arc::new(BridgeInner {
            params: zeros(param_count),
            meters: zeros(meter_count),
            dirty: AtomicBool::new(false),
            wake: crate::plugin::WakeSlot::new(),
        }))
    }

    /// Attaches an OS event-loop [`WakeHandle`] signaled whenever a parameter or meter changes.
    pub fn attach_wake(&self, handle: WakeHandle) {
        self.0.wake.set(Some(handle));
        if self.0.dirty.load(Ordering::Acquire) {
            self.0.wake.wake();
        }
    }

    fn store_slot(&self, slots: &[AtomicU32], idx: usize, val: f32) -> bool {
        if !val.is_finite() {
            return false;
        }
        let bits = (if val == 0.0 { 0.0 } else { val }).to_bits();
        if let Some(slot) = slots.get(idx)
            && slot.load(Ordering::Relaxed) != bits
            && slot.swap(bits, Ordering::AcqRel) != bits
        {
            self.0.dirty.store(true, Ordering::Release);
            self.0.wake.wake();
            return true;
        }
        false
    }

    pub fn set_param(&self, idx: usize, val: f32) {
        let _ = self.store_slot(&self.0.params, idx, val);
    }
    fn set_param_if_changed(&self, idx: usize, val: f32) -> bool {
        self.store_slot(&self.0.params, idx, val)
    }
    #[must_use]
    pub fn get_param(&self, idx: usize) -> f32 {
        self.0
            .params
            .get(idx)
            .map_or(0.0, |s| f32::from_bits(s.load(Ordering::Acquire)))
    }
    pub fn push_meter(&self, idx: usize, val: f32) {
        let _ = self.store_slot(&self.0.meters, idx, val);
    }
    #[must_use]
    pub fn read_meter(&self, idx: usize) -> f32 {
        self.0
            .meters
            .get(idx)
            .map_or(0.0, |s| f32::from_bits(s.load(Ordering::Acquire)))
    }
    #[must_use]
    pub fn take_dirty(&self) -> bool {
        self.0.dirty.swap(false, Ordering::AcqRel)
    }
}

/// DAW automation edit bracket emitted from the UI thread to the plugin host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamEdit<P> {
    Begin(P),
    Set(P, f32),
    End(P),
}

#[derive(Debug)]
struct EditState<P> {
    queue: VecDeque<ParamEdit<P>>,
    /// Active `(param, owner_id)` holders; `owner_id == 0` represents direct unscoped
    /// `TypedBridge::begin_edit`/`end_edit` calls. `ParamEdit::Begin(p)` is emitted on the
    /// `0 -> 1` holder transition and `ParamEdit::End(p)` only on the `1 -> 0` transition.
    active: Vec<(P, u64)>,
}

/// Typed, `Clone` + `Send + Sync` audio<->UI bridge with lock-free atomic parameter/meter
/// slots and a UI-thread DAW automation edit queue drained via [`Self::drain_edits`].
#[derive(Debug)]
pub struct TypedBridge<P: ParamIndex> {
    bridge: Bridge,
    edits: Arc<Mutex<EditState<P>>>,
}

impl<P: ParamIndex> Clone for TypedBridge<P> {
    fn clone(&self) -> Self {
        Self {
            bridge: self.bridge.clone(),
            edits: Arc::clone(&self.edits),
        }
    }
}

impl<P: ParamIndex> TypedBridge<P> {
    #[must_use]
    pub fn new(meter_count: usize) -> Self {
        Self {
            bridge: Bridge::new(P::COUNT, meter_count),
            edits: Arc::new(Mutex::new(EditState {
                queue: VecDeque::new(),
                active: Vec::new(),
            })),
        }
    }
    pub fn attach_wake(&self, handle: WakeHandle) {
        self.bridge.attach_wake(handle);
    }
    fn lock_edits(&self) -> MutexGuard<'_, EditState<P>> {
        lock_unpoison(&self.edits)
    }

    fn acquire_holder_locked(state: &mut EditState<P>, param: P, owner: u64) -> bool {
        if state.active.contains(&(param, owner)) {
            return false;
        }
        let was_active = state.active.iter().any(|(p, _)| *p == param);
        state.active.push((param, owner));
        !was_active
    }

    fn release_holder_locked(state: &mut EditState<P>, param: P, owner: u64) -> bool {
        let Some(pos) = state
            .active
            .iter()
            .position(|&(p, o)| p == param && o == owner)
        else {
            return false;
        };
        state.active.swap_remove(pos);
        !state.active.iter().any(|(p, _)| *p == param)
    }

    /// Registers `owner` as an active gesture holder for `param` without queueing a `ParamEdit`.
    /// Returns `true` iff this transitioned `param` from `0 -> 1` active holders.
    pub(crate) fn acquire_edit_holder(&self, param: P, owner: u64) -> bool {
        let mut state = self.lock_edits();
        Self::acquire_holder_locked(&mut state, param, owner)
    }

    /// Releases `owner`'s active gesture hold for `param` without queueing a `ParamEdit`.
    /// Returns `true` iff this transitioned `param` from `1 -> 0` active holders.
    pub(crate) fn release_edit_holder(&self, param: P, owner: u64) -> bool {
        let mut state = self.lock_edits();
        Self::release_holder_locked(&mut state, param, owner)
    }

    /// Owner-scoped variant of [`Self::begin_edit`]: emits `ParamEdit::Begin(param)` only when
    /// `param` transitions from `0 -> 1` active holders.
    pub(crate) fn begin_edit_owned(&self, param: P, owner: u64) {
        crate::ui_health::record_editor_action_ack();
        let mut state = self.lock_edits();
        if Self::acquire_holder_locked(&mut state, param, owner) {
            state.queue.push_back(ParamEdit::Begin(param));
        }
    }

    /// Owner-scoped variant of [`Self::end_edit`]: emits `ParamEdit::End(param)` only when the
    /// last active holder of `param` releases it.
    pub(crate) fn end_edit_owned(&self, param: P, owner: u64) {
        crate::ui_health::record_editor_action_ack();
        let mut state = self.lock_edits();
        if Self::release_holder_locked(&mut state, param, owner) {
            state.queue.push_back(ParamEdit::End(param));
        }
    }

    /// Begins a DAW automation gesture bracket for `param` if not already active.
    pub fn begin_edit(&self, param: P) {
        self.begin_edit_owned(param, 0);
    }

    /// Updates the atomic parameter slot from the UI and emits `ParamEdit::Set(param, val)`
    /// only if `val` is finite and changed (with `-0.0` canonicalized to `0.0`).
    pub fn set_param(&self, param: P, val: f32) {
        if !val.is_finite() {
            return;
        }
        let canon = if val == 0.0 { 0.0 } else { val };
        if self.bridge.set_param_if_changed(param.index(), canon) {
            crate::ui_health::record_editor_action_ack();
            self.lock_edits()
                .queue
                .push_back(ParamEdit::Set(param, canon));
        }
    }

    /// Ends an active DAW automation gesture bracket for `param`.
    pub fn end_edit(&self, param: P) {
        self.end_edit_owned(param, 0);
    }

    #[must_use]
    pub fn get_param(&self, param: P) -> f32 {
        self.bridge.get_param(param.index())
    }
    /// Updates the atomic parameter slot and dirty flag from the host/audio thread
    /// without echoing back into the UI->host edit queue.
    pub fn set_from_host(&self, param: P, val: f32) {
        self.bridge.set_param(param.index(), val);
    }
    pub fn push_meter(&self, idx: usize, val: f32) {
        self.bridge.push_meter(idx, val);
    }
    #[must_use]
    pub fn read_meter(&self, idx: usize) -> f32 {
        self.bridge.read_meter(idx)
    }
    #[must_use]
    pub fn take_dirty(&self) -> bool {
        self.bridge.take_dirty()
    }
    fn try_lock_edits(&self) -> Option<MutexGuard<'_, EditState<P>>> {
        match self.edits.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// Drains all pending UI->host automation edits into `out` (UI/control thread only).
    pub fn drain_edits(&self, out: &mut Vec<ParamEdit<P>>) {
        out.extend(self.lock_edits().queue.drain(..));
    }

    /// Non-blocking variant of [`Self::drain_edits`].
    ///
    /// Returns `true` if the queue lock was acquired and all pending edits were moved into `out`,
    /// or `false` if contended. For strictly zero-allocation real-time audio polling into a
    /// pre-sized buffer, prefer [`Self::try_drain_edits_bounded`].
    pub fn try_drain_edits(&self, out: &mut Vec<ParamEdit<P>>) -> bool {
        let Some(mut state) = self.try_lock_edits() else {
            return false;
        };
        out.extend(state.queue.drain(..));
        true
    }

    /// Non-blocking, zero-allocation variant of [`Self::drain_edits`] for real-time audio threads.
    ///
    /// Returns `true` if the queue lock was acquired, or `false` if contended.
    /// Pops at most `out.capacity() - out.len()` edits from the front of the `VecDeque` in `O(k)`
    /// without reallocating `out` or shifting the remaining backlog.
    pub fn try_drain_edits_bounded(&self, out: &mut Vec<ParamEdit<P>>) -> bool {
        let Some(mut state) = self.try_lock_edits() else {
            return false;
        };
        let take = out
            .capacity()
            .saturating_sub(out.len())
            .min(state.queue.len());
        for _ in 0..take {
            if let Some(edit) = state.queue.pop_front() {
                out.push(edit);
            }
        }
        true
    }

    /// Emits `ParamEdit::End(p)` for every open `Begin(p)` so DAW automation never hangs on close.
    pub fn cancel_active_edits(&self) {
        let mut state = self.lock_edits();
        let EditState { queue, active } = &mut *state;
        let mut ended = Vec::new();
        for (param, _) in active.drain(..) {
            if !ended.contains(&param) {
                ended.push(param);
                queue.push_back(ParamEdit::End(param));
            }
        }
    }
}

/// Upper bound on undrained widget edits retained for [`MorfEditor::drain_frame_edits`] so
/// editors whose orchestration never polls `drain_frame_edits` cannot leak memory unboundedly.
const MAX_FRAME_EDITS: usize = 4096;

fn push_bounded_frame_edits(buf: &mut VecDeque<(morf::Id, Edit)>, edits: &[(morf::Id, Edit)]) {
    if edits.is_empty() {
        return;
    }
    if edits.len() >= MAX_FRAME_EDITS {
        buf.clear();
        buf.extend(edits[edits.len() - MAX_FRAME_EDITS..].iter().cloned());
        return;
    }
    let overflow = (buf.len() + edits.len()).saturating_sub(MAX_FRAME_EDITS);
    for _ in 0..overflow {
        let _ = buf.pop_front();
    }
    buf.extend(edits.iter().cloned());
}

/// Outcome of GPU presenter initialization in [`MorfEditor`], distinguishing intentional
/// CPU-only environments from unexpected hardware GPU initialization failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuInitStatus {
    /// Hardware (or explicitly opted-in software) GPU presenter initialized cleanly.
    Active,
    /// Host has no hardware GPU adapter (`ParallelCpu` fallback).
    NoHardwareAdapter,
    /// CPU presentation was explicitly requested (`MORF_FORCE_CPU=1` / `force_cpu`).
    UserForcedCpu,
    /// Host probed an emulated software GPU (WARP / llvmpipe) without opt-in and degraded
    /// cleanly to MORF's native CPU `TileGrid` rasterizer.
    SoftwareGpuDegraded,
    /// A hardware GPU adapter was detected, but initialization failed (tripped crash sentinel,
    /// probe panic, unexpected `ParallelCpu` fallback despite hardware adapter, or atlas
    /// registration failure).
    InitFailed,
}

/// Pause between frames while the window is hidden.
const UNSEEN_RETRY: Duration = Duration::from_millis(100);
/// Wall-clock timeout after editor open before emitting a rate-limited attach/visibility diagnostic
/// if `FirstFramePresentOk` has still not completed (even when eligible time never advances).
const WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT: Duration = Duration::from_secs(5);

/// Retry scheduling after a GPU frame submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentRetryKind {
    /// Frame was displayed (or not drawn via GPU); no retry needed.
    None,
    /// GPU queue was busy (`DXGI_ERROR_WAS_STILL_DRAWING`); retry on the next normal refresh
    /// interval without pausing animations for `UNSEEN_RETRY`.
    BusyNextRefresh,
    /// Window was occluded/minimized/hidden; back off for `UNSEEN_RETRY` (`100ms`).
    UnseenBackoff,
}

#[inline]
const fn classify_present_retry(
    drawn: bool,
    outcome: morf_hal_native::PresentOutcome,
) -> PresentRetryKind {
    if !drawn {
        return PresentRetryKind::None;
    }
    match outcome {
        morf_hal_native::PresentOutcome::Shown => PresentRetryKind::None,
        morf_hal_native::PresentOutcome::Busy | morf_hal_native::PresentOutcome::Retry => {
            PresentRetryKind::BusyNextRefresh
        }
        morf_hal_native::PresentOutcome::Hidden => PresentRetryKind::UnseenBackoff,
    }
}

const MAX_BUSY_STREAK: u8 = 6;

/// Backoff delay for consecutive `DXGI_ERROR_WAS_STILL_DRAWING` busy frames.
///
/// `streak == 0` returns `None` (retry immediately on the next refresh interval with zero
/// animation stutter for isolated busy frames); `streak >= 1` returns exponential backoff
/// `(refresh_interval * 2^streak).min(UNSEEN_RETRY)` so slow GPUs are not saturated.
#[inline]
fn busy_retry_delay(streak: u8, refresh_interval_secs: f64) -> Option<Duration> {
    if streak == 0 {
        return None;
    }
    let base = if refresh_interval_secs.is_finite() && refresh_interval_secs > 0.0 {
        refresh_interval_secs
    } else {
        1.0 / 60.0
    };
    let shift = u32::from(streak.min(MAX_BUSY_STREAK));
    let secs = (base * f64::from(1u32 << shift)).min(UNSEEN_RETRY.as_secs_f64());
    Some(Duration::from_secs_f64(secs))
}

/// Frames the GPU did not draw (the CPU pixmap was presented instead), by reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FallbackCounts {
    /// The encoder met a command it cannot draw, indexed by [`Fallback::index`].
    pub encode: [u64; Fallback::ALL.len()],
    /// `submit_frame` returned an error.
    pub submit_failed: u64,
    /// The frame was submitted to a backend with no GPU (the parallel CPU executor).
    pub not_dispatched: u64,
    /// A real OS window failed to attach a GPU swapchain/surface and fell back to CPU presentation.
    pub surface_attach_failed: u64,
    /// A GPU compute dispatch/validation failed and fell back to CPU presentation.
    pub compute_failed: u64,
}

impl FallbackCounts {
    #[must_use]
    pub fn total(&self) -> u64 {
        self.encode.iter().sum::<u64>()
            + self.submit_failed
            + self.not_dispatched
            + self.surface_attach_failed
            + self.compute_failed
    }
}

/// Resolved VRAM shelf-atlas location of a GPU-managed [`morf::Image`] inside [`AtlasTextureId::IMAGES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageAtlasSlot {
    /// Atlas texture holding the image (always [`AtlasTextureId::IMAGES`]).
    pub atlas: AtlasTextureId,
    /// `[x, y]` texel origin of the image inside `atlas`.
    pub origin: [u32; 2],
    /// Full `[width, height]` of the image in texels.
    pub size: [u32; 2],
}

type ImageDispatchBuilder = Box<dyn FnOnce(ImageAtlasSlot) -> Result<ComputeDispatch, String>>;

enum PendingComputeOp {
    Direct(ComputeOp),
    ImageDispatch {
        image_id: u64,
        image_size: [u32; 2],
        dirty_rect: Option<[u32; 4]>,
        build: ImageDispatchBuilder,
    },
}

impl std::fmt::Debug for PendingComputeOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct(op) => f.debug_tuple("Direct").field(op).finish(),
            Self::ImageDispatch {
                image_id,
                image_size,
                dirty_rect,
                ..
            } => f
                .debug_struct("ImageDispatch")
                .field("image_id", image_id)
                .field("image_size", image_size)
                .field("dirty_rect", dirty_rect)
                .finish_non_exhaustive(),
        }
    }
}

impl PendingComputeOp {
    const fn target_image(&self) -> Option<(u64, [u32; 2])> {
        match self {
            Self::Direct(_) => None,
            Self::ImageDispatch {
                image_id,
                image_size,
                ..
            } => Some((*image_id, *image_size)),
        }
    }

    const fn target_dirty(&self) -> Option<ComputeTargetDamage> {
        match self {
            Self::Direct(_) => None,
            Self::ImageDispatch {
                image_id,
                image_size,
                dirty_rect,
                ..
            } => Some(ComputeTargetDamage {
                image_id: *image_id,
                image_size: *image_size,
                dirty_rect: *dirty_rect,
            }),
        }
    }
}

#[derive(Debug, Default)]
struct GpuComputeState {
    capability: ComputeCapability,
    available: bool,
    atlas_epoch: u64,
    dispatch_count: u64,
    upload_bytes: u64,
    buffer_upload_bytes: std::collections::BTreeMap<ComputeBufferId, u64>,
    failure_count: u64,
    last_receipt: Option<ComputeReceipt>,
    last_error: Option<String>,
    pending: Vec<PendingComputeOp>,
}

/// Editor-thread (`!Send`) handle allowing a [`View`] to query GPU compute availability, register
/// pipelines/buffers, and submit zero-readback VRAM compute passes executed by [`MorfEditor`] before
/// frame submission.
#[derive(Debug, Clone)]
pub struct GpuComputeHandle(Rc<RefCell<GpuComputeState>>);

impl Default for GpuComputeHandle {
    fn default() -> Self {
        Self::new_unavailable()
    }
}

impl GpuComputeHandle {
    /// Creates an unavailable handle (simulates CPU/Metal/D3D12 fallback in headless tests).
    #[must_use]
    pub fn new_unavailable() -> Self {
        Self(Rc::new(RefCell::new(GpuComputeState::default())))
    }

    /// Whether generic zero-readback GPU compute is active on this editor's GPU present target.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.0.borrow().available
    }

    /// Hardware compute capability reported by the active [`GpuPresenter`].
    #[must_use]
    pub fn capability(&self) -> ComputeCapability {
        self.0.borrow().capability
    }

    /// Monotonic counter incremented whenever `AtlasTextureId::IMAGES` resets (signals VRAM re-fill).
    #[must_use]
    pub fn atlas_epoch(&self) -> u64 {
        self.0.borrow().atlas_epoch
    }

    /// Total number of hardware compute dispatches completed through this handle.
    #[must_use]
    pub fn dispatch_count(&self) -> u64 {
        self.0.borrow().dispatch_count
    }

    /// Total number of bytes uploaded across all compute storage buffers.
    #[must_use]
    pub fn upload_bytes(&self) -> u64 {
        self.0.borrow().upload_bytes
    }

    /// Total number of bytes uploaded to one specific [`ComputeBufferId`].
    #[must_use]
    pub fn buffer_upload_bytes(&self, id: ComputeBufferId) -> u64 {
        self.0
            .borrow()
            .buffer_upload_bytes
            .get(&id)
            .copied()
            .unwrap_or(0)
    }

    /// Total number of hardware compute dispatches that failed (never silently dropped).
    #[must_use]
    pub fn failure_count(&self) -> u64 {
        self.0.borrow().failure_count
    }

    /// Telemetry receipt from the most recent completed hardware compute dispatch.
    #[must_use]
    pub fn last_receipt(&self) -> Option<ComputeReceipt> {
        self.0.borrow().last_receipt
    }

    /// Most recent compute dispatch/validation error message, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.0.borrow().last_error.clone()
    }

    /// Queues a generic [`ComputeOp`] (pipeline registration, buffer creation, buffer upload, or
    /// off-atlas dispatch) to execute in exact FIFO order inside the next GPU frame command buffer.
    pub fn queue_compute_op(&self, op: ComputeOp) {
        self.0
            .borrow_mut()
            .pending
            .push(PendingComputeOp::Direct(op));
    }

    /// Queues a zero-readback GPU compute dispatch targeting a [`morf::Image`]'s VRAM shelf slot inside
    /// [`AtlasTextureId::IMAGES`], conservatively invalidating the full image across all consumers.
    ///
    /// [`MorfEditor`] pins the image as GPU-managed, unions its screen rect into `FrameDamage`, resolves
    /// its dynamic shelf-atlas [`ImageAtlasSlot`] after encoding, and invokes `build` to produce the final
    /// [`ComputeDispatch`] with atlas-offset push constants.
    pub fn queue_image_dispatch(
        &self,
        image_id: u64,
        image_size: [u32; 2],
        build: impl FnOnce(ImageAtlasSlot) -> Result<ComputeDispatch, String> + 'static,
    ) {
        self.queue_image_dispatch_dirty(image_id, image_size, None, build);
    }

    /// Queues a zero-readback GPU compute dispatch targeting a [`morf::Image`]'s VRAM shelf slot inside
    /// [`AtlasTextureId::IMAGES`] with an optional texel-space `dirty_rect` (`[x, y, w, h]`, clamped
    /// to `image_size`; `None` = conservative full target invalidation).
    pub fn queue_image_dispatch_dirty(
        &self,
        image_id: u64,
        image_size: [u32; 2],
        dirty_rect: Option<[u32; 4]>,
        build: impl FnOnce(ImageAtlasSlot) -> Result<ComputeDispatch, String> + 'static,
    ) {
        self.0
            .borrow_mut()
            .pending
            .push(PendingComputeOp::ImageDispatch {
                image_id,
                image_size,
                dirty_rect,
                build: Box::new(build),
            });
    }

    fn sync_status(&self, capability: ComputeCapability, available: bool, atlas_epoch: u64) {
        let mut s = self.0.borrow_mut();
        s.capability = capability;
        s.available = available;
        s.atlas_epoch = atlas_epoch;
    }

    fn drain_pending(&self) -> Vec<PendingComputeOp> {
        std::mem::take(&mut self.0.borrow_mut().pending)
    }

    fn record_receipt(&self, receipt: ComputeReceipt) {
        let mut s = self.0.borrow_mut();
        s.dispatch_count = s.dispatch_count.wrapping_add(1);
        s.last_receipt = Some(receipt);
        s.last_error = None;
    }

    fn record_upload_bytes(&self, uploads: &[(ComputeBufferId, u64)]) {
        if uploads.is_empty() {
            return;
        }
        let mut s = self.0.borrow_mut();
        for &(id, bytes) in uploads {
            if bytes == 0 {
                continue;
            }
            s.upload_bytes = s.upload_bytes.wrapping_add(bytes);
            let entry = s.buffer_upload_bytes.entry(id).or_insert(0);
            *entry = entry.wrapping_add(bytes);
        }
        s.last_error = None;
    }

    fn record_failure(&self, err: String) {
        let mut s = self.0.borrow_mut();
        s.failure_count = s.failure_count.wrapping_add(1);
        s.last_error = Some(err);
    }
}

/// Why the editor is currently presenting from the CPU pixmap instead of the GPU.
/// Explicit CPU selection vs recoverable runtime GPU retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuPolicy {
    /// Hardware GPU eligible (subject to `gpu_state` and `GpuRetryGate`).
    Auto,
    /// Retired to CPU after runtime GPU failures; still eligible for `GpuRetryGate` recovery
    /// (for example when `DriverFingerprint` changes or retry cooldown expires).
    RetiredToCpu,
    /// Explicitly forced to CPU (`MORF_FORCE_CPU=1`, tripped sentinel, WARP degradation, or init failure).
    ForcedCpu,
}

impl GpuPolicy {
    const fn is_cpu_locked(self) -> bool {
        !matches!(self, Self::Auto)
    }
    const fn is_explicit_cpu(self) -> bool {
        matches!(self, Self::ForcedCpu)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FallbackCause {
    Encode(Fallback),
    SubmitFailed,
    NotDispatched,
}

/// GPU presentation state machine replacing a bare `gpu_stale: bool` so persistent encode fallbacks
/// or transient submit errors never trigger per-frame GPU re-encode / staging storms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuState {
    /// Last frame was presented on the GPU; incremental tile damage is valid.
    Active,
    /// Next GPU frame must be full (initial frame, resize recovery, or forced re-present).
    NeedsFull,
    /// Presenting on CPU until the offending scene subset changes (`Encode`) or backoff expires.
    CpuFallback {
        cause: FallbackCause,
        fingerprint: u64,
        retry_in: u32,
        backoff: u32,
    },
}

impl GpuState {
    const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
    fn next_backoff(prev: u32) -> u32 {
        if prev == 0 {
            30
        } else {
            prev.saturating_mul(2).min(240)
        }
    }
    const fn cpu_fallback(cause: FallbackCause, fingerprint: u64, backoff: u32) -> Self {
        Self::CpuFallback {
            cause,
            fingerprint,
            retry_in: backoff,
            backoff,
        }
    }
}

/// Typed native GPU swapchain attachment state; makes `attached && needs_reattach` and stale
/// reattach attempt counts unrepresentable. Headless offscreen rendering is tracked orthogonally
/// on [`PresentationState::offscreen_present`] so toggling `PresentConfig` never clobbers pending
/// native surface reattachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuSurfaceState {
    Detached { failed_attempts: u8 },
    NeedsReattach { attempts: u8 },
    Attached,
}

impl GpuSurfaceState {
    const fn is_attached(self) -> bool {
        matches!(self, Self::Attached)
    }
    const fn needs_reattach(self) -> bool {
        matches!(self, Self::NeedsReattach { .. })
    }
    const fn failed_attempts(self) -> u8 {
        match self {
            Self::Detached { failed_attempts: n } | Self::NeedsReattach { attempts: n } => n,
            Self::Attached => 0,
        }
    }
}

/// Typed GPU retry & occlusion-backoff state; makes simultaneous hidden+busy timers unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentRetry {
    None,
    BusyImmediate { streak: u8 },
    BusyBackoff { until: Instant, streak: u8 },
    BusyPending { streak: u8 },
    UnseenBackoff { until: Instant },
}

impl PresentRetry {
    const fn redraw_owed(self) -> bool {
        matches!(
            self,
            Self::BusyImmediate { .. } | Self::BusyBackoff { .. } | Self::UnseenBackoff { .. }
        )
    }
    const fn is_waiting(self) -> bool {
        matches!(self, Self::BusyBackoff { .. } | Self::UnseenBackoff { .. })
    }
    const fn busy_streak(self) -> u8 {
        match self {
            Self::BusyImmediate { streak }
            | Self::BusyBackoff { streak, .. }
            | Self::BusyPending { streak } => streak,
            Self::None | Self::UnseenBackoff { .. } => 0,
        }
    }
    fn clear_busy(&mut self) {
        if !matches!(self, Self::UnseenBackoff { .. }) {
            *self = Self::None;
        }
    }
    fn clear_wait_deadlines(&mut self) {
        if self.is_waiting() {
            *self = Self::None;
        }
    }
    fn take_due(&mut self, now: Instant) -> bool {
        match *self {
            Self::BusyImmediate { streak } => {
                *self = Self::BusyPending { streak };
                true
            }
            Self::BusyBackoff { until, streak } if now >= until => {
                *self = Self::BusyPending { streak };
                true
            }
            Self::UnseenBackoff { until } if now >= until => {
                *self = Self::None;
                true
            }
            _ => false,
        }
    }
    fn wake_delay(self, now: Instant, refresh: Duration, detached: bool) -> Option<Duration> {
        let dl = match self {
            Self::BusyImmediate { .. } => return Some(refresh),
            Self::BusyBackoff { until, .. } => until,
            Self::UnseenBackoff { until } if !detached => until,
            _ => return None,
        };
        Some(if now < dl {
            dl.saturating_duration_since(now)
        } else {
            refresh
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeferredPresent {
    None,
    UntilSurfaceReady,
    CpuOccluded,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DeviceLossTracker {
    consecutive: u32,
    stable_frames: u32,
    recovered_at: Option<Instant>,
}

impl DeviceLossTracker {
    fn record_loss(&mut self) -> u32 {
        *self = Self {
            consecutive: self.consecutive.saturating_add(1),
            stable_frames: 0,
            recovered_at: None,
        };
        self.consecutive
    }
    fn note_stable_frame(&mut self) {
        if self.consecutive == 0 {
            return;
        }
        self.stable_frames = self.stable_frames.saturating_add(1);
        if self.stable_frames >= DEVICE_LOSS_STABLE_FRAMES
            || self
                .recovered_at
                .is_some_and(|t| t.elapsed() >= DEVICE_LOSS_STABLE_WINDOW)
        {
            *self = Self::default();
        }
    }
}

/// Cohesive presentation & GPU lifecycle state machine for [`MorfEditor`].
#[derive(Debug)]
struct PresentationState {
    policy: GpuPolicy,
    surface: GpuSurfaceState,
    offscreen_present: bool,
    gpu_state: GpuState,
    retry: PresentRetry,
    deferred: DeferredPresent,
    device_loss: DeviceLossTracker,
    presented_phys_size: Option<(u32, u32)>,
    last_present_was_cpu: bool,
    last_gpu_had_effects: bool,
}

impl PresentationState {
    fn new(policy: GpuPolicy, surface: GpuSurfaceState, retry_init: bool, ready: bool) -> Self {
        Self {
            policy,
            surface,
            offscreen_present: false,
            gpu_state: if retry_init {
                GpuState::cpu_fallback(FallbackCause::SubmitFailed, 0, GpuState::next_backoff(0))
            } else {
                GpuState::NeedsFull
            },
            retry: PresentRetry::None,
            deferred: if ready {
                DeferredPresent::None
            } else {
                DeferredPresent::UntilSurfaceReady
            },
            device_loss: DeviceLossTracker::default(),
            presented_phys_size: None,
            last_present_was_cpu: false,
            last_gpu_had_effects: false,
        }
    }
    const fn has_gpu_target(&self) -> bool {
        self.surface.is_attached() || (self.offscreen_present && !self.policy.is_cpu_locked())
    }
    const fn needs_full_gpu_frame(&self) -> bool {
        !self.gpu_state.is_active()
    }
    fn mark_needs_full(&mut self) {
        if self.gpu_state.is_active() {
            self.gpu_state = GpuState::NeedsFull;
        }
    }
    fn schedule_reattach(&mut self) {
        if !self.policy.is_cpu_locked()
            && let GpuSurfaceState::Detached { failed_attempts: n } = self.surface
            && n < MAX_GPU_REATTACH_ATTEMPTS
        {
            self.surface = GpuSurfaceState::NeedsReattach { attempts: n };
        }
    }
    fn clear_reattach_schedule(&mut self) {
        if let GpuSurfaceState::NeedsReattach { attempts } = self.surface {
            self.surface = GpuSurfaceState::Detached {
                failed_attempts: attempts,
            };
        }
    }
    fn on_surface_attached(&mut self) {
        self.surface = GpuSurfaceState::Attached;
        self.offscreen_present = false;
        self.gpu_state = GpuState::NeedsFull;
        self.retry.clear_busy();
    }
    fn on_surface_detached(&mut self, reattach: bool) {
        let n = self.surface.failed_attempts();
        self.surface = if reattach && !self.policy.is_cpu_locked() && n < MAX_GPU_REATTACH_ATTEMPTS
        {
            GpuSurfaceState::NeedsReattach { attempts: n }
        } else {
            GpuSurfaceState::Detached { failed_attempts: n }
        };
        self.last_present_was_cpu = false;
        self.retry.clear_busy();
    }
    fn record_reattach_failure(&mut self) -> (u8, bool) {
        let n = self.surface.failed_attempts().saturating_add(1);
        let exhausted = n >= MAX_GPU_REATTACH_ATTEMPTS;
        self.surface = if exhausted {
            GpuSurfaceState::Detached { failed_attempts: n }
        } else {
            GpuSurfaceState::NeedsReattach { attempts: n }
        };
        (n, exhausted)
    }
    fn on_backend_rebuilt(&mut self, has_surface: bool, now: Instant) {
        self.surface = if has_surface && !self.policy.is_cpu_locked() {
            GpuSurfaceState::NeedsReattach { attempts: 0 }
        } else {
            GpuSurfaceState::Detached { failed_attempts: 0 }
        };
        self.gpu_state = GpuState::NeedsFull;
        self.device_loss.stable_frames = 0;
        self.device_loss.recovered_at = (self.device_loss.consecutive > 0).then_some(now);
    }
    fn on_retire_to_cpu(&mut self) {
        self.clear_reattach_schedule();
        if !self.policy.is_explicit_cpu() {
            self.policy = GpuPolicy::RetiredToCpu;
        }
        if !matches!(self.gpu_state, GpuState::CpuFallback { .. }) {
            self.gpu_state =
                GpuState::cpu_fallback(FallbackCause::SubmitFailed, 0, GpuState::next_backoff(0));
        }
    }
    fn on_gpu_confirmed_recovery(&mut self, phys_size: Option<(u32, u32)>) {
        self.gpu_state = GpuState::Active;
        self.device_loss.note_stable_frame();
        if let Some(sz) = phys_size {
            self.presented_phys_size = Some(sz);
        }
    }
    fn on_physical_resize(&mut self, is_dock: bool) {
        self.last_present_was_cpu = false;
        self.retry.clear_busy();
        if is_dock {
            self.mark_needs_full();
        }
        if matches!(
            self.gpu_state,
            GpuState::CpuFallback {
                cause: FallbackCause::SubmitFailed | FallbackCause::NotDispatched,
                ..
            }
        ) {
            self.gpu_state = GpuState::NeedsFull;
        }
    }
    fn defer(&mut self, kind: DeferredPresent) {
        self.deferred = kind;
        self.mark_needs_full();
        self.last_present_was_cpu = false;
    }
    fn record_gpu_present_outcome(
        &mut self,
        drawn: bool,
        outcome: PresentOutcome,
        refresh: f64,
        now: Instant,
    ) -> bool {
        match classify_present_retry(drawn, outcome) {
            PresentRetryKind::None => {
                self.retry = PresentRetry::None;
                false
            }
            PresentRetryKind::BusyNextRefresh => {
                let prev = self.retry.busy_streak();
                let streak = prev.saturating_add(1).min(MAX_BUSY_STREAK);
                self.mark_needs_full();
                self.retry = match busy_retry_delay(prev, refresh) {
                    None => PresentRetry::BusyImmediate { streak },
                    Some(d) => PresentRetry::BusyBackoff {
                        until: now + d,
                        streak,
                    },
                };
                false
            }
            PresentRetryKind::UnseenBackoff => {
                self.mark_needs_full();
                self.retry = PresentRetry::UnseenBackoff {
                    until: now + UNSEEN_RETRY,
                };
                true
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct GpuAtlasState {
    image_side: u32,
    image_max_side: u32,
    images_registered: bool,
    shader_data_registered: bool,
    images_has_storage: bool,
    epoch: u64,
}

impl GpuAtlasState {
    const fn new(side: u32) -> Self {
        Self {
            image_side: side,
            image_max_side: crate::images::IMAGE_TEXTURE_SIDE,
            images_registered: false,
            shader_data_registered: false,
            images_has_storage: false,
            epoch: 0,
        }
    }
    fn reset_for_rebuild(&mut self, side: u32) {
        *self = Self {
            epoch: self.epoch,
            ..Self::new(side)
        };
    }
    fn resize_to(&mut self, side: u32) -> bool {
        if side == self.image_side {
            return false;
        }
        self.image_side = side;
        self.image_max_side = side;
        self.epoch = self.epoch.saturating_add(1);
        true
    }
}

/// Authoritative upfront GPU damage & culling plan computed ONCE before encoding a scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
enum FrameDamagePlan {
    None,
    Partial {
        rects: [[u32; 4]; FrameDamage::MAX_TILES],
        len: usize,
    },
    Full,
}

impl FrameDamagePlan {
    const fn from_frame_damage(d: &FrameDamage) -> Self {
        match *d {
            FrameDamage::None => Self::None,
            FrameDamage::Tiles { rects, len } => Self::Partial { rects, len },
            FrameDamage::Full => Self::Full,
        }
    }
    const fn frame_damage(&self) -> FrameDamage {
        match *self {
            Self::None => FrameDamage::None,
            Self::Partial { rects, len } => FrameDamage::Tiles { rects, len },
            Self::Full => FrameDamage::Full,
        }
    }
}

const fn mix_u64(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x1000_0000_01b3)
}

fn visit_draw_tree(
    draw: &morf::geometry::vector::Draw,
    f: &mut impl FnMut(&morf::geometry::vector::Draw),
) {
    use morf::geometry::vector::Draw;
    f(draw);
    match draw {
        Draw::Clip { ops, .. } | Draw::ClipRounded { ops, .. } | Draw::ClipPath { ops, .. } => {
            for op in ops {
                visit_draw_tree(op, f);
            }
        }
        _ => {}
    }
}

fn visit_scene_draws(
    scene: &morf::ResolvedScene,
    f: &mut impl FnMut(&morf::geometry::vector::Draw),
) {
    for cmd in &scene.commands {
        match cmd {
            morf::PaintCmd::Draw(draw) => visit_draw_tree(draw, f),
            morf::PaintCmd::Draws { draws, .. } => {
                for draw in draws.iter() {
                    visit_draw_tree(draw, f);
                }
            }
            _ => {}
        }
    }
}

fn scene_has_unfit_image_beyond_max(scene: &morf::ResolvedScene, max_side: u32) -> bool {
    let img_exceeds = |image: &morf::Image, must_fit_single_slot: bool| {
        let t = image.texels();
        let ([w, h], [ox, oy]) = (t.size(), t.origin());
        (must_fit_single_slot || ox != 0 || oy != 0 || t.is_gpu_only())
            && (w > max_side || h > max_side)
    };
    let mut unfit = false;
    for cmd in &scene.commands {
        match cmd {
            morf::PaintCmd::Image { image, style, .. }
                if img_exceeds(image, style.nine_slice.is_some()) =>
            {
                return true;
            }
            morf::PaintCmd::Shader {
                shader,
                image: Some(image),
                ..
            } if shader.extended && img_exceeds(image, true) => return true,
            _ => {}
        }
    }
    visit_scene_draws(scene, &mut |draw| {
        if let morf::geometry::vector::Draw::Image { image, style, .. } = draw
            && img_exceeds(image, style.nine_slice.is_some())
        {
            unfit = true;
        }
    });
    unfit
}

fn hash_text_run(
    mut h: u64,
    content_hash: u64,
    weight: u16,
    axes: &[([u8; 4], f32)],
    text: &str,
) -> u64 {
    h = mix_u64(h, content_hash);
    h = mix_u64(h, u64::from(weight));
    for (tag, val) in axes {
        h = mix_u64(
            h,
            (u64::from(u32::from_le_bytes(*tag)) << 32) | u64::from(val.to_bits()),
        );
    }
    for &b in text.as_bytes() {
        h = mix_u64(h, u64::from(b));
    }
    h
}

fn fallback_fingerprint(scene: &morf::ResolvedScene, why: Fallback) -> u64 {
    use morf::PaintCmd as C;
    use morf::geometry::vector::{ColorStop, Draw as D, Paint};
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (why.index() as u64);
    let h_img = |h, image: &morf::Image, ns: bool, tag: u64| {
        let t = image.texels();
        let [w, hp] = t.size();
        mix_u64(
            mix_u64(
                mix_u64(h, t.id() ^ tag),
                (u64::from(w) << 32) | u64::from(hp),
            ),
            u64::from(ns),
        )
    };
    let h_stops = |mut h, stops: &[ColorStop]| {
        h = mix_u64(h, stops.len() as u64);
        for s in stops {
            h = mix_u64(h, u64::from(s.offset.to_bits()));
            for c in s.rgba {
                h = mix_u64(h, u64::from(c.to_bits()));
            }
        }
        h
    };
    let h_paint = |h, p: &Paint| match p {
        Paint::Solid(_) => h,
        Paint::Gradient(g) => h_stops(h, gradient_stops(g)),
    };
    match why {
        Fallback::BlendMode => {
            for cmd in &scene.commands {
                if let C::SetBlend(m) = cmd
                    && !m.gpu_supported()
                {
                    h = mix_u64(h, u64::from(*m as u8));
                }
            }
        }
        Fallback::Images => {
            for cmd in &scene.commands {
                match cmd {
                    C::Image { image, style, .. } => {
                        h = h_img(h, image, style.nine_slice.is_some(), 0)
                    }
                    C::Shader {
                        shader,
                        image: Some(img),
                        ..
                    } if shader.extended => h = h_img(h, img, false, 0x517c_c1b7_2722_0a95),
                    _ => {}
                }
            }
            visit_scene_draws(scene, &mut |d| {
                if let D::Image { image, style, .. } = d {
                    h = h_img(h, image, style.nine_slice.is_some(), 0x9e37_79b9_7f4a_7c15);
                }
            });
        }
        Fallback::ShaderData => {
            for cmd in &scene.commands {
                if let C::Shader {
                    shader,
                    data: Some(d),
                    ..
                } = cmd
                    && shader.extended
                {
                    let [w, hp] = d.size();
                    h = mix_u64(mix_u64(h, d.id()), (u64::from(w) << 32) | u64::from(hp));
                }
            }
        }
        Fallback::Shaders => {
            for cmd in &scene.commands {
                if let C::Shader { shader, .. } = cmd {
                    h = mix_u64(h, shader.id);
                }
            }
        }
        Fallback::GlyphCurves => {
            for cmd in &scene.commands {
                if let C::Text {
                    text,
                    font: Some(face),
                    weight,
                    axes,
                    ..
                } = cmd
                {
                    h = hash_text_run(h, face.content_hash(), *weight, axes, text);
                }
            }
            visit_scene_draws(scene, &mut |d| {
                if let D::Text(dt) = d {
                    let fh = dt.font.as_ref().map_or(0, |f| f.content_hash());
                    h = hash_text_run(h ^ 0x9e37_79b9_7f4a_7c15, fh, dt.weight, &dt.axes, &dt.text);
                }
            });
        }
        Fallback::ColorRamps => {
            for cmd in &scene.commands {
                match cmd {
                    C::Quad { fill, stroke, .. } => {
                        if let Some(p) = fill {
                            h = h_paint(h, p);
                        }
                        if let Some(b) = stroke {
                            h = h_paint(h, &b.paint);
                        }
                    }
                    C::Weld {
                        stroke: Some(b), ..
                    } => h = h_paint(h, &b.paint),
                    C::Image { image, .. } if !image.ramp().is_empty() => {
                        h = h_stops(h, image.ramp())
                    }
                    C::Shader {
                        ramp: Some(stops), ..
                    } => h = h_stops(h, stops),
                    C::PushLayer { mask: Some(p), .. } => h = h_paint(h, p),
                    _ => {}
                }
            }
            visit_scene_draws(scene, &mut |d| match d {
                D::Fill { paint, .. }
                | D::Stroke { paint, .. }
                | D::Polyline { paint, .. }
                | D::Wedge { paint, .. } => h = h_paint(h, paint),
                D::Image { image, .. } if !image.ramp().is_empty() => h = h_stops(h, image.ramp()),
                _ => {}
            });
        }
    }
    h
}

/// Complete drop-in MORF plugin editor owning window, driver, software renderer, and pixel buffer.
/// The host's XKB key forwarding, as [`MorfEditor::on_passed_xkb_key`] set it.
struct XkbForward(Box<dyn FnMut([u32; 3], bool)>);
impl std::fmt::Debug for XkbForward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("XkbForward")
    }
}

/// Callback invoked when an unsolicited OS [`NativeEvent::ScaleChanged`] (`host_scale_override.is_none()`)
/// updates the window's scale while keeping logical `(width, height)`.
type HostScaleChangedFn = Box<dyn FnMut(f64, f64, (u32, u32)) -> bool>;

struct HostScaleChanged(HostScaleChangedFn);
impl std::fmt::Debug for HostScaleChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostScaleChanged")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowRole {
    Main,
    Child,
    TopLevel,
}
impl WindowRole {
    fn label(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Child => "child",
            Self::TopLevel => "top_level",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardPurpose {
    PasteShortcut,
    ClipboardRead,
}

const MAX_STALE_CLIPBOARD_JOBS: usize = 4;

#[derive(Debug)]
struct ActiveClipboardSlot {
    token: u64,
    focus_epoch: u64,
    target_focus: Option<morf::Id>,
    started_at_ms: u64,
    timeout_reported: bool,
    job: morf_os::native_window::ClipboardJob,
}

#[derive(Debug, Clone, Copy, Default)]
struct PumpSummary {
    needs_expose: bool,
    had_input_events: bool,
    poll_pause: Duration,
}

const fn map_cpu_alpha_mode(
    mode: morf_hal_native::resilience::CpuAlphaMode,
) -> morf_os::CpuAlphaMode {
    match mode {
        morf_hal_native::resilience::CpuAlphaMode::Straight => morf_os::CpuAlphaMode::Straight,
        morf_hal_native::resilience::CpuAlphaMode::Premultiplied => {
            morf_os::CpuAlphaMode::Premultiplied
        }
    }
}

#[derive(Debug)]
pub struct MorfEditor<V: View> {
    /// Boxed: `Ui` is ~11 KB, and editors move through `Result`s and thread closures by value.
    window: NativeWindow,
    driver: Box<Driver<V>>,
    renderer: SoftwareRenderer,
    pixmap: Pixmap,
    guard: CallbackGuard,
    gpu: GpuPresenter,
    gpu_encoder: GpuSceneEncoder,
    compute: GpuComputeHandle,
    ramp_staging: Vec<u8>,
    curve_staging: Vec<u8>,
    last_gpu_receipt: Option<GpuSubmitReceipt>,
    fallbacks: FallbackCounts,
    presentation: PresentationState,
    atlas: GpuAtlasState,
    last_refused_scale_request: Option<(u64, (u32, u32))>,
    gpu_init_status: GpuInitStatus,
    present_config: Option<PresentConfig>,
    #[cfg(test)]
    allow_cpu_fallback: bool,
    #[cfg(test)]
    test_surface_handle: Option<RawSurfaceHandle>,
    #[cfg(test)]
    cpu_rasterize_count: usize,
    eff_scale: f32,
    events: Vec<NativeEvent>,
    frame_edits: VecDeque<(morf::Id, Edit)>,
    input: morf::InputState,
    pending_paste_slot: Option<ActiveClipboardSlot>,
    pending_read_slot: Option<ActiveClipboardSlot>,
    stale_clipboard_jobs: VecDeque<morf_os::native_window::ClipboardJob>,
    next_clipboard_token: u64,
    focus_epoch: u64,
    last_logical_focus: Option<morf::Id>,
    focus_requested: bool,
    focus_retry_used_epoch: Option<u64>,
    keyboard_focused: bool,
    self_releasing_focus: bool,
    ime_composing: bool,
    last_ime_rect: Option<morf_os::LogicalRect>,
    last_ime_scale_bits: u64,
    #[cfg(test)]
    ime_rect_updates: usize,
    /// The keys the editor keeps, as last published to the window.
    key_claims: morf_os::KeyClaims,
    /// Hands a Wayland key the editor passed to the host's XKB key forwarding: `[keycode, keysym, mods]`, pressed.
    xkb_forward: Option<XkbForward>,
    /// Notifies an embedding DAW host when unsolicited OS DPI changes (`host_scale_override.is_none()`).
    host_scale_changed: Option<HostScaleChanged>,
    last_animating: bool,
    close_requested: bool,
    width: u32,
    height: u32,
    phys_width: u32,
    phys_height: u32,
    /// Most recently recorded `(display_hz, display_scale_pct)` telemetry pair.
    last_recorded_display_metrics: Option<(u32, u32)>,
    /// Last sRGB 8-bit RGBA background color pushed to `NativeWindow::set_background_color`.
    last_window_bg_rgba: Option<[u8; 4]>,
    declared_min: (u32, u32),
    max_size: Option<(u32, u32)>,
    scale: f64,
    host_scale_override: Option<f64>,
    backdrop: Backdrop,
    pending_intent: Rc<RefCell<Option<UserIntent>>>,
    /// Inbound OS file-drop session state (enter payload and last hover position).
    dnd: DragCoordinator,
    pace: ResizePace,
    diag_session: Option<moose_core::diagnostics::SessionHandle>,
    /// Explicitly bound diagnostics session for `ui_health_v1` emission (populated strictly from
    /// active explicit TLS or `bind_diagnostics_session` / `set_diag_session_slot`, NEVER from
    /// `PROCESS_ACTIVE_SESSION`).
    ui_health_session: Option<moose_core::diagnostics::SessionHandle>,
    diag_session_slot: Option<Rc<RefCell<DiagSessionSlot>>>,
    diag_session_gen: u64,
    /// Watchdog probe over frame and event handling (`hang` report if one is stuck).
    ui_probe: moose_core::diagnostics::HangProbe,
    /// When this editor opened, and how many pointer events reached it since; reported on
    /// drop so "input never arrives" (`unresponsive`) can be detected.
    opened_at: std::time::Instant,
    pub(crate) window_role: WindowRole,
    pointer_events: u64,
    first_frame_submitted_reported: bool,
    first_frame_present_ok_reported: bool,
    first_visible_recheck: Option<Instant>,
    eligible_elapsed: Duration,
    last_blocker: Option<&'static str>,
    eligible_since: Option<Instant>,
    last_transition: &'static str,
    submitted_frames: u64,
    shown_frames: u32,
    present_counter: Option<Arc<AtomicU64>>,
    busy_frames: u32,
    hidden_frames: u32,
    retry_frames: u32,
    /// Last observed `GpuPresenter::confirmed_present_frames()` count on async-present backends.
    last_confirmed_gpu_presents: u64,
    // Headless tests inject the error that the native HAL normally latches.
    #[cfg(test)]
    async_gpu_error_pending: AtomicBool,
    never_visible_reported: bool,
    wall_clock_visibility_timeout_reported: bool,
    initial_tick_error: Option<String>,
    reported_encode_fallbacks: u8,
    /// Boxed: keeps `MorfEditor` stack frames compact (`<= 2 KiB` heap, zero per-frame allocs).
    ui_health: Box<crate::ui_health::UiHealthMonitor>,
    /// Per-editor action acknowledgment counter scoped strictly to this editor (and its windows).
    action_scope: crate::ui_health::EditorActionScope,
    expected_viewport_size: [u32; 2],
    explicitly_hidden: bool,
    pending_user_focus_intent: bool,
    deferred_click_focus_rejection_ms: Option<u64>,
    #[cfg(test)]
    ui_health_clock_ms: Option<u64>,
    #[cfg(test)]
    ui_health_frame_ms_override: Option<u64>,
    #[cfg(test)]
    ui_health_test_sink: Option<Rc<RefCell<Vec<moose_core::diagnostics::UiHealthRecord>>>>,
    #[cfg(feature = "hot-reload")]
    hot_reload: ShaderHotReloader,
}

/// Debug-only on-frame shader file watcher: checks mtimes of `shader!(file = ...)` paths on frames the editor
/// already draws (zero polling threads or extra wake-ups), recompiles with `morf-shade-compiler`, swaps the GPU
/// SPIR-V id/words, and points the CPU route at the IR interpreter. A compile error keeps the last good shader.
#[cfg(feature = "hot-reload")]
#[derive(Debug, Default)]
pub struct ShaderHotReloader {
    entries: Vec<WatchEntry>,
    seen_ids: Vec<u64>,
}

#[cfg(feature = "hot-reload")]
#[derive(Debug)]
struct WatchEntry {
    base_id: u64,
    path: &'static str,
    mtime: Option<std::time::SystemTime>,
    len: u64,
    generation: u64,
    active: Option<CompiledShader>,
    last_error: Option<String>,
}

#[cfg(feature = "hot-reload")]
#[derive(Debug)]
struct CompiledShader {
    id: u64,
    spirv: Vec<u32>,
    msl: String,
    hlsl: String,
    reads_time: bool,
}

#[cfg(feature = "hot-reload")]
impl ShaderHotReloader {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn compile_entry(
        shader: &morf::ShaderDesc,
        path: &str,
        generation: u64,
    ) -> Result<(CompiledShader, morf::ShaderCpuOverride), String> {
        let src = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        let module = morf_shade_compiler::compile(&src).map_err(|e| format!("{path}: {e}"))?;
        let layout_ok = module.params.len() == shader.params.len()
            && module.params.iter().zip(shader.params).all(|(w, r)| {
                w.name == r.name && w.offset == r.offset && w.ty.n() == r.len as usize
            });
        if !layout_ok {
            return Err(format!(
                "{path}: `struct Params` no longer matches the compiled Rust struct"
            ));
        }
        if module.uses_extended_header() != shader.extended {
            return Err("hot-reload changed extended header layout (Pointer/Radii/Resources); recompile required".into());
        }
        let (spirv, msl, hlsl, reads_time) = (
            morf_shade_compiler::spirv(&module),
            morf_shade_compiler::msl(&module),
            morf_shade_compiler::hlsl(&module),
            module.reads_time,
        );
        let mix = shader.id ^ generation.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let id = if mix == shader.id { mix ^ 1 } else { mix };
        let ir = Arc::new(module);
        let cpu = morf::ShaderCpuOverride::new(move |inp, params| {
            let ext = morf_shade_compiler::ExtendedInputs {
                base: morf_shade_compiler::Inputs {
                    local: inp.local,
                    size: inp.size,
                    uv: inp.uv,
                    sdf: inp.sdf,
                    coverage: inp.coverage,
                    time: inp.time,
                    scale: inp.scale,
                },
                pointer: inp.pointer,
                hovered: inp.hovered,
                radii: inp.radii,
            };
            let res = morf_shade_compiler::SampleResources {
                data: inp.data,
                data_size: inp.data_size,
                image: inp.image,
                image_size: inp.image_size,
                ramp: inp.ramp,
            };
            morf_shade_compiler::interpret_extended(&ir, &ext, &res, params)
        });
        Ok((
            CompiledShader {
                id,
                spirv,
                msl,
                hlsl,
                reads_time,
            },
            cpu,
        ))
    }

    /// Checks file mtimes for every file-backed `PaintCmd::Shader` in `scene` once per drawn frame. Returns `true`
    /// if at least one shader compiled and swapped (caller should force a full GPU frame).
    pub fn poll_scene(
        &mut self,
        scene: &morf::ResolvedScene,
        renderer: &mut SoftwareRenderer,
    ) -> bool {
        self.seen_ids.clear();
        let mut reloaded = false;
        for cmd in &scene.commands {
            let morf::PaintCmd::Shader { shader, .. } = cmd else {
                continue;
            };
            let Some(path) = shader.source_path else {
                continue;
            };
            if self.seen_ids.contains(&shader.id) {
                continue;
            }
            self.seen_ids.push(shader.id);
            let Ok(meta) = std::fs::metadata(path) else {
                continue;
            };
            let stamp = (meta.modified().ok(), meta.len());
            let Some(entry) = self.entries.iter_mut().find(|e| e.base_id == shader.id) else {
                self.entries.push(WatchEntry {
                    base_id: shader.id,
                    path,
                    mtime: stamp.0,
                    len: stamp.1,
                    generation: 0,
                    active: None,
                    last_error: None,
                });
                continue;
            };
            if (entry.mtime, entry.len) == stamp {
                continue;
            }
            (entry.mtime, entry.len) = stamp;
            let next_gen = entry.generation.wrapping_add(1).max(1);
            match Self::compile_entry(shader, entry.path, next_gen) {
                Ok((compiled, cpu)) => {
                    entry.generation = next_gen;
                    renderer.set_shader_override(shader.id, cpu);
                    entry.active = Some(compiled);
                    entry.last_error = None;
                    reloaded = true;
                }
                Err(msg) => {
                    eprintln!("morf hot-reload `{}`: {msg}", shader.name);
                    entry.last_error = Some(msg);
                }
            }
        }
        reloaded
    }

    fn entry(&self, base_id: u64) -> Option<&WatchEntry> {
        self.entries.iter().find(|e| e.base_id == base_id)
    }

    /// Maps a base [`morf_hal_native::GpuShader`] to the hot-reloaded SPIR-V/MSL/HLSL if active.
    #[must_use]
    pub fn resolve_gpu<'a>(
        &'a self,
        base: morf_hal_native::GpuShader<'a>,
    ) -> morf_hal_native::GpuShader<'a> {
        self.entry(base.id)
            .and_then(|e| e.active.as_ref())
            .map_or(base, |a| morf_hal_native::GpuShader {
                id: a.id,
                spirv: &a.spirv,
                msl: &a.msl,
                hlsl: &a.hlsl,
            })
    }

    /// Resolves a whole encoder shader table against active hot-reload overrides.
    #[must_use]
    pub fn resolve_gpu_list<'a>(
        &'a self,
        base: &[morf_hal_native::GpuShader<'a>],
    ) -> Vec<morf_hal_native::GpuShader<'a>> {
        base.iter().map(|&sh| self.resolve_gpu(sh)).collect()
    }

    /// Most recent compile/IO error for `base_id`, cleared once a valid edit compiles.
    #[must_use]
    pub fn last_error(&self, base_id: u64) -> Option<&str> {
        self.entry(base_id).and_then(|e| e.last_error.as_deref())
    }

    /// Number of successful hot reloads applied to `base_id` (0 before the first valid edit).
    #[must_use]
    pub fn generation(&self, base_id: u64) -> u64 {
        self.entry(base_id).map_or(0, |e| e.generation)
    }

    #[must_use]
    fn any_reads_time(&self, scene: &morf::ResolvedScene) -> bool {
        scene.commands.iter().any(|c| matches!(c, morf::PaintCmd::Shader { shader, .. } if self.entry(shader.id).and_then(|e| e.active.as_ref()).is_some_and(|a| a.reads_time)))
    }
}

/// At most one frame per refresh interval for a window whose size moved. The size is applied when it arrives; a
/// resize inside the interval after the last resize frame waits for the interval to close, and that frame draws
/// whatever size the window has by then. Ported from zgui (Apache-2.0, `crates/zgui-runtime/src/window/resize.rs`
/// `ResizePace`).
#[derive(Clone, Copy, Debug, Default)]
struct ResizePace {
    /// Seconds of `tick` time.
    clock: f64,
    /// When the last frame that drew a new size began.
    answered: Option<f64>,
    owed: bool,
    /// `dt` and exposes of the frames a resize deferred, handed to the frame that runs.
    deferred_dt: f64,
    deferred_expose: bool,
}

impl ResizePace {
    fn too_soon(&self, interval: f64) -> bool {
        self.owed
            && self
                .answered
                .is_some_and(|last| self.clock - last < interval - 1e-6)
    }

    /// Records a frame for the current size. A frame within a quarter interval of its deadline is stamped at the
    /// deadline, so the loop's wake latency does not push every later deadline back.
    fn answered(&mut self, interval: f64) {
        if !std::mem::take(&mut self.owed) {
            return;
        }
        let due = self.answered.map(|last| last + interval);
        self.answered = Some(
            due.filter(|&d| self.clock >= d && self.clock - d < interval / 4.0)
                .unwrap_or(self.clock),
        );
    }
}

impl<V: View> Drop for MorfEditor<V> {
    fn drop(&mut self) {
        self.with_diag_session_mut(|this| {
            this.maybe_report_ui_never_visible(Instant::now());
            if let Some(session) = &this.diag_session {
                let open_ms =
                    u64::try_from(this.opened_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                session.record_editor_visit(open_ms, this.pointer_events);
            }
            this.invalidate_pending_clipboard();
            this.gpu.detach_surface();
            this.driver.cancel();
        });
    }
}

static GPU_PROBE_LOCK: Mutex<()> = Mutex::new(());

/// Epoch suffix baked into the crash-sentinel fingerprint so previously poisoned sentinel files
/// from older buggy builds never permanently brick GPU rendering after an update.
const SENTINEL_FINGERPRINT_EPOCH: &str = "v2";

/// Named Win32 mutex serializing GPU crash-sentinel probes across distinct plugin DLLs inside the
/// same DAW host process (and user session) so concurrent plugins never falsely trip each other.
const GPU_PROBE_OS_MUTEX: &str = "Local\\MatariMorfGpuProbeMutex";
const GPU_PROBE_OS_MUTEX_TIMEOUT_MS: u32 = 10_000;

/// Maximum consecutive `DeviceLost` events (including across successful `rebuild_backend()` calls
/// before a sustained stable window) before retiring permanently to CPU fallback.
const MAX_CONSECUTIVE_DEVICE_LOSS_REBUILDS: u32 = 3;
/// Consecutive hardware-dispatched GPU frames required after a `DeviceLost` rebuild before
/// clearing `consecutive_device_losses`.
const DEVICE_LOSS_STABLE_FRAMES: u32 = 60;
/// Wall-clock stability window after a `DeviceLost` rebuild before clearing
/// `consecutive_device_losses`.
const DEVICE_LOSS_STABLE_WINDOW: Duration = Duration::from_secs(30);

/// Maximum consecutive surface re-attach attempts after transient `FfiError::Backend(_)` errors
/// before permanently staying on CPU presentation.
const MAX_GPU_REATTACH_ATTEMPTS: u8 = 3;

/// Returns `true` when an initial swapchain attachment failure on a ready surface is a transient
/// Vulkan or DXGI/D3D11 error that should arm bounded re-attach retries on subsequent passes:
/// - Vulkan: `VK_ERROR_INITIALIZATION_FAILED` (`-3`), `VK_ERROR_SURFACE_LOST_KHR` (`-1_000_000_000`),
///   `VK_ERROR_NATIVE_WINDOW_IN_USE_KHR` (`-1_000_000_001`), `VK_ERROR_OUT_OF_DATE_KHR` (`-1_000_001_004`)
/// - D3D11/DXGI: `DXGI_ERROR_INVALID_CALL` (`0x887A0001`), `DXGI_ERROR_DEVICE_REMOVED` (`0x887A0005`),
///   `DXGI_ERROR_DEVICE_RESET` (`0x887A0007`), `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE` (`0x887A0022`).
fn is_transient_initial_surface_attach_error(err: &FfiError) -> bool {
    const DXGI_ERROR_INVALID_CALL: i32 = 0x887A_0001u32 as i32;
    const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
    const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;
    const DXGI_ERROR_NOT_CURRENTLY_AVAILABLE: i32 = 0x887A_0022u32 as i32;
    matches!(
        err,
        FfiError::Vulkan {
            result: -3 | -1_000_000_000 | -1_000_000_001 | -1_000_001_004,
            ..
        } | FfiError::D3d11 {
            hresult: DXGI_ERROR_INVALID_CALL
                | DXGI_ERROR_DEVICE_REMOVED
                | DXGI_ERROR_DEVICE_RESET
                | DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
            ..
        }
    )
}

/// Whether a surface-attach error is a transient swapchain availability condition (such as
/// `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE` `0x887A0022` during DWM/driver transition) that should
/// defer and retry cleanly within the bounded re-attach budget before recording a GPU failure.
fn is_deferrable_surface_attach_error(err: &FfiError) -> bool {
    err.classify() == GpuErrorClass::SwapchainOutOfDate
}

/// Whether a GPU probe error represents an expected no-hardware-GPU environment (such as a Linux VM
/// or headless container with no Vulkan ICD returning `VK_ERROR_INCOMPATIBLE_DRIVER` `-9` or
/// `VK_ERROR_EXTENSION_NOT_PRESENT` `-7` from `vkCreateInstance`) rather than a hardware fault.
fn is_benign_probe_error(err: Option<&FfiError>) -> bool {
    matches!(
        err,
        None | Some(FfiError::NoHardwareAdapter(_))
            | Some(FfiError::Vulkan {
                call: "vkCreateInstance",
                result: -9 | -7,
            })
    )
}

/// Whether `set_visible(true)` on a Wayland editor should schedule a GPU surface re-attach.
/// Mirrors the `ParallelCpu` exclusion in `tick_with_poll` so software-only sessions never trigger
/// spurious `try_rebuild_gpu_backend()` faults on remap.
const fn should_reattach_wayland_on_show(
    gpu_policy: GpuPolicy,
    gpu_surface_attached: bool,
    backend: GpuActiveBackend,
) -> bool {
    !gpu_policy.is_cpu_locked()
        && !gpu_surface_attached
        && !matches!(backend, GpuActiveBackend::ParallelCpu)
}

fn record_init_gpu_error(
    stage: &str,
    err: &FfiError,
    atlas_side: u32,
    staging_capacity: u64,
    action: &str,
    detail: &str,
) {
    diagnostics::log_event("error", stage, detail);
    let (api_call, domain, code) = err.structured_parts();
    moose_core::diagnostics::record_gpu_error(&GpuErrorDetail {
        stage,
        api_call,
        domain,
        code,
        pipeline_id: "",
        pixel_format: "",
        prims: 0,
        draws: 0,
        atlas_size: [atlas_side; 2],
        upload_bytes: 0,
        staging_capacity,
        attempt: 0,
        action,
        message: detail,
    });
}

#[cfg(any(target_os = "linux", test))]
fn format_surface_attach_failed_detail_linux(
    backend: GpuActiveBackend,
    err: &FfiError,
    pw: u32,
    ph: u32,
    attempt: Option<u8>,
    wayland_display: bool,
) -> String {
    let wd = u8::from(wayland_display);
    let att = attempt.map_or_else(String::new, |n| {
        format!("attempt {n}/{MAX_GPU_REATTACH_ATTEMPTS}, ")
    });
    format!("{backend:?}: {err} ({att}wayland_display={wd}, size={pw}x{ph})")
}

fn format_surface_attach_failed_detail(
    backend: GpuActiveBackend,
    err: &FfiError,
    phys_width: u32,
    phys_height: u32,
    attempt: Option<u8>,
) -> String {
    #[cfg(target_os = "linux")]
    {
        format_surface_attach_failed_detail_linux(
            backend,
            err,
            phys_width,
            phys_height,
            attempt,
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (phys_width, phys_height);
        match attempt {
            Some(n) => format!("{backend:?}: {err} (attempt {n}/{MAX_GPU_REATTACH_ATTEMPTS})"),
            None => format!("{backend:?}: {err}"),
        }
    }
}

const FORCE_CPU_FILTER: AdapterFilter = AdapterFilter {
    prefer_discrete: false,
    min_vram_bytes: u64::MAX,
    allow_virtual_gpu: false,
    present_to: None,
};

#[cfg(test)]
fn platform_driver_fingerprint() -> (&'static str, DriverFingerprint) {
    let probe = platform_adapter_probe();
    (probe.backend, probe.fingerprint)
}

fn platform_adapter_probe() -> AdapterProbeInfo {
    let mut probe = GpuPresenter::probe_driver_fingerprint();
    probe.fingerprint = probe
        .fingerprint
        .with_epoch_suffix(SENTINEL_FINGERPRINT_EPOCH);
    probe
}

/// Registers only the always-needed startup atlases (`GLYPH_CURVES`, `COLOR_RAMP`), deferring
/// `IMAGES` (16 MiB) and `SHADER_DATA` (4 MiB) until the first actual image/compute/data upload.
/// All native HALs bind 1×1 dummy textures for unregistered atlases.
fn register_default_atlases_with(
    local_budget_remaining: Option<u64>,
    mut register: impl FnMut(AtlasTextureDesc) -> Result<(), FfiError>,
) -> Result<u32, (AtlasTextureId, FfiError)> {
    let descs = [
        AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES),
        AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP),
    ];
    for desc in descs {
        let id = desc.id;
        register(desc).map_err(|err| (id, err))?;
    }
    Ok(crate::images::initial_image_atlas_side(
        local_budget_remaining,
    ))
}

/// Lazily registers `AtlasTextureId::IMAGES`, stepping down from `preferred_side` to
/// `MIN_IMAGE_TEXTURE_SIDE` if the device rejects the larger texture or hits OOM.
fn register_images_atlas_with(
    preferred_side: u32,
    storage: bool,
    mut register: impl FnMut(AtlasTextureDesc) -> Result<(), FfiError>,
) -> Result<u32, FfiError> {
    let min_side = crate::images::MIN_IMAGE_TEXTURE_SIDE;
    let first = preferred_side.max(min_side);
    let desc = |side| AtlasTextureDesc::images(AtlasTextureId::IMAGES, side).with_storage(storage);
    match register(desc(first)) {
        Ok(()) => Ok(first),
        Err(_) if first > min_side => register(desc(min_side)).map(|()| min_side),
        Err(err) => Err(err),
    }
}

fn register_default_atlases(gpu: &mut GpuPresenter) -> Result<u32, (AtlasTextureId, FfiError)> {
    let budget = gpu.local_budget_remaining();
    register_default_atlases_with(budget, |desc| gpu.register_atlas(desc))
}

#[inline(never)]
fn record_gpu_probe_result(gpu: &GpuPresenter, fallback_driver_version: &str) {
    let caps = gpu.capabilities();
    let adapter = gpu.adapter_name();
    let driver_version = {
        let reported = gpu.adapter_driver_version();
        if reported.is_empty() {
            fallback_driver_version
        } else {
            reported
        }
    };
    let (vram_mb, shared_mb) = gpu.adapter_memory_mb();
    let (vendor_id, device_id) = gpu.adapter_pci_ids();
    let backend_label = format!("{:?} ({})", caps.backend, caps.device_name);
    moose_core::diagnostics::record_gpu_info(&backend_label, adapter, driver_version);
    moose_core::diagnostics::record_gpu_details(vram_mb, shared_mb, vendor_id, device_id);
    moose_core::diagnostics::record_milestone(
        moose_core::diagnostics::Milestone::GpuDeviceOk,
        &format!("{backend_label}: {adapter}"),
    );
}

#[cfg(test)]
fn init_gpu_with_sentinel<S: SentinelStore>(
    sentinel: &mut CrashSentinel<S>,
    force_cpu: bool,
    probe_fn: impl FnOnce() -> GpuPresenter,
) -> (GpuPresenter, bool, GpuInitStatus) {
    let probe = platform_adapter_probe();
    init_gpu_with_probe(sentinel, force_cpu, probe, probe_fn)
}

fn init_gpu_with_probe<S: SentinelStore>(
    sentinel: &mut CrashSentinel<S>,
    force_cpu: bool,
    probe: AdapterProbeInfo,
    probe_fn: impl FnOnce() -> GpuPresenter,
) -> (GpuPresenter, bool, GpuInitStatus) {
    let cpu_only = || GpuPresenter::probe_with_filter(&FORCE_CPU_FILTER);
    let AdapterProbeInfo {
        backend,
        has_hw_adapter,
        fingerprint: fp,
    } = probe;
    let status_for = |gpu: &GpuPresenter| {
        if gpu.capabilities().backend != GpuActiveBackend::ParallelCpu {
            GpuInitStatus::Active
        } else if has_hw_adapter {
            GpuInitStatus::InitFailed
        } else {
            GpuInitStatus::NoHardwareAdapter
        }
    };
    moose_core::diagnostics::record_milestone(
        moose_core::diagnostics::Milestone::GpuProbeEnter,
        backend,
    );
    if force_cpu {
        diagnostics::log_event(
            "info",
            "gpu.probe_skipped",
            &format!("{backend}: UserForcedSoftware"),
        );
        return (cpu_only(), true, GpuInitStatus::UserForcedCpu);
    }
    // Serialize `is_tripped` + `probe` across threads and sibling plugin DLLs using the sentinel's lock_dir.
    let _in_proc_guard = lock_unpoison(&GPU_PROBE_LOCK);
    let _os_guard = morf_os::native_window::acquire_named_mutex_in(
        sentinel.store().lock_dir(),
        GPU_PROBE_OS_MUTEX,
        GPU_PROBE_OS_MUTEX_TIMEOUT_MS,
    );
    match PresentationPolicy::select(force_cpu, has_hw_adapter, sentinel.is_tripped(&fp), backend) {
        PresentationPath::SoftwareCpuFallback(reason) => {
            use morf_hal_native::resilience::PresentationFallbackReason as R;
            diagnostics::log_event(
                "info",
                "gpu.probe_skipped",
                &format!("{backend}: {reason:?}"),
            );
            let status = match reason {
                R::UserForcedSoftware => GpuInitStatus::UserForcedCpu,
                R::NoHardwareAdapter | R::LegacyDriverTier1 => GpuInitStatus::NoHardwareAdapter,
                R::SentinelTripped => GpuInitStatus::InitFailed,
            };
            (cpu_only(), true, status)
        }
        PresentationPath::Hardware(_) => {
            let (mut probe_opt, mut probed) = (Some(probe_fn), None::<GpuPresenter>);
            match sentinel.probe(&fp, || {
                if let Some(f) = probe_opt.take() {
                    probed = Some(f());
                }
                Ok::<(), ()>(())
            }) {
                Ok(()) => {
                    let gpu = probed.unwrap_or_else(cpu_only);
                    let cap = gpu.capabilities();
                    diagnostics::log_event(
                        "info",
                        "gpu.probe_ok",
                        &format!(
                            "{:?} ({}): {}",
                            cap.backend,
                            cap.device_name,
                            gpu.adapter_name()
                        ),
                    );
                    let status = status_for(&gpu);
                    (gpu, false, status)
                }
                Err(ProbeError::AlreadyTripped) => {
                    let detail = format!("{backend}: already tripped");
                    diagnostics::log_event("warn", "gpu.sentinel_tripped", &detail);
                    moose_core::diagnostics::record_gpu_failure("gpu.sentinel_tripped", &detail);
                    (cpu_only(), true, GpuInitStatus::InitFailed)
                }
                Err(ProbeError::Panicked(msg)) => {
                    let detail = format!("{backend}: {msg}");
                    diagnostics::log_event("error", "gpu.probe_panicked", &detail);
                    moose_core::diagnostics::record_gpu_failure("gpu.probe_panicked", &detail);
                    eprintln!("morf GPU probe panicked ({backend}): {msg}");
                    (cpu_only(), true, GpuInitStatus::InitFailed)
                }
                Err(ProbeError::StoreError(msg)) => {
                    diagnostics::log_event("warn", "gpu.sentinel_store_error", &msg);
                    let gpu = probed
                        .or_else(|| probe_opt.map(|f| f()))
                        .unwrap_or_else(cpu_only);
                    let status = status_for(&gpu);
                    (gpu, false, status)
                }
                Err(ProbeError::Failed(())) => (cpu_only(), true, GpuInitStatus::InitFailed),
            }
        }
    }
}

fn display_metrics(window: &NativeWindow, scale: f64) -> (u32, u32) {
    let hz = window.refresh_hz().round().clamp(0.0, f64::from(u32::MAX)) as u32;
    let scale_pct = (scale * 100.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
    (hz, scale_pct)
}

const fn to_native_surface(h: RawSurfaceHandle) -> NativeSurface {
    match h {
        RawSurfaceHandle::Xlib { display, window } => NativeSurface::Xlib { display, window },
        RawSurfaceHandle::Wayland { display, surface } => {
            NativeSurface::Wayland { display, surface }
        }
        RawSurfaceHandle::Metal { ns_view } => NativeSurface::Metal { ns_view },
        RawSurfaceHandle::Win32 { hinstance, hwnd } => NativeSurface::Win32 { hinstance, hwnd },
    }
}

/// Pure decision helper for the Wayland `wl_shm` protocol guard: returns `true` ONLY when a live
/// Wayland surface is still attached to a non-CPU GPU swapchain. Windows, macOS, X11, headless,
/// detached surfaces, and `ParallelCpu` backends must never suppress `present_cpu()`.
const fn should_skip_cpu_present_for_wayland(
    gpu_surface_attached: bool,
    backend: GpuActiveBackend,
    surface: Option<RawSurfaceHandle>,
) -> bool {
    gpu_surface_attached
        && !matches!(backend, GpuActiveBackend::ParallelCpu)
        && matches!(surface, Some(RawSurfaceHandle::Wayland { .. }))
}

fn env_flag_truthy(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}

/// `true` when the host explicitly opted into running a software GPU rasterizer (CI / diagnostics).
fn software_gpu_opt_in() -> bool {
    env_flag_truthy("MORF_ALLOW_WARP")
        || env_flag_truthy("MORF_FORCE_WARP")
        || env_flag_truthy("MORF_ALLOW_SOFTWARE_GPU")
}

/// Returns `true` when a probed GPU software rasterizer (e.g. D3D11 WARP or llvmpipe) should
/// automatically degrade to MORF's native CPU `TileGrid` `SoftwareRenderer` to prevent
/// multi-second software shader compilation stalls (`hang:ui.frame`).
const fn should_degrade_software_gpu_to_cpu(
    is_gpu_software_rasterizer: bool,
    allow_software_gpu: bool,
    require_gpu: bool,
) -> bool {
    is_gpu_software_rasterizer && !allow_software_gpu && !require_gpu
}

/// An id as screen readers store it. Ids are interned for the life of the program, so the address of
/// the name is unique and never 0.
fn access_id(id: morf::Id) -> u64 {
    id.as_str().as_ptr() as u64
}

impl<V: View> MorfEditor<V> {
    pub fn open(
        parent: ParentWindow,
        width: u32,
        height: u32,
        scale: f64,
        title: &str,
        view: V,
    ) -> Result<Self, WindowError> {
        Self::open_with_options(
            parent,
            width,
            height,
            scale,
            title,
            Backdrop::Opaque,
            WindowOpenOptions::default(),
            view,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors MorfEditor::open plus backdrop and WindowOpenOptions"
    )]
    pub fn open_with_options(
        parent: ParentWindow,
        width: u32,
        height: u32,
        scale: f64,
        title: &str,
        backdrop: Backdrop,
        mut options: WindowOpenOptions,
        view: V,
    ) -> Result<Self, WindowError> {
        if width == 0 || height == 0 {
            return Err(WindowError::InvalidDimensions);
        }
        if options.backdrop == Backdrop::Opaque && backdrop != Backdrop::Opaque {
            options.backdrop = backdrop;
        }
        let req_scale = clamp_scale(scale, 1.0);
        moose_core::diagnostics::record_milestone(
            moose_core::diagnostics::Milestone::WindowCreateEnter,
            &format!("{width}x{height}"),
        );
        let window = NativeWindow::open_with_options(
            parent,
            physical_dim(width, req_scale),
            physical_dim(height, req_scale),
            title,
            options,
        )?;
        let granted = window.granted_backdrop();
        moose_core::diagnostics::record_milestone(
            moose_core::diagnostics::Milestone::WindowCreateOk,
            &format!("{granted:?}"),
        );
        let route = crate::ui_health::route_for_parent(parent);
        Self::from_window(window, width, height, scale, granted, view).map(|mut editor| {
            editor.set_ui_health_identity(moose_core::diagnostics::UiWindowRole::Main, route, 0);
            editor
        })
    }

    /// Wraps an already-opened [`NativeWindow`] (such as a nested Wayland or plugin top-level window).
    pub fn from_window(
        window: NativeWindow,
        width: u32,
        height: u32,
        scale: f64,
        backdrop: Backdrop,
        view: V,
    ) -> Result<Self, WindowError> {
        Self::from_window_with_compute(
            window,
            width,
            height,
            scale,
            backdrop,
            GpuComputeHandle::new_unavailable(),
            move |_| view,
        )
    }

    /// Wraps an already-opened [`NativeWindow`], syncing `compute` with the probed GPU backend BEFORE
    /// `build_view` executes so views inspecting `compute.is_available()` during construction see live status.
    pub fn from_window_with_compute(
        window: NativeWindow,
        width: u32,
        height: u32,
        scale: f64,
        backdrop: Backdrop,
        compute: GpuComputeHandle,
        build_view: impl FnOnce(&GpuComputeHandle) -> V,
    ) -> Result<Self, WindowError> {
        let host_override = window.host_scale_override();
        Self::from_window_with_compute_and_host_scale(
            window,
            width,
            height,
            scale,
            host_override,
            backdrop,
            compute,
            build_view,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor forwarding optional host_scale_override alongside compute handle"
    )]
    pub(crate) fn from_window_with_compute_and_host_scale(
        window: NativeWindow,
        width: u32,
        height: u32,
        scale: f64,
        host_scale_override: Option<f64>,
        backdrop: Backdrop,
        compute: GpuComputeHandle,
        build_view: impl FnOnce(&GpuComputeHandle) -> V,
    ) -> Result<Self, WindowError> {
        let force_cpu = diagnostics::gpu_forced_cpu();
        let raw = window.raw_surface_handle();
        let filter = AdapterFilter {
            present_to: raw.map(to_native_surface),
            ..AdapterFilter::default()
        };
        let probe = move || GpuPresenter::probe_with_filter(&filter);
        let adapter_probe = platform_adapter_probe();
        macro_rules! open_with {
            ($store:expr) => {{
                let mut s = CrashSentinel::new($store);
                Self::from_window_with_probe_and_sentinel(
                    window,
                    width,
                    height,
                    scale,
                    host_scale_override,
                    backdrop,
                    compute,
                    force_cpu,
                    adapter_probe,
                    &mut s,
                    probe,
                    build_view,
                )
            }};
        }
        if raw.is_some() {
            open_with!(FileSentinelStore::new(diagnostics::sentinel_dir()))
        } else {
            open_with!(MemSentinelStore::new())
        }
    }

    /// Opens a headless editor with an explicit [`AdapterProbeInfo`], `force_cpu`, and GPU probe
    /// closure for deterministic CPU-only and GPU-init-failure contract tests.
    #[cfg(test)]
    pub(crate) fn open_with_gpu_probe_for_test(
        width: u32,
        height: u32,
        scale: f64,
        force_cpu: bool,
        probe: AdapterProbeInfo,
        probe_fn: impl FnOnce() -> GpuPresenter,
        view: V,
    ) -> Result<Self, WindowError> {
        let (pw, ph) = (physical_dim(width, scale), physical_dim(height, scale));
        let window = NativeWindow::open(ParentWindow::Headless, pw, ph, "GpuProbeTest")?;
        let mut sentinel = CrashSentinel::new(MemSentinelStore::new());
        Self::from_window_with_probe_and_sentinel(
            window,
            width,
            height,
            scale,
            None,
            Backdrop::Opaque,
            GpuComputeHandle::new_unavailable(),
            force_cpu,
            probe,
            &mut sentinel,
            probe_fn,
            move |_| view,
        )
    }

    #[cfg(test)]
    pub(crate) fn open_cpu_only_for_test(
        width: u32,
        height: u32,
        scale: f64,
        force_cpu: bool,
        view: V,
    ) -> Result<Self, WindowError> {
        Self::open_with_gpu_probe_for_test(
            width,
            height,
            scale,
            force_cpu,
            AdapterProbeInfo::no_hardware("cpu"),
            || GpuPresenter::probe_with_filter(&FORCE_CPU_FILTER),
            view,
        )
    }

    #[cfg(test)]
    pub(crate) fn set_gpu_init_status_for_test(&mut self, status: GpuInitStatus) {
        self.gpu_init_status = status;
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor injecting adapter probe, sentinel store, and probe closure"
    )]
    fn from_window_with_probe_and_sentinel<S: SentinelStore>(
        mut window: NativeWindow,
        width: u32,
        height: u32,
        scale: f64,
        host_scale_override: Option<f64>,
        backdrop: Backdrop,
        compute: GpuComputeHandle,
        force_cpu: bool,
        adapter_probe: AdapterProbeInfo,
        sentinel: &mut CrashSentinel<S>,
        probe_fn: impl FnOnce() -> GpuPresenter,
        build_view: impl FnOnce(&GpuComputeHandle) -> V,
    ) -> Result<Self, WindowError> {
        if width == 0 || height == 0 {
            return Err(WindowError::InvalidDimensions);
        }
        let host_override = host_scale_override
            .or_else(|| window.host_scale_override())
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| s.clamp(0.25, 8.0));
        let req_scale = host_override.unwrap_or_else(|| clamp_scale(scale, 1.0));
        let (req_pw, req_ph) = (
            physical_dim(width, req_scale),
            physical_dim(height, req_scale),
        );
        let (aw, ah) = window.size();
        let (mut phys_width, mut phys_height) = if aw > 0 && ah > 0 {
            (aw, ah)
        } else {
            (req_pw, req_ph)
        };
        let win_scale = clamp_scale(window.scale_factor(), req_scale);
        let explicit_scale = host_override.is_some()
            || (scale.is_finite() && scale > 0.0 && (scale - 1.0).abs() > f64::EPSILON);
        let scale = host_override.unwrap_or(
            if !explicit_scale && (win_scale - 1.0).abs() > f64::EPSILON {
                win_scale
            } else {
                req_scale
            },
        );
        if let Some(h) = host_override {
            window.set_host_scale_override(Some(h));
        } else {
            window.set_scale(scale);
        }
        let (width, height) =
            if (phys_width, phys_height) == (req_pw, req_ph) && window.dock_edge().is_none() {
                if (scale - req_scale).abs() > f64::EPSILON {
                    (phys_width, phys_height) =
                        (physical_dim(width, scale), physical_dim(height, scale));
                    window.resize(phys_width, phys_height);
                }
                (width, height)
            } else {
                (
                    logical_dim(phys_width, scale),
                    logical_dim(phys_height, scale),
                )
            };
        // Probe the open itself too: a slow driver or shader compile here freezes the host.
        // Capture `ui_health_session` strictly from explicit TLS BEFORE entering
        // `with_opt_diag_session(active_diag)` so a fresh unbound editor NEVER silently inherits
        // `PROCESS_ACTIVE_SESSION` for `ui_health_v1` emission.
        let ui_health_session = explicit_tls_diag_session();
        let diag_session = moose_core::diagnostics::current_session();
        let active_diag = diag_session.clone();
        with_opt_diag_session(active_diag.as_ref(), || {
            let ui_probe = Self::build_ui_probe(diag_session.as_ref());
            ui_probe.register_current_thread();
            let open_probe = ui_probe.clone();
            let _opening = open_probe.enter();
            let _stage = open_probe.enter_static_stage(WatchdogStage::GpuAttach);
            let adapter_has_hw = adapter_probe.has_hw_adapter;
            let (mut gpu, mut gpu_force_cpu, mut gpu_init_status) =
                init_gpu_with_probe(sentinel, force_cpu, adapter_probe, probe_fn);
            gpu.set_stage_hook(Some(Arc::new(WatchdogStageHook(ui_probe.clone()))));
            // The HAL latches errors. First successful completion uses the same wake.
            {
                let wake_handle = window.wake_handle();
                gpu.set_async_error_wake(Some(Arc::new(move || {
                    wake_handle.wake();
                })));
            }
            record_gpu_probe_result(
                &gpu,
                &format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            );
            // Defense-in-depth WARP / software-GPU guard: if a native backend still resolved to an
            // emulated software rasterizer (WARP / llvmpipe) without explicit opt-in, degrade cleanly
            // to MORF's native CPU TileGrid rasterizer before registering atlases or compiling shaders.
            let warp_degraded_to_cpu = !gpu_force_cpu
                && should_degrade_software_gpu_to_cpu(
                    gpu.is_gpu_software_rasterizer(),
                    software_gpu_opt_in(),
                    morf_hal_native::gpu_required(),
                );
            if warp_degraded_to_cpu {
                diagnostics::log_event(
                    "info",
                    "gpu.warp_degraded_to_cpu",
                    &format!(
                        "backend={:?} ({}) adapter={} -> native CPU TileGrid",
                        gpu.capabilities().backend,
                        gpu.capabilities().device_name,
                        gpu.adapter_name(),
                    ),
                );
                gpu_force_cpu = true;
                gpu_init_status = GpuInitStatus::SoftwareGpuDegraded;
            }
            let mut fallbacks = FallbackCounts::default();
            let mut image_atlas_side = crate::images::INITIAL_IMAGE_TEXTURE_SIDE;
            if !gpu_force_cpu && gpu.capabilities().backend != GpuActiveBackend::ParallelCpu {
                match register_default_atlases(&mut gpu) {
                    Ok(side) => image_atlas_side = side,
                    Err((atlas_id, err)) => {
                        fallbacks.surface_attach_failed += 1;
                        let detail = format!(
                            "atlas {:?} ({:?}): {err}",
                            atlas_id,
                            gpu.capabilities().backend
                        );
                        record_init_gpu_error(
                            "gpu.atlas_register_failed",
                            &err,
                            crate::images::IMAGE_TEXTURE_SIDE,
                            gpu.staging_capacity_bytes(),
                            "RetireToCpuFallback",
                            &detail,
                        );
                        eprintln!("morf GPU atlas registration failed ({detail})");
                        if morf_hal_native::gpu_required() {
                            return Err(WindowError::PresentFailed);
                        }
                        gpu_force_cpu = true;
                        gpu_init_status = GpuInitStatus::InitFailed;
                    }
                }
            }
            let raw_surface = window.raw_surface_handle();
            let has_native_surface = raw_surface.is_some();
            let surface_ready = window.surface_ready();
            let hw_backend = gpu.capabilities().backend != GpuActiveBackend::ParallelCpu;
            let initial_device_retry = !gpu_force_cpu
                && adapter_has_hw
                && has_native_surface
                && gpu_init_status == GpuInitStatus::InitFailed
                && !hw_backend;
            if initial_device_retry {
                let _ = gpu.record_submit_failure(GpuErrorClass::TransientBackend, Instant::now());
            }
            let deferred_gpu_attach =
                !gpu_force_cpu && hw_backend && has_native_surface && !surface_ready;
            let (display_hz, display_scale_pct) = display_metrics(&window, scale);
            let surface_state = if gpu_force_cpu || !hw_backend || deferred_gpu_attach {
                if initial_device_retry || deferred_gpu_attach {
                    GpuSurfaceState::NeedsReattach { attempts: 0 }
                } else {
                    GpuSurfaceState::Detached { failed_attempts: 0 }
                }
            } else if let Some(raw) = raw_surface {
                window.prepare_gpu_present(phys_width, phys_height);
                moose_core::diagnostics::record_milestone(
                    moose_core::diagnostics::Milestone::SwapchainAttachEnter,
                    &format!("{phys_width}x{phys_height}"),
                );
                match gpu.attach_surface_with_alpha(
                    to_native_surface(raw),
                    phys_width,
                    phys_height,
                    backdrop >= Backdrop::Translucent,
                ) {
                    Ok(()) => {
                        let mode_name = gpu.swapchain_mode_name();
                        moose_core::diagnostics::record_display_info(
                            mode_name,
                            display_hz,
                            display_scale_pct,
                        );
                        moose_core::diagnostics::record_milestone(
                            moose_core::diagnostics::Milestone::SwapchainAttachOk,
                            &format!(
                                "{:?} ({mode_name} {phys_width}x{phys_height} @ {display_hz}Hz {display_scale_pct}%)",
                                gpu.capabilities().backend
                            ),
                        );
                        GpuSurfaceState::Attached
                    }
                    Err(e) => {
                        let detail = format_surface_attach_failed_detail(
                            gpu.capabilities().backend,
                            &e,
                            phys_width,
                            phys_height,
                            None,
                        );
                        let cap = gpu.staging_capacity_bytes();
                        if morf_hal_native::gpu_required() {
                            record_init_gpu_error(
                                "gpu.surface_attach_failed",
                                &e,
                                image_atlas_side,
                                cap,
                                "GpuRequired",
                                &detail,
                            );
                            return Err(WindowError::PresentFailed);
                        }
                        if is_deferrable_surface_attach_error(&e) {
                            diagnostics::log_event("warn", "gpu.surface_attach_deferred", &detail);
                            GpuSurfaceState::NeedsReattach { attempts: 0 }
                        } else {
                            fallbacks.surface_attach_failed += 1;
                            let transient = is_transient_initial_surface_attach_error(&e);
                            let act = if transient {
                                "RecreateSurface"
                            } else {
                                "RetireToCpuFallback"
                            };
                            record_init_gpu_error(
                                "gpu.surface_attach_failed",
                                &e,
                                image_atlas_side,
                                cap,
                                act,
                                &detail,
                            );
                            eprintln!("morf GPU surface attach failed ({detail})");
                            if transient {
                                GpuSurfaceState::NeedsReattach { attempts: 0 }
                            } else {
                                GpuSurfaceState::Detached { failed_attempts: 0 }
                            }
                        }
                    }
                }
            } else {
                GpuSurfaceState::Detached { failed_attempts: 0 }
            };
            let gpu_surface_attached = surface_state.is_attached();
            if has_native_surface
                && !deferred_gpu_attach
                && (!gpu_surface_attached || gpu_force_cpu || gpu.is_software_rasterizer())
            {
                let mode = if gpu_surface_attached {
                    gpu.swapchain_mode_name()
                } else {
                    "Software"
                };
                moose_core::diagnostics::record_display_info(mode, display_hz, display_scale_pct);
                if !force_cpu {
                    let cap = gpu.capabilities();
                    let err_tag = gpu
                        .probe_error()
                        .map_or_else(String::new, |e| format!(" error={e}"));
                    let detail = format!(
                        "backend={:?} ({}) adapter={} swapchain={mode} {phys_width}x{phys_height} @ {display_hz}Hz {display_scale_pct}%{err_tag}",
                        cap.backend,
                        cap.device_name,
                        gpu.adapter_name()
                    );
                    if is_benign_probe_error(gpu.probe_error()) {
                        moose_core::diagnostics::record_software_render("init", &detail);
                    } else {
                        moose_core::diagnostics::record_gpu_failure("gpu.probe_failed", &detail);
                    }
                }
            }
            let mut gpu_encoder = GpuSceneEncoder::new();
            gpu_encoder.set_image_side(image_atlas_side);
            gpu_encoder.set_persistent_records(
                !gpu_force_cpu && gpu.capabilities().backend != GpuActiveBackend::ParallelCpu,
            );
            let cap = gpu.compute_capability();
            compute.sync_status(
                cap,
                !gpu_force_cpu && cap.supported && gpu_surface_attached,
                gpu_encoder.images().reset_count(),
            );
            let view = build_view(&compute);
            let mut driver = Box::new(Driver::new(
                view,
                Ui::new(Look::StudioDark),
                Size::new(width as f32, height as f32),
                scale,
            ));
            driver.set_os_dpi(if host_override.is_some() {
                win_scale
            } else {
                scale
            });
            // A window without a screen draws the same on every machine.
            if window.raw_surface_handle().is_some() {
                let ui = driver.ui_mut();
                ui.set_system_reduced_motion(morf_os::prefers_reduced_motion());
                if morf_os::prefers_high_contrast() {
                    ui.set_system_high_contrast();
                }
                morf::font::system::enable();
            }
            driver.set_host_scale_override(host_override);
            let mut renderer = SoftwareRenderer::new(phys_width, phys_height);
            renderer.set_scale(driver.ui_scale() as f32);
            if backdrop >= Backdrop::Translucent {
                renderer.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 0.0));
            }
            let initial_bg_rgba = linear_rgba_to_srgb_rgba8(renderer.clear_color());
            window.set_background_color(initial_bg_rgba);
            let mut editor = Self {
                window,
                driver,
                renderer,
                pixmap: Pixmap::new(0, 0),
                guard: CallbackGuard::new(),
                gpu,
                gpu_encoder,
                compute,
                ramp_staging: Vec::new(),
                curve_staging: Vec::new(),
                last_gpu_receipt: None,
                fallbacks,
                presentation: PresentationState::new(
                    if gpu_force_cpu {
                        GpuPolicy::ForcedCpu
                    } else {
                        GpuPolicy::Auto
                    },
                    surface_state,
                    initial_device_retry,
                    surface_ready,
                ),
                atlas: GpuAtlasState::new(image_atlas_side),
                last_refused_scale_request: None,
                gpu_init_status,
                present_config: None,
                #[cfg(test)]
                allow_cpu_fallback: false,
                #[cfg(test)]
                test_surface_handle: None,
                #[cfg(test)]
                cpu_rasterize_count: 0,
                eff_scale: scale as f32,
                events: Vec::new(),
                frame_edits: VecDeque::new(),
                input: morf::InputState::default(),
                pending_paste_slot: None,
                pending_read_slot: None,
                stale_clipboard_jobs: VecDeque::new(),
                next_clipboard_token: 0,
                focus_epoch: 0,
                last_logical_focus: None,
                focus_requested: false,
                focus_retry_used_epoch: None,
                keyboard_focused: false,
                self_releasing_focus: false,
                ime_composing: false,
                last_ime_rect: None,
                last_ime_scale_bits: scale.to_bits(),
                #[cfg(test)]
                ime_rect_updates: 0,
                key_claims: morf_os::KeyClaims::default(),
                xkb_forward: None,
                host_scale_changed: None,
                last_animating: false,
                close_requested: false,
                width,
                height,
                phys_width,
                phys_height,
                last_recorded_display_metrics: Some((display_hz, display_scale_pct)),
                last_window_bg_rgba: Some(initial_bg_rgba),
                declared_min: (1, 1),
                max_size: None,
                scale,
                host_scale_override: host_override,
                backdrop,
                pending_intent: Rc::new(RefCell::new(None)),
                dnd: DragCoordinator::new(),
                pace: ResizePace::default(),
                diag_session,
                ui_health_session,
                diag_session_slot: None,
                diag_session_gen: 0,
                ui_probe,
                opened_at: std::time::Instant::now(),
                window_role: WindowRole::Main,
                pointer_events: 0,
                first_frame_submitted_reported: false,
                first_frame_present_ok_reported: false,
                first_visible_recheck: None,
                eligible_elapsed: Duration::ZERO,
                last_blocker: None,
                eligible_since: None,
                last_transition: "opened",
                submitted_frames: 0,
                shown_frames: 0,
                present_counter: None,
                busy_frames: 0,
                hidden_frames: 0,
                retry_frames: 0,
                last_confirmed_gpu_presents: 0,
                #[cfg(test)]
                async_gpu_error_pending: AtomicBool::new(false),
                never_visible_reported: false,
                wall_clock_visibility_timeout_reported: false,
                initial_tick_error: None,
                reported_encode_fallbacks: 0,
                ui_health: Box::new(crate::ui_health::UiHealthMonitor::new(
                    crate::ui_health::UiHealthContext::default(),
                    [width, height],
                )),
                action_scope: crate::ui_health::EditorActionScope::default(),
                expected_viewport_size: [width, height],
                explicitly_hidden: false,
                pending_user_focus_intent: false,
                deferred_click_focus_rejection_ms: None,
                #[cfg(test)]
                ui_health_clock_ms: None,
                #[cfg(test)]
                ui_health_frame_ms_override: None,
                #[cfg(test)]
                ui_health_test_sink: None,
                #[cfg(feature = "hot-reload")]
                hot_reload: ShaderHotReloader::new(),
            };
            editor.sample_startup_visibility(editor.opened_at);
            Ok(editor)
        })
    }

    fn build_ui_probe(
        diag_session: Option<&moose_core::diagnostics::SessionHandle>,
    ) -> moose_core::diagnostics::HangProbe {
        match diag_session {
            Some(session) => moose_core::diagnostics::HangProbe::new_for_session(
                "ui.frame",
                moose_core::diagnostics::UI_HANG_MS,
                session,
            ),
            None => moose_core::diagnostics::HangProbe::new(
                "ui.frame",
                moose_core::diagnostics::UI_HANG_MS,
            ),
        }
    }

    /// Explicitly binds this editor and its UI watchdog probe to `session`, ensuring UI stall
    /// reports, `ui_health_v1` reports, view builds, and child popup windows attribute strictly to
    /// the owning plugin instance. Resets transient `ui_health_v1` detector state on bind/rebind.
    pub fn bind_diagnostics_session(&mut self, session: moose_core::diagnostics::SessionHandle) {
        self.ui_probe.bind_session(&session);
        if let Some(slot) = &self.diag_session_slot {
            let mut guard = slot.borrow_mut();
            guard.set(session.clone());
            self.diag_session_gen = guard.generation();
        }
        self.diag_session = Some(session.clone());
        self.ui_health_session = Some(session);
        self.ui_health.reset_transient_state();
    }

    pub(crate) fn bind_implicit_diagnostics_session(
        &mut self,
        session: moose_core::diagnostics::SessionHandle,
    ) {
        self.ui_probe.bind_session(&session);
        if let Some(slot) = &self.diag_session_slot {
            let mut guard = slot.borrow_mut();
            guard.set_implicit(session.clone());
            self.diag_session_gen = guard.generation();
        }
        self.diag_session = Some(session);
    }

    pub(crate) fn set_diag_session_slot(&mut self, slot: Rc<RefCell<DiagSessionSlot>>) {
        {
            let guard = slot.borrow();
            if let Some(session) = guard.get() {
                self.ui_probe.bind_session(&session);
                self.diag_session = Some(session);
                let next_explicit = guard.explicit_get();
                if next_explicit.is_some() || self.ui_health_session.is_some() {
                    self.ui_health_session = next_explicit;
                    self.ui_health.reset_transient_state();
                }
            } else {
                // Incoming slot has no bound session: clear any stale explicit `ui_health_session`
                // rather than leaking this editor's prior session into an unbound slot.
                self.diag_session = None;
                if self.ui_health_session.take().is_some() {
                    self.ui_health.reset_transient_state();
                }
            }
            self.diag_session_gen = guard.generation();
        }
        self.diag_session_slot = Some(slot);
    }

    pub(crate) fn action_scope(&self) -> crate::ui_health::EditorActionScope {
        self.action_scope.clone()
    }

    pub(crate) fn set_ui_health_identity(
        &mut self,
        window_role: moose_core::diagnostics::UiWindowRole,
        route: moose_core::diagnostics::UiSurfaceRoute,
        window_ordinal: u16,
    ) {
        self.ui_health
            .set_identity(window_role, route, window_ordinal);
    }

    #[cfg(test)]
    pub(crate) const fn ui_health_context(&self) -> crate::ui_health::UiHealthContext {
        self.ui_health.context()
    }

    fn ui_health_now_ms(&self) -> u64 {
        #[cfg(test)]
        if let Some(ms) = self.ui_health_clock_ms {
            return ms;
        }
        u64::try_from(self.opened_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    #[cfg(test)]
    pub(crate) fn set_ui_health_clock_ms(&mut self, now_ms: Option<u64>) {
        self.ui_health_clock_ms = now_ms;
    }

    #[cfg(test)]
    pub(crate) fn set_ui_health_frame_ms_override(&mut self, frame_ms: Option<u64>) {
        self.ui_health_frame_ms_override = frame_ms;
    }

    /// Installs an in-memory test capture sink for `ui_health_v1` records emitted while an
    /// explicit `ui_health_session` is bound. Used by regression tests so single-process
    /// `cargo test` runs do not exhaust `moose_core`'s `UI_HEALTH_PROCESS_CAP` (6/process) while
    /// the dedicated `ui_health_e2e_*` tests exercise the full `SessionHandle` disk pipeline.
    #[cfg(test)]
    pub(crate) fn set_ui_health_test_sink(
        &mut self,
        sink: Rc<RefCell<Vec<moose_core::diagnostics::UiHealthRecord>>>,
    ) {
        self.ui_health_test_sink = Some(sink);
    }

    /// Emits a sanitized, path-free `ui_health_v1` record for a native file-dialog execution
    /// failure (for example, when a Linux dialog helper crashes or fails to open a display rather
    /// than being cancelled by the user).
    pub fn record_dialog_failure(&self) {
        self.emit_ui_health(self.ui_health.record_dialog_failure());
    }

    /// Emits a `ui_health_v1` record strictly through this editor's explicitly bound
    /// [`SessionHandle`]. Never falls back to any process-global diagnostics session.
    fn emit_ui_health(&self, record: moose_core::diagnostics::UiHealthRecord) {
        if let Some(session) = &self.ui_health_session {
            #[cfg(test)]
            if let Some(sink) = &self.ui_health_test_sink {
                sink.borrow_mut().push(record);
                return;
            }
            let _ = session.record_ui_health(record);
        }
    }

    fn to_ui_layout_pos(&self, host_logical: Vec2) -> Vec2 {
        let z = self.driver.zoom();
        if z.is_finite() && z > 0.0 && (z - 1.0).abs() > 1e-9 {
            let inv = (1.0 / z) as f32;
            Vec2::new(host_logical.x * inv, host_logical.y * inv)
        } else {
            host_logical
        }
    }

    fn current_occlusion_bits_u32(&self) -> u32 {
        self.reported_surface_visibility().map_or(0, |vis| {
            u32::try_from(vis.occlusion_bits).unwrap_or(u32::MAX)
        })
    }

    fn ui_health_action_snapshot(&self) -> crate::ui_health::ActionSnapshot {
        let ui = self.driver.ui();
        // Only treat focus transfers onto genuinely focusable or text-input controls as observable
        // focus acknowledgments; MORF's pointer press mechanically records `focused = Some(id)` on
        // any non-focusable hit target, which must not mask a dead click on click #1.
        let logical_focus_token = ui
            .focused_id()
            .filter(|&id| ui.focus_is_text() || ui.is_focusable(id))
            .and_then(|id| self.ui_health.target_token(id));
        crate::ui_health::ActionSnapshot {
            logical_focus_token,
            overlay_count: ui.overlay_count(),
            scene_hash: self.renderer.last_scene_hash(),
            scroll_gen: ui.scroll_gen(),
            editor_action_epoch: self.action_scope.epoch(),
        }
    }

    fn sample_ui_health_viewport(&mut self, now_ms: u64) {
        let reported_vis = self.reported_surface_visibility();
        let actual_size =
            reported_vis.map_or([self.width, self.height], |vis| [vis.view_w, vis.view_h]);
        let attached_window =
            reported_vis.map_or(self.raw_surface_handle().is_some(), |vis| vis.has_window);
        // Require an authoritative non-hidden visibility snapshot (uninitialized X11 windows
        // report `view_hidden = true` until `MapNotify`/`VisibilityNotify`).
        let authoritatively_visible = reported_vis.is_some_and(|vis| !vis.view_hidden);
        let occluded = self.reported_surface_occluded() || !self.window.surface_ready();
        let occlusion_bits = reported_vis.map_or(0, |vis| {
            u32::try_from(vis.occlusion_bits).unwrap_or(u32::MAX)
        });
        let sample = crate::ui_health::ViewportSample {
            expected_size: self.expected_viewport_size,
            actual_size,
            attached_window,
            visible: !self.explicitly_hidden && authoritatively_visible,
            minimized_or_occluded: occluded,
            resizing: self.pace.owed || self.driver.ui().is_grip_dragging(),
            closing: self.close_requested,
            occlusion_bits,
        };
        if let Some(rec) = self.ui_health.on_viewport_sample(now_ms, sample) {
            self.emit_ui_health(rec);
        }
    }

    pub(crate) fn current_diag_session(&self) -> Option<moose_core::diagnostics::SessionHandle> {
        if let Some(slot) = &self.diag_session_slot {
            let guard = slot.borrow();
            if guard.generation() != self.diag_session_gen {
                return guard.get();
            }
        }
        self.diag_session.clone()
    }

    fn sync_diag_session(&mut self) -> Option<moose_core::diagnostics::SessionHandle> {
        if let Some(slot) = &self.diag_session_slot {
            let (generation, next_session, next_explicit) = {
                let guard = slot.borrow();
                let generation = guard.generation();
                let changed = generation != self.diag_session_gen;
                let next = changed.then(|| guard.get()).flatten();
                let next_explicit = changed.then(|| guard.explicit_get()).flatten();
                (generation, next, next_explicit)
            };
            if generation != self.diag_session_gen {
                self.diag_session_gen = generation;
                if let Some(session) = next_session {
                    self.ui_probe.bind_session(&session);
                    self.diag_session = Some(session);
                }
                if next_explicit.is_some() || self.ui_health_session.is_some() {
                    self.ui_health_session = next_explicit;
                    self.ui_health.reset_transient_state();
                }
            }
        }
        self.diag_session.clone()
    }

    fn with_diag_session<R>(&self, f: impl FnOnce(&Self) -> R) -> R {
        let session = self.current_diag_session();
        with_opt_diag_session(session.as_ref(), || f(self))
    }

    fn with_diag_session_mut<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let session = self.sync_diag_session();
        with_opt_diag_session(session.as_ref(), || f(self))
    }

    /// Opens the editor and attaches `window.wake_handle()` to `bridge` for true 0 Hz audio wake.
    pub fn open_with_bridge(
        parent: ParentWindow,
        width: u32,
        height: u32,
        scale: f64,
        title: &str,
        view: V,
        bridge: &Bridge,
    ) -> Result<Self, WindowError> {
        let editor = Self::open(parent, width, height, scale, title, view)?;
        bridge.attach_wake(editor.window.wake_handle());
        Ok(editor)
    }

    pub fn open_with_view(
        parent: ParentWindow,
        size: (u32, u32),
        scale: f64,
        title: &str,
        view: V,
    ) -> Result<Self, WindowError> {
        Self::open(parent, size.0, size.1, scale, title, view)
    }

    /// Attaches this editor's OS event-loop [`WakeHandle`] to `bridge`.
    pub fn attach_bridge(&self, bridge: &Bridge) {
        bridge.attach_wake(self.window.wake_handle());
    }
    /// Attaches this editor's OS event-loop [`WakeHandle`] to a [`TypedBridge`].
    pub fn attach_typed_bridge<P: ParamIndex>(&self, bridge: &TypedBridge<P>) {
        bridge.attach_wake(self.window.wake_handle());
    }
    #[must_use]
    pub fn wake_handle(&self) -> WakeHandle {
        self.window.wake_handle()
    }

    /// Physical -> unzoomed logical position. Divides by the DPI scale only: [`Driver::advance`] applies the
    /// view zoom it recomputes for the frame, so dividing by `ui_scale()` here zoomed twice (and with a stale
    /// zoom right after a host resize).
    fn to_logical_pos(&self, x: f32, y: f32) -> Vec2 {
        let s = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        Vec2::new((f64::from(x) / s) as f32, (f64::from(y) / s) as f32)
    }

    /// Feeds one inbound OS file-drop event into the driver in exact causal arrival order.
    fn handle_file_drop(&mut self, ev: InboundDropEvent) {
        let to_paths = |d: &DropData| match d {
            DropData::Files(ps) => ps.iter().map(std::path::PathBuf::from).collect(),
            _ => Vec::new(),
        };
        let pos = match &ev {
            InboundDropEvent::Hover { x, y } => Some(self.to_logical_pos(*x, *y)),
            _ => self
                .dnd
                .inbound_position()
                .map(|(x, y)| self.to_logical_pos(x, y)),
        };
        let files = match &ev {
            InboundDropEvent::Enter(d) => Some(FileDrag::hover(to_paths(d))),
            InboundDropEvent::Hover { .. } => self
                .dnd
                .inbound_active()
                .map(|d| FileDrag::hover(to_paths(d))),
            InboundDropEvent::Leave => Some(FileDrag::leave()),
            InboundDropEvent::Drop(d) => Some(FileDrag::drop(to_paths(d))),
        };
        self.dnd.handle_inbound(ev);
        self.driver.push_input(self.input.files(pos, files));
    }

    fn clear_ime_if_active(&mut self) {
        if std::mem::take(&mut self.ime_composing) {
            self.driver.push_input(self.input.ime(vec![Ime::Clear]));
        }
    }

    fn clear_inbound_drag_if_active(&mut self) {
        if self.dnd.inbound_active().is_some() {
            self.handle_file_drop(InboundDropEvent::Leave);
        }
    }

    /// Applies the frame's resolved cursor shape, IME cursor rectangle, and any `Ui::drag_files`
    /// request to the OS window.
    fn sync_frame_os(&mut self, ime: Option<(Vec2, Size)>) {
        self.window.set_cursor(self.driver.ui().cursor());
        let next_ime = ime_to_logical_rect(ime, self.driver.zoom() as f32);
        let scale_bits = self.scale.to_bits();
        let scale_changed = next_ime.is_some() && scale_bits != self.last_ime_scale_bits;
        if next_ime != self.last_ime_rect || scale_changed {
            self.window.set_ime_cursor_rect(next_ime);
            self.last_ime_rect = next_ime;
            self.last_ime_scale_bits = scale_bits;
            #[cfg(test)]
            {
                self.ime_rect_updates += 1;
            }
        }
        // Some platforms run the whole drag inside this call. That is the user, not a hang.
        if let Some((paths, preview)) = self.driver.ui_mut().take_frame_file_drag() {
            let probe = self.ui_probe.clone();
            let _suspended = probe.suspend();
            let _modal_suspended = crate::ui_health::suspend_ui_health_modal_wait();
            if let Err(e) = self.window.start_file_drag(paths, preview) {
                self.driver.push_input(self.input.outbound_drag(
                    morf::OutboundDragEvent::Finished(morf::OutboundDragOutcome::Failed(e)),
                ));
            }
        }
    }

    /// Hands the frame's named controls to a screen reader, once one has asked.
    fn sync_access(&mut self) {
        if !self.driver.ui().accessibility() {
            return;
        }
        let ui = self.driver.ui();
        let nodes = ui
            .access_nodes()
            .into_iter()
            .map(|n| morf_os::AccessNode {
                id: access_id(n.id),
                parent: n.parent,
                rect: [n.rect.x, n.rect.y, n.rect.w, n.rect.h].map(|v| v * self.eff_scale),
                name: n.a11y.name.clone(),
                role: n.a11y.role,
                value: n.a11y.value.clone().filter(|v| !v.is_empty()),
                focusable: n.focusable,
                focused: ui.focused(n.id),
                disabled: n.disabled,
            })
            .collect();
        self.window.set_access_nodes(nodes);
    }

    /// Hands keyboard focus back to the host parent window.
    pub fn release_focus_to_parent(&mut self) {
        if self.keyboard_focused {
            self.self_releasing_focus = true;
        }
        self.focus_requested = false;
        self.bump_focus_epoch();
        self.window.set_keyboard_focus(false);
        self.keyboard_focused = false;
    }

    /// Forward Wayland keys the editor passes to the host (CLAP `gui-xkb-key-forwarding`).
    pub fn on_passed_xkb_key(&mut self, forward: impl FnMut([u32; 3], bool) + 'static) {
        self.xkb_forward = Some(XkbForward(Box::new(forward)));
    }

    /// Registers a host notification callback invoked whenever an unsolicited OS
    /// [`NativeEvent::ScaleChanged`] (`host_scale_override.is_none()`) requests resizing the host
    /// container to preserve logical `(width, height)` at the new scale.
    ///
    /// Returns `true` if the host accepted the resize, or `false` if the host refused (in which
    /// case the editor reconciles its embedded child window and viewport back to the host-granted
    /// bounds instead of leaving the child clipped or desynced).
    pub fn on_unsolicited_scale_changed(
        &mut self,
        mut callback: impl FnMut(f64, (u32, u32)) -> bool + 'static,
    ) {
        self.on_unsolicited_scale_changed_checked(move |_prev, next, size| callback(next, size));
    }

    pub(crate) fn on_unsolicited_scale_changed_checked(
        &mut self,
        callback: impl FnMut(f64, f64, (u32, u32)) -> bool + 'static,
    ) {
        self.host_scale_changed = Some(HostScaleChanged(Box::new(callback)));
    }

    /// Publishes the keys the editor keeps, so the window gives every other key to the host as it arrives.
    fn sync_key_claims(&mut self) {
        let claims = self.driver.key_claims();
        if claims != self.key_claims {
            self.window.set_key_claims(&claims);
            self.key_claims = claims;
        }
    }

    /// A key went to the host: without a text field focused, the host gets the keyboard back.
    fn key_passed(&mut self) {
        if !self.keyboard_focused || self.driver.ui().focus_is_text() {
            return;
        }
        if self.driver.ui().has_visible_focus() {
            self.driver.ui_mut().blur();
        }
        self.release_focus_to_parent();
    }

    fn push_stale_clipboard_job(&mut self, job: morf_os::native_window::ClipboardJob) {
        self.stale_clipboard_jobs
            .retain(|existing| matches!(existing.try_poll(), morf_os::ClipboardPoll::Pending));
        while self.stale_clipboard_jobs.len() >= MAX_STALE_CLIPBOARD_JOBS {
            let _ = self.stale_clipboard_jobs.pop_front();
        }
        self.stale_clipboard_jobs.push_back(job);
    }

    fn invalidate_pending_clipboard(&mut self) {
        for slot in [
            self.pending_paste_slot.take(),
            self.pending_read_slot.take(),
        ]
        .into_iter()
        .flatten()
        {
            if matches!(slot.job.try_poll(), morf_os::ClipboardPoll::Pending) {
                self.push_stale_clipboard_job(slot.job);
            }
        }
    }

    fn bump_focus_epoch(&mut self) {
        self.focus_epoch = self.focus_epoch.wrapping_add(1);
        self.invalidate_pending_clipboard();
    }

    fn sync_logical_focus_epoch(&mut self) {
        let current = self.driver.ui().focused_id();
        if current != self.last_logical_focus {
            self.last_logical_focus = current;
            self.focus_epoch = self.focus_epoch.wrapping_add(1);
            self.focus_requested = false;
            self.invalidate_pending_clipboard();
            self.ui_health
                .on_logical_focus_changed(current, self.driver.ui().focus_is_text());
        }
    }

    #[cfg(test)]
    fn request_keyboard_focus(&mut self) {
        self.request_keyboard_focus_with_intent(false);
    }

    fn request_keyboard_focus_with_intent(&mut self, user_intent: bool) {
        self.self_releasing_focus = false;
        if !self.focus_requested {
            let res = self.window.request_focus(true);
            self.keyboard_focused = res.unwrap_or(false);
            self.focus_requested = !self.keyboard_focused;
            if let Some(granted) = res {
                let now_ms = self.ui_health_now_ms();
                let logical_focus = self.driver.ui().focused_id();
                let focus_is_text = self.driver.ui().focus_is_text();
                if let Some(rec) = self.ui_health.on_focus_request_result(
                    now_ms,
                    logical_focus,
                    focus_is_text,
                    user_intent,
                    granted,
                ) {
                    self.emit_ui_health(rec);
                }
            }
        }
    }

    /// Re-attempts `request_focus(true)` at most once per logical focus epoch on a positive
    /// automatic attach/expose/visibility edge when a logically focused control still wants
    /// keyboard input. Explicit user clicks (`PointerDown`) may still re-request at most once
    /// per click without re-arming automatic retries in the same focus epoch.
    fn maybe_retry_keyboard_focus(&mut self) {
        self.sync_logical_focus_epoch();
        let wants_kb = self.driver.ui().focus_is_text() || self.driver.ui().has_visible_focus();
        if wants_kb
            && !self.keyboard_focused
            && self.focus_requested
            && self.focus_retry_used_epoch != Some(self.focus_epoch)
        {
            self.focus_retry_used_epoch = Some(self.focus_epoch);
            self.focus_requested = false;
            self.request_keyboard_focus_with_intent(false);
        }
    }

    fn sync_keyboard_focus(&mut self, cached_view_claims: Option<bool>) {
        self.sync_logical_focus_epoch();
        let focus_is_text = self.driver.ui().focus_is_text();
        if let Some(rejected_at_ms) = self.deferred_click_focus_rejection_ms.take() {
            // The click's `PointerDown` already made the single OS `request_focus(true)` attempt
            // and was rejected; keep `focus_requested = true` even if logical focus changed to a
            // newly clicked text field so we do not issue a duplicate OS focus request on the same
            // click.
            if !self.keyboard_focused {
                self.focus_requested = true;
            }
            if focus_is_text
                && !self.keyboard_focused
                && let Some(rec) = self.ui_health.on_focus_request_result(
                    rejected_at_ms,
                    self.driver.ui().focused_id(),
                    true,
                    true,
                    false,
                )
            {
                self.emit_ui_health(rec);
            }
        }
        let must_kb = focus_is_text || self.driver.ui().has_visible_focus();
        let keep_kb = must_kb
            || (self.keyboard_focused
                && cached_view_claims.unwrap_or_else(|| self.driver.view_claims_any_key()));
        if must_kb && !self.keyboard_focused {
            let user_intent = std::mem::take(&mut self.pending_user_focus_intent);
            self.request_keyboard_focus_with_intent(user_intent);
        } else if !keep_kb {
            self.focus_requested = false;
            self.pending_user_focus_intent = false;
            if self.keyboard_focused && self.input.buttons.is_empty() {
                self.release_focus_to_parent();
            }
        } else {
            self.pending_user_focus_intent = false;
        }
    }

    fn write_clipboard(&mut self, text: &str, write: impl FnOnce(&mut NativeWindow, &str) -> bool) {
        let written = write(&mut self.window, text);
        if let Some(rec) = self.ui_health.on_clipboard_write_result(written) {
            self.emit_ui_health(rec);
        }
        self.driver.ui_mut().acknowledge_clipboard_write(written);
        self.driver.mark_dirty();
    }

    /// Starts or deduplicates an OS clipboard read for a single [`ClipboardPurpose`].
    ///
    /// `PasteShortcut` and `ClipboardRead` own independent slots so an in-flight read never
    /// swallows a user's `Ctrl/Cmd+V` (or vice versa), while each completed job emits only its
    /// own single channel (`InputState::paste` OR `InputState::clipboard`, never both).
    fn request_clipboard(&mut self, purpose: ClipboardPurpose) -> Option<Option<String>> {
        self.sync_logical_focus_epoch();
        let target_focus = self.driver.ui().focused_id();
        let focus_epoch = self.focus_epoch;
        let slot_ref = match purpose {
            ClipboardPurpose::PasteShortcut => &mut self.pending_paste_slot,
            ClipboardPurpose::ClipboardRead => &mut self.pending_read_slot,
        };
        if let Some(existing) = slot_ref.as_ref()
            && existing.focus_epoch == focus_epoch
            && existing.target_focus == target_focus
        {
            return None;
        }
        if let Some(old) = slot_ref.take()
            && matches!(old.job.try_poll(), morf_os::ClipboardPoll::Pending)
        {
            self.push_stale_clipboard_job(old.job);
        }
        match self.window.request_clipboard() {
            morf_os::native_window::ClipboardResponse::Ready(text) => Some(text),
            morf_os::native_window::ClipboardResponse::Failed => {
                let now_ms = self.ui_health_now_ms();
                if let Some(rec) = self.ui_health.on_clipboard_read_error(now_ms) {
                    self.emit_ui_health(rec);
                }
                Some(None)
            }
            morf_os::native_window::ClipboardResponse::Pending(job) => {
                self.next_clipboard_token = self.next_clipboard_token.wrapping_add(1).max(1);
                let token = self.next_clipboard_token;
                let active = ActiveClipboardSlot {
                    token,
                    focus_epoch,
                    target_focus,
                    started_at_ms: self.ui_health_now_ms(),
                    timeout_reported: false,
                    job,
                };
                match purpose {
                    ClipboardPurpose::PasteShortcut => self.pending_paste_slot = Some(active),
                    ClipboardPurpose::ClipboardRead => self.pending_read_slot = Some(active),
                }
                None
            }
        }
    }

    /// Delivers completed asynchronous clipboard jobs only when no unexecuted driver inputs are
    /// pending (preventing a queued `Tab`/click/`Enter` in the same drain from shifting focus
    /// before delivery) and only when the monotonic token's `(focus_epoch, target_focus)` still match.
    ///
    /// Diagnostic `>= 2_000 ms` timeout observation is strictly non-destructive: a slow job is
    /// recorded once for `ui_health_v1` while remaining armed so a late-arriving paste still
    /// delivers cleanly.
    fn deliver_ready_clipboard_jobs(&mut self) -> bool {
        self.stale_clipboard_jobs
            .retain(|job| matches!(job.try_poll(), morf_os::ClipboardPoll::Pending));
        if self.driver.has_pending_inputs() {
            return false;
        }
        self.sync_logical_focus_epoch();
        let current_focus = self.driver.ui().focused_id();
        let now_ms = self.ui_health_now_ms();
        let mut delivered = false;
        if let Some(mut slot) = self.pending_paste_slot.take() {
            let valid = slot.token > 0
                && slot.focus_epoch == self.focus_epoch
                && slot.target_focus == current_focus
                && !self.close_requested;
            match slot.job.try_poll() {
                morf_os::ClipboardPoll::Ready(text) => {
                    if valid && let Some(value) = text {
                        self.driver.push_input(self.input.paste(value));
                        delivered = true;
                    }
                }
                morf_os::ClipboardPoll::Failed => {
                    if valid
                        && !slot.timeout_reported
                        && let Some(rec) = self.ui_health.on_clipboard_read_error(now_ms)
                    {
                        self.emit_ui_health(rec);
                    }
                }
                morf_os::ClipboardPoll::Pending => {
                    if !valid {
                        self.push_stale_clipboard_job(slot.job);
                    } else {
                        if !slot.timeout_reported
                            && now_ms.saturating_sub(slot.started_at_ms)
                                >= crate::ui_health::ASYNC_CLIPBOARD_READ_TIMEOUT_MS
                        {
                            slot.timeout_reported = true;
                            if let Some(rec) = self.ui_health.on_clipboard_read_error(now_ms) {
                                self.emit_ui_health(rec);
                            }
                        }
                        self.pending_paste_slot = Some(slot);
                    }
                }
            }
        }
        if let Some(mut slot) = self.pending_read_slot.take() {
            let valid = slot.token > 0
                && slot.focus_epoch == self.focus_epoch
                && slot.target_focus == current_focus
                && !self.close_requested;
            match slot.job.try_poll() {
                morf_os::ClipboardPoll::Ready(text) => {
                    if valid {
                        self.driver.push_input(self.input.clipboard(text));
                        delivered = true;
                    }
                }
                morf_os::ClipboardPoll::Failed => {
                    if valid {
                        self.driver.push_input(self.input.clipboard(None));
                        delivered = true;
                        if !slot.timeout_reported
                            && let Some(rec) = self.ui_health.on_clipboard_read_error(now_ms)
                        {
                            self.emit_ui_health(rec);
                        }
                    }
                }
                morf_os::ClipboardPoll::Pending => {
                    if !valid {
                        self.push_stale_clipboard_job(slot.job);
                    } else {
                        if !slot.timeout_reported
                            && now_ms.saturating_sub(slot.started_at_ms)
                                >= crate::ui_health::ASYNC_CLIPBOARD_READ_TIMEOUT_MS
                        {
                            slot.timeout_reported = true;
                            if let Some(rec) = self.ui_health.on_clipboard_read_error(now_ms) {
                                self.emit_ui_health(rec);
                            }
                        }
                        self.pending_read_slot = Some(slot);
                    }
                }
            }
        }
        delivered
    }

    fn record_intent(&mut self) {
        let (serial, time_ms) = self.window.last_input_stamp();
        *self.pending_intent.borrow_mut() = Some(UserIntent::from_input(serial, time_ms));
    }

    /// Updates cached modifier state and pushes a pointer-state refresh into the driver whenever
    /// live modifiers change, keeping pointer position and held buttons intact without fabricating
    /// button transitions or scroll deltas.
    fn sync_mods(&mut self, mods: Mods) {
        let changed = self.input.mods != mods || self.driver.ui().mods() != mods;
        self.input.mods = mods;
        if changed {
            self.driver
                .push_input(morf::Input::from(morf::PointerInput {
                    pos: self.input.pos,
                    down: self.input.buttons,
                    mods: self.input.mods,
                    ..morf::PointerInput::default()
                }));
        }
    }

    pub(crate) fn handle_event(&mut self, ev: NativeEvent) -> Result<bool, WindowError> {
        self.with_diag_session_mut(|this| this.handle_event_inner(ev))
    }

    fn handle_event_inner(&mut self, ev: NativeEvent) -> Result<bool, WindowError> {
        if matches!(ev, NativeEvent::FocusChanged(_)) {
            self.focus_requested = false;
        }
        if matches!(ev, NativeEvent::FocusChanged(false)) {
            self.bump_focus_epoch();
        } else if matches!(ev, NativeEvent::PointerDown(..)) {
            self.invalidate_pending_clipboard();
        }
        let probe = self.ui_probe.clone();
        let _busy = probe.enter();
        if matches!(
            ev,
            NativeEvent::PointerMove(..) | NativeEvent::Wheel(..) | NativeEvent::Scroll { .. }
        ) || matches!(
            ev,
            NativeEvent::PointerDown(btn, ..) if map_button(btn).is_some()
        ) {
            self.pointer_events = self.pointer_events.saturating_add(1);
        }
        match ev {
            NativeEvent::Resize(w, h) if w > 0 && h > 0 => {
                self.window.sync_configured_size(w, h);
                self.apply_resize(
                    logical_dim(w, self.scale),
                    logical_dim(h, self.scale),
                    w,
                    h,
                    self.scale,
                );
            }
            NativeEvent::Resize(_, _) => {}
            NativeEvent::ScaleChanged(s) if s.is_finite() && s > 0.0 => {
                let ns = s.clamp(0.25, 8.0);
                self.driver.set_os_dpi(ns);
                if self.host_scale_override.is_none() {
                    let prev_scale = self.scale;
                    let prev_logical = (self.width, self.height);
                    let prev_phys = (self.phys_width, self.phys_height);
                    let scale_changed = (ns - prev_scale).abs() > f64::EPSILON;
                    if scale_changed
                        && self.last_refused_scale_request == Some((ns.to_bits(), prev_logical))
                    {
                        self.sync_display_info_if_changed(None);
                        return Ok(false);
                    }
                    let host_accepted =
                        if scale_changed && let Some(on_scale) = self.host_scale_changed.as_mut() {
                            (on_scale.0)(prev_scale, ns, prev_logical)
                        } else {
                            true
                        };
                    let (target_scale, (lw, lh), (pw, ph), granted) = if host_accepted {
                        self.last_refused_scale_request = None;
                        (
                            ns,
                            prev_logical,
                            (physical_dim(self.width, ns), physical_dim(self.height, ns)),
                            None,
                        )
                    } else {
                        let win_sz = self.window.size();
                        let (gpw, gph) = if win_sz.0 > 0 && win_sz.1 > 0 {
                            win_sz
                        } else {
                            prev_phys
                        };
                        let logical = (logical_dim(gpw, prev_scale), logical_dim(gph, prev_scale));
                        self.last_refused_scale_request = Some((ns.to_bits(), logical));
                        diagnostics::log_event(
                            "info",
                            "editor.scale_resize_refused",
                            &format!(
                                "requested_scale={ns:.3} kept_scale={prev_scale:.3} granted_phys={gpw}x{gph} logical={}x{}",
                                logical.0, logical.1
                            ),
                        );
                        (prev_scale, logical, (gpw, gph), Some(prev_scale))
                    };
                    self.driver.set_granted_scale(granted);
                    self.driver.set_os_dpi(ns);
                    self.window.set_scale(target_scale);
                    self.sync_window_min_size(target_scale);
                    self.window.resize(pw, ph);
                    self.apply_resize(lw, lh, pw, ph, target_scale);
                } else {
                    self.sync_display_info_if_changed(None);
                }
            }
            NativeEvent::ScaleChanged(_) => {}
            NativeEvent::DisplayMetricsChanged { refresh_hz, .. } => {
                let override_hz =
                    (refresh_hz.is_finite() && refresh_hz > 0.0).then_some(refresh_hz);
                self.sync_display_info_if_changed(override_hz);
            }
            NativeEvent::PointerMove(x, y, mods) => {
                let pos = self.to_logical_pos(x, y);
                self.ui_health.on_pointer_move([pos.x, pos.y]);
                self.driver
                    .push_input(self.input.moved(pos, map_mods(mods)));
            }
            NativeEvent::PointerDown(btn, x, y, mods) | NativeEvent::PointerUp(btn, x, y, mods) => {
                let Some(mapped) = map_button(btn) else {
                    return Ok(false);
                };
                let down = matches!(ev, NativeEvent::PointerDown(..));
                let pos = self.to_logical_pos(x, y);
                let ui_pos = self.to_ui_layout_pos(pos);
                let now_ms = self.ui_health_now_ms();
                let had_buttons = !self.input.buttons.is_empty();
                if down {
                    let snapshot = self.ui_health_action_snapshot();
                    if mapped == Button::Primary {
                        let hit = self.driver.ui().probe_primary_hit(ui_pos);
                        let has_capture = self.driver.ui().has_pointer_capture();
                        let occ = self.current_occlusion_bits_u32();
                        let background_animating = self.last_animating
                            || self.driver.last_view_wants_frame()
                            || self.driver.last_view_changed();
                        self.ui_health.on_primary_down(
                            [pos.x, pos.y],
                            hit,
                            has_capture,
                            background_animating,
                            snapshot,
                            occ,
                        );
                    } else {
                        self.ui_health.on_non_primary_down();
                    }
                    self.pending_user_focus_intent = true;
                    self.deferred_click_focus_rejection_ms = None;
                    if !self.keyboard_focused {
                        // Explicit user click permits at most one deliberate user-initiated focus
                        // attempt per click (without resetting the automatic-retry epoch cap).
                        self.focus_requested = false;
                        if self.driver.view_claims_any_key() {
                            // Always defer rejection attribution until `sync_keyboard_focus` runs
                            // AFTER `Driver::advance` resolves post-click logical focus (so
                            // clicking field B while field A was previously focused attributes to
                            // B, never prematurely to A).
                            self.pending_user_focus_intent = false;
                            self.self_releasing_focus = false;
                            let res = self.window.request_focus(true);
                            self.keyboard_focused = res.unwrap_or(false);
                            self.focus_requested = !self.keyboard_focused;
                            if res == Some(false) {
                                self.deferred_click_focus_rejection_ms = Some(now_ms);
                            }
                        }
                    }
                } else if mapped == Button::Primary {
                    let hit = self.driver.ui().probe_primary_hit(ui_pos);
                    let snapshot = self.ui_health_action_snapshot();
                    self.ui_health
                        .on_primary_up(now_ms, [pos.x, pos.y], hit, snapshot);
                }
                self.record_intent();
                self.driver
                    .push_input(self.input.button(mapped, down, pos, map_mods(mods)));
                if !down && had_buttons && self.input.buttons.is_empty() {
                    self.ui_health.on_cancel_or_buttons_clear(now_ms);
                }
            }
            NativeEvent::PointerEnter => self.driver.push_input(self.input.entered()),
            NativeEvent::PointerLeave => {
                if self.input.buttons.is_empty() && !self.keyboard_focused {
                    self.input.mods = Mods::default();
                }
                self.driver.push_input(self.input.left());
            }
            NativeEvent::PointerCancel => {
                let now_ms = self.ui_health_now_ms();
                self.ui_health.on_cancel_or_buttons_clear(now_ms);
                self.driver.push_input(self.input.cancel_pointer());
                self.clear_inbound_drag_if_active();
                self.clear_ime_if_active();
            }
            NativeEvent::Wheel(dx, dy, mods) => self.driver.push_input(
                self.input
                    .wheel(Vec2::new(dx * 40.0, -dy * 40.0), map_mods(mods)),
            ),
            NativeEvent::Scroll { dx, dy, mods, meta } => {
                self.driver.push_input(self.input.wheel_with_meta(
                    Vec2::new(dx * 40.0, -dy * 40.0),
                    map_mods(mods),
                    meta.is_momentum(),
                    meta.direction_inverted,
                ))
            }
            NativeEvent::KeyDown {
                key,
                code,
                text,
                mods,
                repeat,
            } => {
                self.record_intent();
                let m = map_mods(mods);
                let mapped_key = map_key(key);
                // The window already gave unclaimed keys to the host; one arrives here only from a backend
                // without a gate, or when the claims changed after the window kept it. It never reaches the UI.
                let typed_number = self.driver.ui().focus_is_numeric()
                    && !m.meta
                    && m.ctrl == m.alt
                    && !text.is_empty()
                    && text.bytes().all(morf_os::keys::is_numeric_field_byte);
                if !typed_number && mapped_key.is_some_and(|k| !self.driver.claims_key(&k, m)) {
                    self.sync_mods(m);
                    if self.keyboard_focused {
                        self.window.forward_key_to_parent(key, mods, true);
                    }
                    self.key_passed();
                } else {
                    if mapped_key == Some(Key::Tab) {
                        self.invalidate_pending_clipboard();
                        self.pending_user_focus_intent = true;
                    }
                    let mut async_paste_pending = false;
                    let paste_clip = if is_paste_shortcut(mapped_key, m) {
                        match self.request_clipboard(ClipboardPurpose::PasteShortcut) {
                            Some(text) => text,
                            None => {
                                async_paste_pending = true;
                                None
                            }
                        }
                    } else {
                        None
                    };
                    if async_paste_pending && self.driver.ui().focus_is_text() {
                        // Suppress synchronous Ctrl/Cmd+V / Shift+Insert when async paste is in
                        // flight for a text field so widgets (e.g. `morf-kit-entry`) do not latch
                        // a stuck `pending_paste` flag or issue a redundant `request_clipboard()`.
                        self.sync_mods(m);
                    } else if mapped_key.is_none() && text.is_empty() && paste_clip.is_none() {
                        self.sync_mods(m);
                    } else {
                        self.driver.push_input(self.input.key_event(
                            mapped_key,
                            code.map(map_physical_key),
                            text,
                            m,
                            repeat,
                            paste_clip,
                        ));
                    }
                }
            }
            NativeEvent::KeyUp { key, code, mods } => {
                let (m, mapped) = (map_mods(mods), map_key(key));
                let mapped_code = code.map(map_physical_key);
                if let Some(k) = mapped {
                    if !self.driver.ui().key_held(k)
                        && !self.driver.claims_key(&k, m)
                        && !self.keyboard_focused
                    {
                        self.window.forward_key_to_parent(key, mods, false);
                    }
                    self.driver
                        .push_input(self.input.key_up_event(Some(k), mapped_code, m));
                } else if let Some(phys) = mapped_code {
                    self.driver
                        .push_input(self.input.key_up_event(None, Some(phys), m));
                } else {
                    self.sync_mods(m);
                }
            }
            NativeEvent::KeyPassed {
                key,
                mods,
                pressed,
                xkb,
            } => {
                self.sync_mods(map_mods(mods));
                if let (Some(raw), Some(forward)) = (xkb, self.xkb_forward.as_mut()) {
                    (forward.0)(raw, pressed);
                }
                if pressed && !is_modifier_native_key(key) {
                    self.key_passed();
                }
            }
            NativeEvent::ModifiersChanged(mods) => {
                self.sync_mods(map_mods(mods));
            }
            NativeEvent::Ime(ime) => {
                let mapped = match ime {
                    NativeImeEvent::Preedit(s) => {
                        self.ime_composing = !s.is_empty();
                        Ime::Preedit(s)
                    }
                    NativeImeEvent::Commit(s) => {
                        self.ime_composing = false;
                        Ime::Commit(s)
                    }
                    NativeImeEvent::Clear => {
                        self.ime_composing = false;
                        Ime::Clear
                    }
                };
                self.driver.push_input(self.input.ime(vec![mapped]));
            }
            NativeEvent::FileDrop(drop_ev) => self.handle_file_drop(drop_ev),
            NativeEvent::OutboundDrag(ev) => self.driver.push_input(
                self.input
                    .outbound_drag(morf::runtime::map_os_outbound_drag(ev)),
            ),
            NativeEvent::FocusChanged(true) => {
                (self.keyboard_focused, self.self_releasing_focus) = (true, false);
                self.ui_health.on_focus_state_reset();
            }
            NativeEvent::FocusChanged(false) if std::mem::take(&mut self.self_releasing_focus) => {
                self.keyboard_focused = false;
                self.ui_health.on_focus_state_reset();
                self.clear_ime_if_active();
                if self.input.buttons.is_empty() {
                    self.sync_mods(Mods::default());
                }
            }
            // GNOME/mutter (and other X11 WMs) hand focus back to their toplevel right after an embedded
            // editor takes it on a click, so a FocusOut lands between press and release. Keyboard focus
            // is gone, but the press is not: the pointer grab still delivers the release here. Cancelling
            // it ate every click (and every double-click). Only a focus loss with no button held cancels.
            NativeEvent::FocusChanged(false) if !self.input.buttons.is_empty() => {
                self.keyboard_focused = false;
                self.ui_health.on_focus_state_reset();
                self.clear_ime_if_active();
                self.sync_mods(Mods::default());
            }
            NativeEvent::FocusChanged(false) => {
                let now_ms = self.ui_health_now_ms();
                (self.keyboard_focused, self.input.buttons, self.input.mods) =
                    (false, Buttons::default(), Mods::default());
                self.ui_health.on_focus_state_reset();
                self.ui_health.on_tree_or_focus_invalidation(false);
                self.ui_health.on_cancel_or_buttons_clear(now_ms);
                self.clear_ime_if_active();
                self.clear_inbound_drag_if_active();
                if self.driver.has_pending_inputs() {
                    self.driver.push_input(self.input.cancel_pointer());
                } else {
                    self.driver.cancel();
                    self.sync_mods(Mods::default());
                }
            }
            NativeEvent::FocusControl(id) => {
                let ui = self.driver.ui_mut();
                let target = ui
                    .access_nodes()
                    .iter()
                    .map(|n| n.id)
                    .find(|&n| access_id(n) == id);
                if let Some(target) = target {
                    ui.focus(target);
                    self.pending_user_focus_intent = true;
                    self.sync_logical_focus_epoch();
                    self.driver.mark_dirty();
                }
            }
            NativeEvent::Expose => {
                self.maybe_retry_keyboard_focus();
                self.present_expose()?;
                return Ok(true);
            }
            NativeEvent::CloseRequested => {
                if self.driver.request_close() {
                    self.close_requested = true;
                    self.invalidate_pending_clipboard();
                    self.ui_health.on_tree_or_focus_invalidation(true);
                }
            }
        }
        Ok(false)
    }

    /// Handles a host-dispatched keyboard event (such as VST3 `IPlugView::onKeyDown` / `onKeyUp`)
    /// directly without forwarding unclaimed keys back to the parent HWND (preventing host loops).
    /// Returns `true` iff the editor consumed the key.
    pub fn handle_host_key(&mut self, event: moose_core::HostKeyEvent) -> bool {
        self.with_diag_session_mut(|this| this.handle_host_key_inner(event))
    }

    fn handle_host_key_inner(&mut self, event: moose_core::HostKeyEvent) -> bool {
        let mods = host_key_mods(event.modifiers);
        let mapped_key = match event.virtual_key {
            Some(vk) => map_host_virtual_key(vk),
            None => match event.character {
                Some(' ') => Some(Key::Space),
                Some(ch) if (mods.ctrl || mods.meta) && ('\u{0001}'..='\u{001A}').contains(&ch) => {
                    Some(Key::Char(((ch as u8 - 1) + b'a') as char))
                }
                Some(ch) if !ch.is_control() => Some(Key::Char(ch.to_ascii_lowercase())),
                _ => None,
            },
        };
        let printable_mods = event.pressed && !(mods.ctrl && !mods.alt) && !mods.meta;
        let text = match event.character {
            Some(ch) if printable_mods && !ch.is_control() => ch.to_string(),
            None if printable_mods && mapped_key == Some(Key::Space) => String::from(" "),
            _ => String::new(),
        };
        let claimed = if event.pressed {
            mapped_key.is_some_and(|k| self.driver.claims_key(&k, mods))
                || (mapped_key.is_none() && self.driver.ui().focus_is_text() && !text.is_empty())
        } else {
            mapped_key
                .is_some_and(|k| self.driver.ui().key_held(k) || self.driver.claims_key(&k, mods))
        };
        if !claimed {
            self.sync_mods(mods);
            return false;
        }
        if event.pressed {
            self.record_intent();
            if mapped_key == Some(Key::Tab) {
                self.invalidate_pending_clipboard();
            }
            let mut async_paste_pending = false;
            let paste_clip = if is_paste_shortcut(mapped_key, mods) {
                match self.request_clipboard(ClipboardPurpose::PasteShortcut) {
                    Some(text) => text,
                    None => {
                        async_paste_pending = true;
                        None
                    }
                }
            } else {
                None
            };
            if async_paste_pending && self.driver.ui().focus_is_text() {
                self.sync_mods(mods);
            } else {
                self.driver
                    .push_input(self.input.key(mapped_key, text, mods, paste_clip));
            }
        } else {
            self.driver.push_input(self.input.key_up(mapped_key, mods));
        }
        true
    }

    /// Handles every queued window event in exact causal arrival order without rendering;
    /// returns whether an `Expose` arrived.
    fn pump(&mut self) -> Result<bool, WindowError> {
        Ok(self
            .pump_with(|window, events| window.poll_events(events))?
            .needs_expose)
    }

    fn pump_with(
        &mut self,
        poll: impl FnOnce(&mut NativeWindow, &mut Vec<NativeEvent>),
    ) -> Result<PumpSummary, WindowError> {
        self.events.clear();
        let poll_start = Instant::now();
        {
            // On Windows top-level / floating windows, `poll_events` can enter Win32's internal
            // modal move/size/menu loop inside `DispatchMessageW` until pointer release. Suspend
            // hang counting strictly around OS polling so `handle_event` stays watched.
            let _suspended = self.ui_probe.suspend();
            poll(&mut self.window, &mut self.events);
        }
        let poll_pause = poll_start.elapsed();
        let mut needs_expose = false;
        let mut had_input_events = false;
        let drained = std::mem::take(&mut self.events);
        for ev in drained {
            if matches!(
                ev,
                NativeEvent::PointerMove(..)
                    | NativeEvent::PointerDown(..)
                    | NativeEvent::PointerUp(..)
                    | NativeEvent::PointerCancel
                    | NativeEvent::Wheel(..)
                    | NativeEvent::Scroll { .. }
                    | NativeEvent::KeyDown { .. }
                    | NativeEvent::KeyUp { .. }
                    | NativeEvent::Ime(..)
                    | NativeEvent::FileDrop(..)
                    | NativeEvent::OutboundDrag(..)
                    | NativeEvent::FocusControl(..)
            ) {
                had_input_events = true;
            }
            if matches!(ev, NativeEvent::Expose) {
                needs_expose = true;
            } else {
                let _ = self.handle_event(ev)?;
            }
        }
        let _ = self.deliver_ready_clipboard_jobs();
        Ok(PumpSummary {
            needs_expose,
            had_input_events,
            poll_pause,
        })
    }

    pub fn tick(&mut self, dt: f64) -> Result<bool, WindowError> {
        self.tick_with_poll(dt, |window, events| window.poll_events(events))
    }

    fn tick_with_poll(
        &mut self,
        dt: f64,
        poll: impl FnOnce(&mut NativeWindow, &mut Vec<NativeEvent>),
    ) -> Result<bool, WindowError> {
        self.with_diag_session_mut(|this| {
            let res = this.tick_with_poll_inner(dt, poll);
            match &res {
                Ok(_) => this.maybe_report_ui_never_visible(Instant::now()),
                Err(err) => this.record_error("editor.tick", &err.to_string()),
            }
            res
        })
    }

    fn tick_with_poll_inner(
        &mut self,
        dt: f64,
        poll: impl FnOnce(&mut NativeWindow, &mut Vec<NativeEvent>),
    ) -> Result<bool, WindowError> {
        let probe = self.ui_probe.clone();
        probe.register_current_thread();
        let _busy = probe.enter();
        let _action_scope = self.action_scope.enter();
        crate::ui_health::begin_tick_modal_tracking();
        let frame_start = Instant::now();
        let PumpSummary {
            needs_expose,
            had_input_events,
            poll_pause,
        } = {
            let _stage = probe.enter_static_stage(WatchdogStage::UiEvents);
            self.pump_with(poll)?
        };
        let surface_ready = self.window.surface_ready();
        let cpu_occluded_or_hidden =
            !surface_ready || self.explicitly_hidden || self.reported_surface_occluded();
        let newly_ready =
            surface_ready && self.presentation.deferred == DeferredPresent::UntilSurfaceReady;
        let newly_revealed_cpu =
            self.presentation.deferred == DeferredPresent::CpuOccluded && !cpu_occluded_or_hidden;
        if newly_ready {
            self.presentation.deferred = DeferredPresent::None;
            self.ui_health.bump_surface_epoch();
            self.presentation.mark_needs_full();
            if self.window.raw_surface_handle().is_some()
                && self.gpu.capabilities().backend != GpuActiveBackend::ParallelCpu
            {
                self.presentation.schedule_reattach();
            }
        }
        if needs_expose || newly_ready {
            self.maybe_retry_keyboard_focus();
        }
        self.sync_confirmed_gpu_presents();
        self.pace.clock += if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let interval = self.refresh_interval();
        if self.pace.too_soon(interval) {
            self.pace.deferred_dt += dt;
            self.pace.deferred_expose |= needs_expose
                || newly_ready
                || newly_revealed_cpu
                || self.has_async_gpu_error_pending();
            return Ok(false);
        }
        self.pace.answered(interval);
        if newly_revealed_cpu {
            self.presentation.deferred = DeferredPresent::None;
        }
        if !self.driver.ui().accessibility() && self.window.access_requested() {
            self.driver.ui_mut().set_accessibility(true);
            self.driver.mark_dirty();
        }
        let dt = dt + std::mem::take(&mut self.pace.deferred_dt);
        let now = Instant::now();
        let async_gpu_error = self.has_async_gpu_error_pending();
        #[cfg(test)]
        self.async_gpu_error_pending.store(false, Ordering::Release);
        let first_visible_due = self.first_visible_recheck.is_some_and(|at| now >= at);
        if first_visible_due || async_gpu_error {
            self.first_visible_recheck = None;
        }
        if (needs_expose || newly_ready || self.pace.deferred_expose)
            && self.first_visible_pending()
            && !self.reported_surface_occluded()
        {
            self.presentation.retry.clear_wait_deadlines();
        }
        if async_gpu_error {
            self.presentation.mark_needs_full();
            self.presentation.retry.clear_wait_deadlines();
        }
        let retry_due = self.presentation.retry.take_due(now);
        let needs_expose = std::mem::take(&mut self.pace.deferred_expose)
            || needs_expose
            || newly_ready
            || newly_revealed_cpu
            || first_visible_due
            || async_gpu_error
            || retry_due;
        let had_pending_inputs = self.driver.has_pending_inputs();
        let had_active_interaction =
            self.driver.ui().has_pointer_capture() || !self.input.buttons.is_empty();
        let was_animating = self.last_animating;
        let pre_advance_now_ms = self.ui_health_now_ms();
        if self.ui_health.needs_followup_full_build(
            pre_advance_now_ms,
            self.input.buttons.is_empty(),
            self.driver.ui().has_pointer_capture(),
        ) {
            self.driver.mark_dirty();
        }
        // With a swapchain or pending reattach the GPU draws (including Frame 1 / `NeedsFull`),
        // so the CPU pass only diffs for damage and never allocates `LinearFramebuffer`/`Pixmap`.
        // Covered/hidden/unready CPU editors also skip CPU rasterization until revealed/exposed.
        let gpu_draws = self.will_draw_on_gpu();
        let skip_cpu_raster = gpu_draws || cpu_occluded_or_hidden;
        if !skip_cpu_raster {
            self.ensure_pixmap();
        }
        let (pw, ph) = (self.phys_width, self.phys_height);
        let (driver, renderer, pixmap, frame_edits) = (
            &mut self.driver,
            &mut self.renderer,
            &mut self.pixmap,
            &mut self.frame_edits,
        );
        #[cfg(test)]
        let cpu_rasterize_count = &mut self.cpu_rasterize_count;
        #[cfg(feature = "hot-reload")]
        let hot_reload = &mut self.hot_reload;
        #[cfg(feature = "hot-reload")]
        let mut shader_reloaded = false;
        #[cfg(feature = "hot-reload")]
        let shader_reloaded_ref = &mut shader_reloaded;
        let advanced = self.guard.run_or(
            "driver_advance",
            None,
            AssertUnwindSafe(|| {
                let layout_stage = probe.enter_static_stage(WatchdogStage::UiLayout);
                let frame = driver.advance(dt)?;
                drop(layout_stage);
                let _stage = probe.enter_static_stage(WatchdogStage::UiRender);
                push_bounded_frame_edits(frame_edits, frame.edits);
                #[allow(unused_mut)]
                let (mut animating, clipboard, request_clipboard, ime, has_file_drag) = (
                    frame.animating,
                    frame.clipboard,
                    frame.request_clipboard,
                    frame.ime,
                    frame.file_drag.is_some(),
                );
                #[cfg(feature = "hot-reload")]
                {
                    if hot_reload.poll_scene(driver.ui().scene(), renderer) {
                        *shader_reloaded_ref = true;
                    }
                    animating |= hot_reload.any_reads_time(driver.ui().scene());
                }
                let eff = driver.ui_scale();
                let eff_f32 = if eff.is_finite() && eff > 0.0 {
                    eff as f32
                } else {
                    1.0
                };
                if skip_cpu_raster {
                    renderer.prepare_scaled(driver.ui().scene(), eff_f32, pw, ph);
                } else {
                    renderer.render_scene_scaled(driver.ui().scene(), eff_f32, pixmap);
                    #[cfg(test)]
                    {
                        *cpu_rasterize_count += 1;
                    }
                }
                Some((
                    animating,
                    clipboard,
                    request_clipboard,
                    ime,
                    eff_f32,
                    has_file_drag,
                ))
            }),
        );
        #[cfg(feature = "hot-reload")]
        if shader_reloaded {
            self.presentation.gpu_state = GpuState::NeedsFull;
        }
        let now_ms = self.ui_health_now_ms();
        if let Some((animating, clipboard, request_clipboard, ime, eff_scale, has_file_drag)) =
            advanced
        {
            let mut cpu_rasterized = !skip_cpu_raster;
            let mut resized_in_frame = false;
            self.sync_window_min_size(self.scale);
            // Only one side may size a window. Once the host does, the view asks it to grow instead.
            let (min_w, min_h) = self.bounded_min_size();
            if !self.window.host_sized() && (self.width < min_w || self.height < min_h) {
                let (w, h) =
                    self.clamp_logical_size((self.width.max(min_w), self.height.max(min_h)));
                if (w, h) != (self.width, self.height) {
                    self.resize(w, h, self.scale);
                    cpu_rasterized = false;
                    resized_in_frame = true;
                }
            }
            self.last_animating = animating;
            self.sync_logical_focus_epoch();
            let _ = self.deliver_ready_clipboard_jobs();
            if let Some(clip) = &clipboard {
                self.write_clipboard(clip, NativeWindow::clipboard_set);
            }
            if request_clipboard
                && let Some(clip) = self.request_clipboard(ClipboardPurpose::ClipboardRead)
            {
                self.driver.push_input(self.input.clipboard(clip));
            }
            self.sync_key_claims();
            self.sync_keyboard_focus(Some(!self.key_claims.shortcuts.is_empty()));
            self.sync_frame_os(ime);
            self.eff_scale = eff_scale;
            self.sync_access();

            let full_build = self.driver.last_advance_full_build();
            if self.driver.last_advance_text_edit_consumed() {
                self.ui_health.on_text_edit_accepted();
            }

            let signals = crate::ui_health::FrameSignals {
                full_build,
                multi_click: self.driver.last_advance_multi_click(),
                view_changed: self.driver.last_view_changed(),
                clipboard_intent: clipboard.is_some() || request_clipboard,
                file_drag_intent: has_file_drag,
                close_requested: self.close_requested,
                resize_requested: resized_in_frame,
                animation_started: !was_animating && animating,
                scene_diff_non_empty: !self.renderer.last_damage_rects().is_empty(),
            };
            self.step_ui_health_tick(now_ms, Some(signals));

            if !surface_ready {
                self.presentation.defer(DeferredPresent::UntilSurfaceReady);
                return Ok(false);
            }
            if !gpu_draws && (self.explicitly_hidden || self.reported_surface_occluded()) {
                self.presentation.defer(DeferredPresent::CpuOccluded);
                return Ok(false);
            }
            if self.presentation.retry.is_waiting() {
                self.retry_frames = self.retry_frames.saturating_add(1);
                self.presentation.mark_needs_full();
                self.presentation.last_present_was_cpu = false;
                return Ok(false);
            }
            if !self.present_frame_with_policy(eff_scale, needs_expose, cpu_rasterized, true)? {
                return Ok(false);
            }
            let frame_elapsed = frame_start.elapsed();
            probe.record_frame_duration(frame_elapsed);
            let active_interaction =
                had_input_events || had_pending_inputs || had_active_interaction;
            let modal_or_os_pause = crate::ui_health::take_tick_modal_suspended()
                || poll_pause >= Duration::from_millis(50);
            let active_elapsed = frame_elapsed.saturating_sub(poll_pause);
            #[cfg(test)]
            let frame_ms = self
                .ui_health_frame_ms_override
                .take()
                .unwrap_or_else(|| u64::try_from(active_elapsed.as_millis()).unwrap_or(u64::MAX));
            #[cfg(not(test))]
            let frame_ms = u64::try_from(active_elapsed.as_millis()).unwrap_or(u64::MAX);
            if let Some(rec) = self.ui_health.on_active_frame_timing(
                now_ms,
                frame_ms,
                active_interaction,
                modal_or_os_pause,
            ) {
                self.emit_ui_health(rec);
            }
            return Ok(true);
        }
        self.last_animating = false;
        self.sync_keyboard_focus(None);
        self.step_ui_health_tick(now_ms, None);
        if needs_expose {
            if !surface_ready {
                self.presentation.deferred = DeferredPresent::UntilSurfaceReady;
                return Ok(false);
            }
            self.present_expose()?;
            probe.record_frame_duration(frame_start.elapsed());
            return Ok(true);
        }
        if !self.driver.has_pending_inputs()
            && self.input.buttons.is_empty()
            && !self.driver.ui().has_pointer_capture()
            && self
                .autonomous_wake_delay(now, Duration::from_secs_f64(interval))
                .is_none()
        {
            self.gpu.trim_fx_pools();
        }
        Ok(false)
    }

    fn step_ui_health_tick(
        &mut self,
        now_ms: u64,
        signals: Option<crate::ui_health::FrameSignals>,
    ) {
        let snapshot = self.ui_health_action_snapshot();
        let ui_ref = self.driver.ui();
        let salt = self.ui_health.token_salt();
        let lookup = |tok| {
            ui_ref
                .hit_visual_hashes()
                .rev()
                .find(|&(id, _)| {
                    crate::ui_health::UiHealthMonitor::token_for_salt(salt, id) == Some(tok)
                })
                .map(|(_, hash)| hash)
        };
        let full_build = signals.as_ref().is_some_and(|s| s.full_build);
        let rec = match signals {
            Some(sig) => self
                .ui_health
                .on_frame_processed(now_ms, snapshot, sig, lookup),
            None => self.ui_health.on_idle_tick(now_ms, snapshot, lookup),
        };
        if let Some(rec) = rec {
            self.emit_ui_health(rec);
        }
        if let Some(rec) = self.ui_health.on_cancel_watch_step(
            now_ms,
            !self.driver.has_pending_inputs(),
            full_build,
            self.input.buttons.is_empty(),
            self.driver.ui().has_pointer_capture(),
        ) {
            self.emit_ui_health(rec);
        }
        self.sample_ui_health_viewport(now_ms);
    }

    /// Unified GPU/CPU presentation policy shared by normal ticks and `Expose` redraws.
    ///
    /// Returns `Ok(true)` if a frame was presented (or attempted), or `Ok(false)` if presentation
    /// was deferred because the surface is not ready or has zero physical dimensions.
    fn present_frame_with_policy(
        &mut self,
        eff_scale: f32,
        force_full: bool,
        cpu_already_rasterized: bool,
        enforce_gpu_required: bool,
    ) -> Result<bool, WindowError> {
        if !self.window.surface_ready() {
            self.presentation.defer(DeferredPresent::UntilSurfaceReady);
            return Ok(false);
        }
        if self.phys_width == 0 || self.phys_height == 0 {
            self.presentation.mark_needs_full();
            self.presentation.last_present_was_cpu = false;
            return Ok(false);
        }
        let probe = self.ui_probe.clone();
        let want_gpu = !self.presentation.policy.is_explicit_cpu()
            && (self.gpu_target() || self.window.raw_surface_handle().is_some());
        let gpu_candidate = !self.presentation.policy.is_explicit_cpu()
            && (!force_full
                || (!self.presentation.policy.is_cpu_locked()
                    && !matches!(self.presentation.gpu_state, GpuState::CpuFallback { .. })))
            && (self.gpu_target()
                || self.presentation.surface.needs_reattach()
                || self.presentation.policy == GpuPolicy::RetiredToCpu);
        let gpu_presented = if gpu_candidate && self.should_try_gpu() {
            let attach_stage = probe.enter_static_stage(WatchdogStage::GpuAttach);
            if self.gpu.capabilities().backend == GpuActiveBackend::ParallelCpu {
                self.try_rebuild_gpu_backend();
            }
            if self.presentation.surface.needs_reattach() {
                self.try_reattach_gpu_surface();
            }
            drop(attach_stage);
            let _stage = probe.enter_static_stage(WatchdogStage::GpuFrame);
            if force_full {
                self.presentation.mark_needs_full();
            }
            self.gpu_target() && self.sync_gpu_frame(eff_scale)
        } else {
            if !gpu_candidate {
                if !self.presentation.policy.is_cpu_locked() {
                    self.presentation.mark_needs_full();
                }
                if want_gpu && !force_full {
                    self.fallbacks.not_dispatched += 1;
                }
            }
            false
        };
        if gpu_presented {
            self.presentation.last_present_was_cpu = false;
        } else {
            #[cfg(test)]
            let allow_fb = self.allow_cpu_fallback;
            #[cfg(not(test))]
            let allow_fb = false;
            if want_gpu
                && enforce_gpu_required
                && morf_hal_native::gpu_required()
                && !self.presentation.policy.is_explicit_cpu()
                && !allow_fb
            {
                return Err(WindowError::PresentFailed);
            }
            self.present_cpu_after_detach_inner(cpu_already_rasterized, force_full)?;
        }
        let outcome = gpu_presented.then(|| self.gpu.last_present_outcome());
        if !(gpu_presented
            && self
                .last_gpu_receipt
                .is_some_and(|r| !r.executed_gpu_work()))
        {
            self.ui_health.record_frame_submit();
        }
        self.record_frame_present_milestones(gpu_presented, outcome);
        Ok(true)
    }

    /// Detaches any live Win32/Metal/Wayland GPU surface before CPU presentation so GDI,
    /// `CALayer`, or `wl_shm` never collides with an attached swapchain.
    fn present_cpu_after_detach_inner(
        &mut self,
        already_rasterized: bool,
        force_full: bool,
    ) -> Result<(), WindowError> {
        let probe = self.ui_probe.clone();
        let _stage = probe.enter_static_stage(WatchdogStage::UiPresent);
        self.detach_gpu_surface_for_cpu_fallback(None);
        debug_assert!(!self.has_live_wayland_gpu_surface());
        self.present_cpu_inner(already_rasterized, force_full)
    }

    /// Rasterizes the scene on the CPU if the last pass did not already rasterize it into
    /// `self.pixmap`, enforces the straight-alpha sRGB tight-pitch pixel contract, and blits
    /// using the renderer's physical pixel damage rectangles on steady-state CPU frames.
    fn present_cpu_inner(
        &mut self,
        already_rasterized: bool,
        force_full: bool,
    ) -> Result<(), WindowError> {
        if !self.window.surface_ready() {
            self.presentation.defer(DeferredPresent::UntilSurfaceReady);
            return Ok(());
        }
        let resized =
            (self.pixmap.width(), self.pixmap.height()) != (self.phys_width, self.phys_height);
        self.ensure_pixmap();
        let rasterize = |ed: &mut Self| {
            ed.renderer
                .render_scene_scaled(ed.driver.ui().scene(), ed.eff_scale, &mut ed.pixmap);
            #[cfg(test)]
            {
                ed.cpu_rasterize_count += 1;
            }
        };
        if !already_rasterized || resized {
            rasterize(self);
        }
        let validate = |ed: &Self| {
            (ed.pixmap.width() == ed.phys_width && ed.pixmap.height() == ed.phys_height)
                .then(|| {
                    GpuPresenter::validate_cpu_fallback_buffer(
                        ed.phys_width,
                        ed.phys_height,
                        ed.pixmap.data().len(),
                    )
                    .ok()
                })
                .flatten()
        };
        let mut rebuilt_pixmap = false;
        let contract = match validate(self) {
            Some(c) => c,
            None => {
                rebuilt_pixmap = true;
                diagnostics::log_event(
                    "warn",
                    "gpu.cpu_fallback_pixmap_rebuilt",
                    "pixmap violated straight sRGB tight-pitch contract before present_cpu",
                );
                if self.phys_width == 0 || self.phys_height == 0 {
                    return Err(WindowError::PresentFailed);
                }
                self.pixmap
                    .resize_in_place(self.phys_width, self.phys_height);
                rasterize(self);
                validate(self).ok_or(WindowError::PresentFailed)?
            }
        };
        if self.backdrop == Backdrop::Opaque {
            self.sync_window_background_color(self.renderer.clear_color());
        }
        let full_present = force_full
            || resized
            || rebuilt_pixmap
            || !self.presentation.last_present_was_cpu
            || self.presentation.presented_phys_size != Some((self.phys_width, self.phys_height));
        let damage_rects: Vec<[u32; 4]> = if full_present {
            Vec::new()
        } else {
            self.renderer
                .damage_px(self.phys_width, self.phys_height)
                .collect()
        };
        let damage = (!full_present && !damage_rects.is_empty()).then_some(damage_rects.as_slice());
        if let Err(err) = self.window.present_rgba8_damage_with_alpha(
            self.phys_width,
            self.phys_height,
            self.pixmap.data(),
            map_cpu_alpha_mode(contract.alpha_mode),
            damage,
        ) {
            self.presentation.last_present_was_cpu = false;
            return Err(err);
        }
        if self.window.cpu_present_deferred() {
            self.presentation.last_present_was_cpu = false;
        } else {
            self.presentation.presented_phys_size = Some((self.phys_width, self.phys_height));
            self.presentation.last_present_was_cpu = true;
        }
        Ok(())
    }

    fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        #[cfg(test)]
        if let Some(handle) = self.test_surface_handle {
            return Some(handle);
        }
        self.window.raw_surface_handle()
    }

    /// True ONLY when a live Wayland `wl_surface` is still attached to a hardware GPU swapchain.
    /// Windows, macOS, X11, and detached/lost surfaces can always present via `present_cpu()`.
    fn has_live_wayland_gpu_surface(&self) -> bool {
        should_skip_cpu_present_for_wayland(
            self.presentation.surface.is_attached(),
            self.gpu.capabilities().backend,
            self.raw_surface_handle(),
        )
    }

    fn record_milestone(&self, milestone: moose_core::diagnostics::Milestone, detail: &str) {
        diag_call!(self, record_milestone(milestone, detail));
    }

    #[inline]
    fn has_async_gpu_error_pending(&self) -> bool {
        #[cfg(test)]
        if self.async_gpu_error_pending.load(Ordering::Acquire) {
            return true;
        }
        self.gpu.has_pending_async_error()
    }

    fn first_visible_pending(&self) -> bool {
        !self.first_frame_present_ok_reported
    }

    /// True once at least one visible frame has completed presentation.
    #[inline]
    #[must_use]
    pub(crate) fn has_shown_first_frame(&self) -> bool {
        self.first_frame_present_ok_reported
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_explicitly_hidden(&self) -> bool {
        self.explicitly_hidden
    }

    /// Records a structured error diagnostic and `ui_health_v1` event when the initial `tick(0.0)`
    /// fails during embedded editor open.
    pub(crate) fn record_initial_tick_error(&mut self, err: &WindowError) {
        let msg = err.to_string();
        self.initial_tick_error = Some(msg.clone());
        let detail = format!(
            "role={} blocker=initial_tick_error err={msg} size={}x{}",
            self.window_role.label(),
            self.width,
            self.height
        );
        crate::diagnostics::log_event("error", "editor.initial_tick_failed", &detail);
        self.record_error("ui.initial_tick_failed", &detail);
        let rec = self.ui_health.build_initial_tick_error_record();
        self.emit_ui_health(rec);
    }

    fn reported_surface_visibility(&self) -> Option<SurfaceVisibilitySnapshot> {
        self.gpu.surface_visibility_snapshot().or_else(|| {
            let w = self.window.surface_visibility_snapshot()?;
            Some(SurfaceVisibilitySnapshot {
                view_hidden: w.view_hidden,
                has_window: w.has_window,
                occlusion_bits: w.occlusion_bits,
                view_w: w.view_w,
                view_h: w.view_h,
                layer_w: w.layer_w,
                layer_h: w.layer_h,
                drawable_w: w.drawable_w,
                drawable_h: w.drawable_h,
            })
        })
    }

    fn reported_surface_occluded(&self) -> bool {
        const VISIBLE_BIT: u64 = 1 << 1;
        self.reported_surface_visibility().is_some_and(|vis| {
            vis.view_hidden || !vis.has_window || (vis.occlusion_bits & VISIBLE_BIT) == 0
        })
    }

    pub(crate) fn set_present_counter(&mut self, counter: Option<Arc<AtomicU64>>) {
        self.present_counter = counter;
    }

    fn mark_visible_frame_shown(&mut self, gpu_presented: bool, count: u32) {
        if count == 0 {
            return;
        }
        self.shown_frames = self.shown_frames.saturating_add(count);
        self.ui_health.record_frame_completions(count);
        if let Some(counter) = &self.present_counter {
            counter.fetch_add(u64::from(count), Ordering::Release);
        }
        if !self.first_frame_present_ok_reported {
            self.first_visible_recheck = None;
            self.first_frame_present_ok_reported = true;
            self.window.mark_first_frame_shown();
            self.record_milestone(
                moose_core::diagnostics::Milestone::FirstFramePresentOk,
                if gpu_presented { "gpu" } else { "cpu" },
            );
        }
    }

    /// Synchronizes completed non-occluded GPU presents from async-present backends (such as
    /// Metal `addCompletedHandler:`) so `shown_frames` / `FirstFramePresentOk` reflects actual
    /// completed presentation without falsely counting failed command buffers or occluded probes.
    fn sync_confirmed_gpu_presents(&mut self) {
        let Some(confirmed) = self.gpu.confirmed_present_frames() else {
            return;
        };
        if confirmed > self.last_confirmed_gpu_presents {
            let delta =
                u32::try_from(confirmed - self.last_confirmed_gpu_presents).unwrap_or(u32::MAX);
            self.last_confirmed_gpu_presents = confirmed;
            self.mark_visible_frame_shown(true, delta);
        }
    }

    fn record_frame_present_milestones(
        &mut self,
        gpu_presented: bool,
        outcome: Option<PresentOutcome>,
    ) {
        let occluded = self.reported_surface_occluded();
        let async_confirmed = gpu_presented
            .then(|| self.gpu.confirmed_present_frames())
            .flatten();
        let visible_now = if gpu_presented {
            !occluded
                && !self.has_async_gpu_error_pending()
                && async_confirmed.map_or(outcome == Some(PresentOutcome::Shown), |c| {
                    c > self.last_confirmed_gpu_presents
                })
        } else {
            !self.window.cpu_present_deferred() && !occluded && !self.explicitly_hidden
        };
        if gpu_presented {
            match outcome {
                Some(PresentOutcome::Busy) => self.busy_frames = self.busy_frames.saturating_add(1),
                Some(PresentOutcome::Hidden) => {
                    self.hidden_frames = self.hidden_frames.saturating_add(1)
                }
                Some(PresentOutcome::Retry) => {
                    self.retry_frames = self.retry_frames.saturating_add(1)
                }
                Some(PresentOutcome::Shown) | None => {}
            }
        }
        if self.first_visible_pending() {
            if outcome == Some(PresentOutcome::Shown) || (!gpu_presented && visible_now) {
                self.submitted_frames += 1;
            }
            if gpu_presented && !visible_now {
                self.first_visible_recheck = Some(Instant::now() + UNSEEN_RETRY);
            }
            self.last_transition = match (gpu_presented, outcome) {
                (true, Some(PresentOutcome::Shown)) if occluded => "gpu:occluded_probe",
                (true, Some(PresentOutcome::Busy)) => "gpu:busy",
                (true, Some(PresentOutcome::Hidden)) => "gpu:hidden",
                (true, Some(PresentOutcome::Retry)) => "gpu:retry",
                (true, _) => "gpu",
                (false, _) if visible_now => "cpu",
                (false, _) if occluded || self.explicitly_hidden => "cpu:hidden",
                (false, _) => "cpu:deferred",
            };
        }
        let preflight_skipped = gpu_presented
            && self
                .last_gpu_receipt
                .is_some_and(|r| !r.executed_gpu_work());
        if !self.first_frame_submitted_reported && !preflight_skipped {
            self.first_frame_submitted_reported = true;
            self.record_milestone(
                moose_core::diagnostics::Milestone::FirstFrameSubmitted,
                self.last_transition,
            );
        }
        if visible_now {
            let count = async_confirmed.map_or(1, |c| {
                let d = u32::try_from(c.saturating_sub(self.last_confirmed_gpu_presents))
                    .unwrap_or(u32::MAX);
                self.last_confirmed_gpu_presents = c;
                d
            });
            self.mark_visible_frame_shown(gpu_presented, count);
        }
    }

    fn current_surface_visibility(&self) -> SurfaceVisibilitySnapshot {
        self.reported_surface_visibility()
            .unwrap_or(SurfaceVisibilitySnapshot {
                view_hidden: false,
                has_window: self.raw_surface_handle().is_some(),
                occlusion_bits: 0,
                view_w: self.width,
                view_h: self.height,
                layer_w: self.width,
                layer_h: self.height,
                drawable_w: self.phys_width,
                drawable_h: self.phys_height,
            })
    }

    fn startup_blocker(&self, vis: &SurfaceVisibilitySnapshot) -> Option<&'static str> {
        if !vis.has_window {
            Some("detached")
        } else if vis.view_w <= 1 || vis.view_h <= 1 || vis.drawable_w <= 1 || vis.drawable_h <= 1 {
            Some("placeholder")
        } else if vis.view_hidden || vis.occlusion_bits & 2 == 0 {
            Some("covered")
        } else {
            None
        }
    }

    fn sample_startup_visibility(&mut self, now: Instant) {
        let blocker = self
            .reported_surface_visibility()
            .as_ref()
            .and_then(|vis| self.startup_blocker(vis))
            .or_else(|| (!self.window.surface_ready()).then_some("surface_not_ready"));
        // An attachment or occlusion transition can occur anywhere between samples.
        // Only count intervals bracketed by eligible samples.
        if let Some(reason) = blocker {
            self.last_blocker = Some(reason);
            self.eligible_since = None;
        } else if let Some(start) = self.eligible_since.replace(now) {
            self.eligible_elapsed += now.saturating_duration_since(start);
        }
    }

    fn never_visible_reason(&self) -> &'static str {
        if self.busy_frames > 0 {
            "drawable_busy"
        } else if self.retry_frames > 0 {
            "present_retry"
        } else if self.window.cpu_present_deferred() {
            "cpu_present_deferred"
        } else {
            "no_frames_presented"
        }
    }

    fn wall_clock_visibility_blocker(&self, vis: &SurfaceVisibilitySnapshot) -> &'static str {
        if self.initial_tick_error.is_some() {
            "initial_tick_error"
        } else if !vis.has_window {
            "detached"
        } else if vis.view_hidden || self.explicitly_hidden {
            "hidden"
        } else if vis.view_w <= crate::ui_health::TINY_VIEWPORT_MAX_PT
            || vis.view_h <= crate::ui_health::TINY_VIEWPORT_MAX_PT
            || vis.drawable_w <= crate::ui_health::TINY_VIEWPORT_MAX_PT
            || vis.drawable_h <= crate::ui_health::TINY_VIEWPORT_MAX_PT
        {
            "tiny_viewport"
        } else if (vis.occlusion_bits & (1 << 1)) == 0 {
            "occlusion_bits"
        } else if self.retry_frames > 0 || self.busy_frames > 0 {
            "drawable_nil"
        } else if !self.window.surface_ready() {
            "surface_not_ready"
        } else {
            "no_frames_presented"
        }
    }

    /// Emits a rate-limited (once per editor open) wall-clock attach/visibility timeout breadcrumb
    /// and private `ui_health_v1` event if `FirstFramePresentOk` still has not completed 5 s after
    /// open — even when detached, hidden, occluded, or `<= 2pt` where eligible time never advances.
    fn maybe_report_wall_clock_attach_visibility_timeout(&mut self, now: Instant) {
        if self.shown_frames > 0
            || self.first_frame_present_ok_reported
            || self.wall_clock_visibility_timeout_reported
        {
            return;
        }
        let elapsed = now.saturating_duration_since(self.opened_at);
        if elapsed < WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT {
            return;
        }
        self.wall_clock_visibility_timeout_reported = true;
        let vis = self.current_surface_visibility();
        let blocker = self.wall_clock_visibility_blocker(&vis);
        let (role, open_ms, elig_ms, backend, last) = (
            self.window_role.label(),
            elapsed.as_millis(),
            self.eligible_elapsed.as_millis(),
            gpu_backend_label(self.gpu.capabilities().backend),
            self.last_transition,
        );
        let detail = format!(
            "role={role} blocker={blocker} open_ms={open_ms} eligible_ms={elig_ms} has_window={} view_hidden={} view={}x{} drawable={}x{} occ=0x{:x} backend={backend} hidden={} busy={} retry={} last={last}",
            vis.has_window,
            vis.view_hidden,
            vis.view_w,
            vis.view_h,
            vis.drawable_w,
            vis.drawable_h,
            vis.occlusion_bits,
            self.hidden_frames,
            self.busy_frames,
            self.retry_frames,
        );
        crate::diagnostics::log_event("warn", "ui.attach_visibility_timeout", &detail);
        self.record_error("ui.attach_visibility_timeout", &detail);
        let occ_u32 = u32::try_from(vis.occlusion_bits).unwrap_or(u32::MAX);
        let rec = self.ui_health.build_attach_visibility_timeout_record(
            blocker,
            [vis.view_w, vis.view_h],
            occ_u32,
        );
        self.emit_ui_health(rec);
    }

    fn maybe_report_ui_never_visible(&mut self, now: Instant) {
        self.sync_confirmed_gpu_presents();
        self.maybe_report_wall_clock_attach_visibility_timeout(now);
        if self.shown_frames > 0 || self.never_visible_reported {
            return;
        }
        self.sample_startup_visibility(now);
        if self.eligible_since.is_none() || self.eligible_elapsed < UI_NEVER_VISIBLE_THRESHOLD {
            return;
        }
        self.never_visible_reported = true;
        let elapsed = now.saturating_duration_since(self.opened_at);
        let vis = self.current_surface_visibility();
        let (submitted, probes) = self
            .gpu
            .drawable_submissions()
            .unwrap_or((self.submitted_frames, 0));
        let reason = format!(
            "role={} {} eligible_ms={} submitted={} occluded_probes={} last={} last_blocker={}",
            self.window_role.label(),
            self.never_visible_reason(),
            self.eligible_elapsed.as_millis(),
            submitted,
            probes,
            self.last_transition,
            self.last_blocker.unwrap_or("none")
        );
        let (_, scale_pct) = display_metrics(&self.window, self.scale);
        let detail = UiNeverVisibleDetail {
            open_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            shown_frames: self.shown_frames,
            busy_frames: self.busy_frames,
            hidden_frames: self.hidden_frames,
            retry_frames: self.retry_frames,
            view_hidden: vis.view_hidden,
            has_window: vis.has_window,
            occlusion_bits: vis.occlusion_bits,
            view_w: vis.view_w,
            view_h: vis.view_h,
            layer_w: vis.layer_w,
            layer_h: vis.layer_h,
            drawable_w: vis.drawable_w,
            drawable_h: vis.drawable_h,
            scale_pct,
            backend: gpu_backend_label(self.gpu.capabilities().backend),
            reason: &reason,
        };
        if self.window_role == WindowRole::Child {
            let child_detail = format!(
                "{reason} open_ms={} view={}x{} drawable={}x{} occ=0x{:x} backend={} hidden={} busy={} retry={}",
                detail.open_ms,
                vis.view_w,
                vis.view_h,
                vis.drawable_w,
                vis.drawable_h,
                vis.occlusion_bits,
                detail.backend,
                self.hidden_frames,
                self.busy_frames,
                self.retry_frames
            );
            self.record_error("ui.child_never_visible", &child_detail);
        } else {
            diag_call!(self, record_ui_never_visible(&detail));
        }
    }

    fn record_error(&self, stage: &str, detail: &str) {
        diag_call!(self, record_error(stage, detail));
    }
    fn record_ffi_gpu_error(
        &self,
        stage: &str,
        err: &FfiError,
        attempt: u32,
        action: &str,
        detail: &str,
    ) {
        let (api_call, domain, code) = err.structured_parts();
        self.record_gpu_error_detail(stage, api_call, domain, code, "", attempt, action, detail);
    }
    #[allow(clippy::too_many_arguments)]
    fn record_gpu_error_detail(
        &self,
        stage: &str,
        api_call: &str,
        domain: &str,
        code: i64,
        pipeline_id: &str,
        attempt: u32,
        action: &str,
        message: &str,
    ) {
        let r = self.last_gpu_receipt;
        let detail = GpuErrorDetail {
            stage,
            api_call,
            domain,
            code,
            pipeline_id,
            pixel_format: if r.is_some_and(|r| r.direct) {
                "BGRA8Unorm_sRGB"
            } else {
                "RGBA16Float"
            },
            prims: u32::try_from(self.gpu_encoder.prims().len()).unwrap_or(u32::MAX),
            draws: r.map_or(0, |r| u32::try_from(r.draw_calls).unwrap_or(u32::MAX)),
            atlas_size: [self.atlas.image_side; 2],
            upload_bytes: r.map_or(0, |r| u64::try_from(r.uploaded_bytes).unwrap_or(u64::MAX)),
            staging_capacity: self.gpu.staging_capacity_bytes(),
            attempt,
            action,
            message,
        };
        diag_call!(self, record_gpu_error(&detail));
    }
    fn record_gpu_failure(&self, stage: &str, detail: &str) {
        diag_call!(self, record_gpu_failure(stage, detail));
    }
    fn record_software_render(&self, reason: &str, detail: &str) {
        diag_call!(self, record_software_render(reason, detail));
    }

    fn simulate_device_loss_if_hw(&mut self) {
        if self.gpu.capabilities().backend != GpuActiveBackend::ParallelCpu {
            self.gpu.simulate_device_loss();
        }
    }

    fn current_display_mode_name(&self) -> &'static str {
        if self.presentation.surface.is_attached() && !self.presentation.policy.is_cpu_locked() {
            self.gpu.swapchain_mode_name()
        } else {
            "Software"
        }
    }

    fn record_display_info_values(&mut self, mode: &str, hz: u32, scale_pct: u32) {
        self.last_recorded_display_metrics = Some((hz, scale_pct));
        diag_call!(self, record_display_info(mode, hz, scale_pct));
    }

    fn record_display_info(&mut self, mode: &str) {
        let (hz, scale_pct) = display_metrics(&self.window, self.scale);
        self.record_display_info_values(mode, hz, scale_pct);
    }

    fn sync_display_info_if_changed(&mut self, override_hz: Option<f64>) {
        let raw_hz = override_hz
            .filter(|hz| hz.is_finite() && *hz > 0.0)
            .unwrap_or_else(|| self.window.refresh_hz());
        let hz = raw_hz.round().clamp(0.0, f64::from(u32::MAX)) as u32;
        let scale_pct = (self.scale * 100.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
        if self.last_recorded_display_metrics != Some((hz, scale_pct)) {
            let mode = self.current_display_mode_name();
            self.record_display_info_values(mode, hz, scale_pct);
        }
    }

    fn detach_surface_inner(
        &mut self,
        reason: &str,
        record_failure: bool,
        schedule_reattach: bool,
    ) {
        if !self.presentation.surface.is_attached() {
            return;
        }
        self.gpu.detach_surface();
        self.presentation.on_surface_detached(schedule_reattach);
        self.ui_health.bump_surface_epoch();
        diagnostics::log_event("warn", "gpu.surface_detached", reason);
        if record_failure {
            self.record_gpu_failure("gpu.surface_detached", reason);
        }
        if (record_failure || self.presentation.policy.is_cpu_locked())
            && self.raw_surface_handle().is_some()
        {
            self.record_display_info("Software");
            self.record_software_render("runtime.surface_detached", reason);
        }
        self.sync_compute_handle();
    }

    fn detach_gpu_surface(&mut self, reason: &str) {
        self.detach_surface_inner(reason, true, false);
    }

    /// Detaches any live Win32, macOS Metal, or Wayland GPU surface before CPU presentation so
    /// GDI / `CALayer` / `wl_shm` never collides with an attached swapchain, arming re-attach.
    fn detach_gpu_surface_for_cpu_fallback(&mut self, failure_reason: Option<&str>) {
        if self.presentation.surface.is_attached()
            && matches!(
                self.raw_surface_handle(),
                Some(
                    RawSurfaceHandle::Win32 { .. }
                        | RawSurfaceHandle::Metal { .. }
                        | RawSurfaceHandle::Wayland { .. }
                )
            )
        {
            self.detach_surface_inner(
                failure_reason.unwrap_or("cpu_fallback"),
                failure_reason.is_some(),
                true,
            );
        }
    }

    fn record_device_loss(&mut self, now: Instant) -> GpuRecoveryAction {
        let losses = self.presentation.device_loss.record_loss();
        let action = self
            .gpu
            .record_submit_failure(GpuErrorClass::DeviceLost, now);
        if losses >= MAX_CONSECUTIVE_DEVICE_LOSS_REBUILDS {
            for _ in self.gpu.retry_gate().attempts()..self.gpu.retry_gate().max_attempts() {
                let _ = self
                    .gpu
                    .record_submit_failure(GpuErrorClass::DeviceLost, now);
            }
            return GpuRecoveryAction::RetireToCpuFallback;
        }
        action
    }

    fn retire_gpu_to_cpu(&mut self, detach_reason: Option<&str>) {
        self.presentation.on_retire_to_cpu();
        if let Some(reason) = detach_reason {
            self.detach_gpu_surface(reason);
        }
    }

    fn reset_encoder_gpu_resources(&mut self) {
        self.gpu_encoder.reset_gpu_resources();
        self.atlas.epoch = self.atlas.epoch.saturating_add(1);
        self.sync_compute_handle();
    }

    fn try_rebuild_gpu_backend(&mut self) -> bool {
        if self.presentation.policy.is_cpu_locked() {
            return false;
        }
        if self.gpu.capabilities().backend != GpuActiveBackend::ParallelCpu {
            return true;
        }
        let fail_rebuild = |ed: &mut Self, detail: String| {
            if ed.record_device_loss(Instant::now()) == GpuRecoveryAction::RetireToCpuFallback {
                ed.retire_gpu_to_cpu(None);
            } else {
                if ed.raw_surface_handle().is_some() {
                    ed.presentation.schedule_reattach();
                } else {
                    ed.presentation.clear_reattach_schedule();
                }
                ed.enter_cpu_fallback_inner(FallbackCause::SubmitFailed, 0, &detail, false);
            }
        };
        let (stage, err, detail) = match self.gpu.rebuild_backend() {
            Ok(true) => match register_default_atlases(&mut self.gpu) {
                Ok(side) => {
                    self.atlas.reset_for_rebuild(side);
                    self.presentation
                        .on_backend_rebuilt(self.raw_surface_handle().is_some(), Instant::now());
                    self.gpu_encoder.set_image_side(side);
                    self.reset_encoder_gpu_resources();
                    self.last_gpu_receipt = None;
                    self.last_confirmed_gpu_presents = 0;
                    self.driver.mark_dirty();
                    return true;
                }
                Err((atlas_id, e)) => {
                    self.gpu.simulate_device_loss();
                    (
                        "gpu.atlas_register_failed",
                        Some(e),
                        format!("rebuild atlas {atlas_id:?}: {e}"),
                    )
                }
            },
            Ok(false) => {
                let detail = "gpu backend rebuild found no hardware adapter".to_owned();
                self.record_software_render("rebuild.no_adapter", &detail);
                fail_rebuild(self, detail);
                return false;
            }
            Err(e) => (
                "gpu.rebuild_failed",
                Some(e),
                format!("gpu backend rebuild failed: {e}"),
            ),
        };
        if let Some(e) = err {
            diagnostics::log_event("error", stage, &detail);
            self.record_ffi_gpu_error(
                stage,
                &e,
                self.presentation.device_loss.consecutive,
                "RebuildDevice",
                &detail,
            );
        }
        fail_rebuild(self, detail);
        false
    }

    fn try_reattach_gpu_surface(&mut self) {
        if self.presentation.surface.is_attached() || self.presentation.policy.is_cpu_locked() {
            self.presentation.clear_reattach_schedule();
            return;
        }
        if self.gpu.capabilities().backend == GpuActiveBackend::ParallelCpu
            && !self.try_rebuild_gpu_backend()
        {
            return;
        }
        if !self.window.surface_ready() {
            return;
        }
        let Some(raw) = self.window.raw_surface_handle() else {
            self.presentation.clear_reattach_schedule();
            return;
        };
        if self.phys_width == 0 || self.phys_height == 0 {
            return;
        }
        if self.presentation.surface.failed_attempts() >= MAX_GPU_REATTACH_ATTEMPTS {
            self.presentation.clear_reattach_schedule();
            return;
        }
        self.window
            .prepare_gpu_present(self.phys_width, self.phys_height);
        match self.gpu.attach_surface_with_alpha(
            to_native_surface(raw),
            self.phys_width,
            self.phys_height,
            self.backdrop >= Backdrop::Translucent,
        ) {
            Ok(()) => {
                self.presentation.on_surface_attached();
                self.ui_health.bump_surface_epoch();
                self.record_display_info(self.gpu.swapchain_mode_name());
                self.sync_compute_handle();
            }
            Err(e) => self.handle_reattach_surface_error(&e),
        }
    }

    fn handle_reattach_surface_error(&mut self, e: &FfiError) {
        let (attempts, exhausted) = self.presentation.record_reattach_failure();
        let detail = format_surface_attach_failed_detail(
            self.gpu.capabilities().backend,
            e,
            self.phys_width,
            self.phys_height,
            Some(attempts),
        );
        let msg = if is_deferrable_surface_attach_error(e) && !exhausted {
            diagnostics::log_event("warn", "gpu.surface_attach_deferred", &detail);
            format!("surface re-attach deferred: {e}")
        } else {
            self.fallbacks.surface_attach_failed += 1;
            diagnostics::log_event("error", "gpu.surface_attach_failed", &detail);
            let act = if exhausted {
                "RetireToCpuFallback"
            } else {
                "RecreateSurface"
            };
            self.record_ffi_gpu_error(
                "gpu.surface_attach_failed",
                e,
                u32::from(attempts),
                act,
                &detail,
            );
            eprintln!("morf GPU surface re-attach failed ({detail})");
            format!("surface re-attach failed: {e}")
        };
        self.enter_cpu_fallback_inner(FallbackCause::SubmitFailed, 0, &msg, false);
    }

    /// Shows or hides the native window while keeping Wayland GPU swapchain lifecycle valid.
    pub fn set_visible(&mut self, visible: bool) {
        let is_wayland = matches!(
            self.raw_surface_handle(),
            Some(RawSurfaceHandle::Wayland { .. })
        );
        if !visible {
            self.explicitly_hidden = true;
            self.ui_health.reset_transient_state();
            self.gpu.trim_fx_pools();
            if is_wayland && self.presentation.surface.is_attached() {
                self.detach_surface_inner("wayland_set_visible_false", false, true);
                self.presentation.gpu_state = GpuState::NeedsFull;
            }
            self.window.set_visible(false);
        } else {
            let was_hidden = std::mem::replace(&mut self.explicitly_hidden, false);
            if was_hidden {
                self.ui_health.bump_surface_epoch();
                if self.presentation.deferred == DeferredPresent::CpuOccluded {
                    self.pace.deferred_expose = true;
                }
            }
            self.window.set_visible(true);
            self.maybe_retry_keyboard_focus();
            if is_wayland {
                if should_reattach_wayland_on_show(
                    self.presentation.policy,
                    self.presentation.surface.is_attached(),
                    self.gpu.capabilities().backend,
                ) {
                    self.presentation.schedule_reattach();
                }
                self.presentation.mark_needs_full();
                if !self.window.surface_ready() {
                    self.presentation.deferred = DeferredPresent::UntilSurfaceReady;
                }
            }
        }
    }

    fn present_expose(&mut self) -> Result<(), WindowError> {
        let probe = self.ui_probe.clone();
        probe.register_current_thread();
        if !self.window.surface_ready() {
            self.presentation.defer(DeferredPresent::UntilSurfaceReady);
            return Ok(());
        }
        if !self.will_draw_on_gpu() && (self.explicitly_hidden || self.reported_surface_occluded())
        {
            self.presentation.deferred = DeferredPresent::CpuOccluded;
            return Ok(());
        }
        let _ = self.present_frame_with_policy(self.eff_scale, true, false, false)?;
        Ok(())
    }

    const fn will_draw_on_gpu(&self) -> bool {
        !self.presentation.policy.is_cpu_locked()
            && (self.gpu_target()
                || (self.presentation.surface.needs_reattach()
                    && !matches!(
                        self.gpu.capabilities().backend,
                        GpuActiveBackend::ParallelCpu
                    )))
            && matches!(
                self.presentation.gpu_state,
                GpuState::Active | GpuState::NeedsFull
            )
    }

    /// Releases any stranded CPU `Pixmap` / `LinearFramebuffer` buffers once the GPU path is
    /// presenting cleanly.
    fn release_cpu_buffers_if_gpu_active(&mut self) {
        if self.pixmap.capacity_bytes() > 0 {
            self.pixmap.release();
        }
        if self.renderer.cpu_buffer_capacity_bytes() > 0 {
            self.renderer.release_cpu_buffers();
        }
    }

    /// A GPU-owned editor allocates the CPU pixmap lazily only when a CPU frame needs it, reusing
    /// existing capacity across live resizes.
    fn ensure_pixmap(&mut self) {
        self.pixmap
            .resize_in_place(self.phys_width, self.phys_height);
    }

    fn min_size_u32(&self) -> (u32, u32) {
        self.with_diag_session(|this| {
            let vp = this.driver.viewport();
            let (mut mw, mut mh) = vp.host_size_for_layout(this.driver.min_size());
            if let Some(b) = this.driver.host_bounds() {
                let min = Size::new(b.min.0 as f32, b.min.1 as f32);
                // With a fit scale the bounds already are the scaled window size.
                let (bw, bh) = if b.max_fit_scale.is_some() {
                    b.min
                } else {
                    vp.host_size_for_layout(min)
                };
                (mw, mh) = (mw.max(bw), mh.max(bh));
            }
            (mw, mh)
        })
    }

    /// Logical monitor work area `(w, h)` for this editor's current scale, if known.
    #[must_use]
    pub fn work_area_logical(&self) -> Option<(u32, u32)> {
        self.window
            .work_area_for_scale(self.scale)
            .map(|(_, _, w, h)| (w, h))
    }

    /// Effective minimum logical size: layout floor raised to `declared_min` and bounded above by `work_area` / `max_size`.
    #[must_use]
    pub fn bounded_min_size(&self) -> (u32, u32) {
        let (lw, lh) = self.min_size_u32();
        let floor = (lw.max(self.declared_min.0), lh.max(self.declared_min.1));
        clamp_size_to_bounds(
            floor,
            self.declared_min,
            self.max_size,
            self.work_area_logical(),
        )
    }

    /// Clamps logical `size` into `[declared_min, min(work_area, max_size)]` (`declared_min` wins on tiny screens).
    #[must_use]
    pub fn clamp_logical_size(&self, size: (u32, u32)) -> (u32, u32) {
        clamp_size_to_bounds(
            size,
            self.declared_min,
            self.max_size,
            self.work_area_logical(),
        )
    }

    fn sync_window_min_size(&mut self, scale: f64) {
        self.with_diag_session_mut(|this| {
            let m = this.driver.min_size();
            let has_layout = m.w.is_finite() && m.h.is_finite() && m.w > 0.0 && m.h > 0.0;
            if !has_layout && this.declared_min.0 <= 1 && this.declared_min.1 <= 1 {
                return;
            }
            let (min_w, min_h) = this.bounded_min_size();
            this.window.set_min_size(Some((
                physical_dim(min_w, scale),
                physical_dim(min_h, scale),
            )));
        });
    }

    fn apply_resize(
        &mut self,
        logical_w: u32,
        logical_h: u32,
        phys_w: u32,
        phys_h: u32,
        scale: f64,
    ) {
        self.with_diag_session_mut(|this| {
            this.apply_resize_inner(logical_w, logical_h, phys_w, phys_h, scale);
        });
    }

    fn apply_resize_inner(
        &mut self,
        logical_w: u32,
        logical_h: u32,
        phys_w: u32,
        phys_h: u32,
        scale: f64,
    ) {
        if logical_w == 0 || logical_h == 0 || phys_w == 0 || phys_h == 0 {
            return;
        }
        let scale = clamp_scale(scale, self.scale);
        let phys_changed = phys_w != self.phys_width || phys_h != self.phys_height;
        let logical_changed = logical_w != self.width || logical_h != self.height;
        if logical_w >= crate::ui_health::EXPECTED_VIEWPORT_MIN_PT
            && logical_h >= crate::ui_health::EXPECTED_VIEWPORT_MIN_PT
        {
            self.expected_viewport_size = [logical_w, logical_h];
        }
        if logical_changed || phys_changed {
            self.ui_health.on_tree_or_focus_invalidation(true);
        }
        if logical_changed || phys_changed || (scale - self.scale).abs() > f64::EPSILON {
            self.last_refused_scale_request = None;
        }
        self.pace.owed |= (logical_w, logical_h, phys_w, phys_h)
            != (self.width, self.height, self.phys_width, self.phys_height)
            || scale != self.scale;
        (
            self.width,
            self.height,
            self.phys_width,
            self.phys_height,
            self.scale,
        ) = (logical_w, logical_h, phys_w, phys_h, scale);
        self.driver
            .resize(logical_w as f32, logical_h as f32, scale);
        if phys_changed {
            self.presentation
                .on_physical_resize(self.window.dock_edge().is_some());
            self.renderer.resize(phys_w, phys_h);
            if !self.gpu_target() && self.pixmap.capacity_bytes() > 0 {
                self.pixmap.resize_in_place(phys_w, phys_h);
            }
        }
        self.renderer.set_scale(self.driver.ui_scale() as f32);
        self.sync_display_info_if_changed(None);
    }

    pub fn wait_and_tick(&mut self, timeout_ms: Option<u32>, dt: f64) -> Result<bool, WindowError> {
        let _woke = self.window.wait_events_timeout(timeout_ms);
        self.tick(dt)
    }

    /// Waits up to `max_wait_ms` (`None` = true 0 Hz OS sleep) and runs one frame tick.
    /// Returns `false` once `CloseRequested` has been received.
    pub fn run_once(&mut self, max_wait_ms: Option<u32>, dt: f64) -> bool {
        if self.close_requested {
            return false;
        }
        let _ = self.window.wait_events_timeout(max_wait_ms);
        if self.tick(dt).is_err() {
            self.close_requested = true;
            return false;
        }
        !self.close_requested
    }

    /// Runs the editor until `stop` is set or the window asks to close, calling `on_step` after each tick
    /// and polling any extra OS fds populated by `on_step` in the same 0 Hz wait.
    pub fn run_with<S>(&mut self, stop: &AtomicBool, mut on_step: S) -> Result<(), WindowError>
    where
        S: FnMut(&mut Self, f64, &mut Vec<i32>) -> bool,
    {
        self.run_with_hooks(
            stop,
            &mut (),
            |_, _| {},
            |ed, (), dt, fds| on_step(ed, dt, fds),
            |_, _| None,
        )
    }

    pub(crate) fn run_with_hooks<Ctx, P, S, W>(
        &mut self,
        stop: &AtomicBool,
        ctx: &mut Ctx,
        mut before_tick: P,
        mut on_step: S,
        mut idle_wake_delay: W,
    ) -> Result<(), WindowError>
    where
        P: FnMut(&mut Self, &mut Ctx),
        S: FnMut(&mut Self, &mut Ctx, f64, &mut Vec<i32>) -> bool,
        W: FnMut(&mut Self, &mut Ctx) -> Option<Duration>,
    {
        let period = Duration::from_secs_f64(self.refresh_interval());
        let mut last = Instant::now();
        let mut last_frame_at: Option<Instant> = None;
        let mut fds = Vec::new();
        while !stop.load(Ordering::Acquire) && !self.close_requested {
            let now = Instant::now();
            let dt = now.duration_since(last).as_secs_f64();
            fds.clear();
            before_tick(self, ctx);
            if stop.load(Ordering::Acquire) || self.close_requested {
                break;
            }
            let mut ticked = self.tick(dt)?;
            let extra_active = on_step(self, ctx, dt, &mut fds);
            if !ticked && extra_active {
                ticked = self.tick(0.0)?;
            }
            if ticked {
                let _ = self.take_user_intent();
                last_frame_at = Some(now);
            }
            last = now;
            if stop.load(Ordering::Acquire) || self.close_requested {
                break;
            }
            if !(extra_active
                || self.last_animating
                || self.pace.owed
                || self.pace.deferred_expose
                || self.redraw_owed()
                || self.driver.ui().is_animating()
                || self.with_diag_session(|this| this.driver.wants_frame()))
            {
                // Coalesce high-polling-rate pointer moves to one frame per display refresh while preserving
                // 0 ms wake latency on discrete clicks/keys and true 0 Hz OS sleep once input settles.
                if let Some(frame_at) = last_frame_at {
                    let mut woke = false;
                    self.wait_until_deadline(
                        stop,
                        &fds,
                        frame_at + period,
                        |ed, did_wake, extra_ready, _needs_expose, resize_pending| {
                            // The wake-up is used up here, so whatever raised it (a size from the host,
                            // for example) must be read by another step before the thread sleeps.
                            woke |= did_wake || extra_ready;
                            extra_ready
                                || ed.driver.has_discrete_input()
                                || resize_pending
                                || !did_wake
                        },
                    )?;
                    if woke
                        || self.with_diag_session(|this| this.driver.wants_frame())
                        || self.ui_health_followup_due()
                        || self.pace.owed
                        || self.pace.deferred_expose
                        || self.has_async_gpu_error_pending()
                    {
                        last_frame_at = None;
                        continue;
                    }
                }
                last_frame_at = None;
                let now_idle = Instant::now();
                let own_wake = self.autonomous_wake_delay(now_idle, period);
                if own_wake.is_none() {
                    self.gpu.trim_fx_pools();
                }
                let extra_wake = idle_wake_delay(self, ctx);
                let wait_ms = match (own_wake, extra_wake) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
                .map(|d| d.as_micros().div_ceil(1000).clamp(1, u128::from(u32::MAX)) as u32);
                self.window.wait_many_timeout(&fds, wait_ms);
                continue;
            }
            self.wait_until_deadline(
                stop,
                &fds,
                now + period,
                |ed, _did_wake, extra_ready, needs_expose, resize_pending| {
                    let pace_ready = resize_pending
                        && ed.window.surface_ready()
                        && !ed.pace.too_soon(ed.refresh_interval());
                    extra_ready || (needs_expose && pace_ready)
                },
            )?;
        }
        Ok(())
    }

    fn wait_until_deadline(
        &mut self,
        stop: &AtomicBool,
        fds: &[i32],
        deadline: Instant,
        mut should_break: impl FnMut(&Self, bool, bool, bool, bool) -> bool,
    ) -> Result<(), WindowError> {
        while let Some(left) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        {
            if stop.load(Ordering::Acquire) || self.close_requested {
                break;
            }
            let wake = self
                .window
                .wait_many_timeout_detailed(fds, Some(left.as_micros().div_ceil(1000) as u32));
            let needs_expose = self.pump()?;
            let resize_pending = self.handle_wait_expose(needs_expose)?;
            if should_break(
                self,
                wake.woke(),
                wake.extra_ready(),
                needs_expose,
                resize_pending,
            ) {
                break;
            }
        }
        Ok(())
    }

    fn resize_or_size_pending(&self) -> bool {
        self.pace.owed
            || self.presentation.presented_phys_size != Some((self.phys_width, self.phys_height))
    }

    /// Handles an `Expose` returned by `pump()` inside a wait loop. When a resize is owed or the
    /// current physical size has not yet been presented, folds the expose into `ResizePace`
    /// instead of presenting the stale scene at the new dimensions.
    fn handle_wait_expose(&mut self, needs_expose: bool) -> Result<bool, WindowError> {
        let resize_pending = self.resize_or_size_pending();
        if needs_expose {
            if resize_pending {
                self.pace.deferred_expose = true;
            } else {
                self.present_expose()?;
            }
        }
        Ok(resize_pending)
    }

    /// Seconds per refresh of the window's output (60 Hz when unknown).
    pub(crate) fn refresh_interval(&self) -> f64 {
        let hz = self.window.refresh_hz();
        1.0 / if hz.is_finite() && hz > 0.0 { hz } else { 60.0 }
    }

    /// Whether a resize is waiting for the refresh interval after the last resize frame to close.
    #[must_use]
    pub const fn resize_owed(&self) -> bool {
        self.pace.owed
    }

    /// Whether the last frame could not be seen and will be drawn again.
    #[must_use]
    pub fn redraw_owed(&self) -> bool {
        self.presentation.retry.redraw_owed() || self.has_async_gpu_error_pending()
    }

    fn ui_health_followup_due(&self) -> bool {
        self.ui_health.needs_followup_full_build(
            self.ui_health_now_ms(),
            self.input.buttons.is_empty(),
            self.driver.ui().has_pointer_capture(),
        )
    }

    fn ui_health_wake_delay(&self, refresh_delay: Duration) -> Option<Duration> {
        self.ui_health
            .next_wake_delay_ms(
                self.ui_health_now_ms(),
                self.input.buttons.is_empty(),
                self.driver.ui().has_pointer_capture(),
            )
            .map(|ms| {
                if ms == 0 {
                    refresh_delay
                } else {
                    Duration::from_millis(ms)
                }
            })
    }

    /// Computes the next autonomous wake delay for embedded/timerless hosts.
    ///
    /// Returns `None` when idle (0 Hz sleep), the remaining backoff interval when occluded/hidden
    /// (`unseen_retry`) or busy-throttled (`busy_backoff`) so embedded timers do not spin at full
    /// refresh rate while hidden/busy, the remaining blink/tooltip wait when a timer deadline is
    /// scheduled, or `Some(refresh_delay)` when immediate animation, async GPU error recovery,
    /// resize pacing, dirty work, or next-refresh retry is owed.
    #[must_use]
    pub fn autonomous_wake_delay(&self, now: Instant, refresh_delay: Duration) -> Option<Duration> {
        if self.has_async_gpu_error_pending() {
            return Some(refresh_delay);
        }
        let detached = self.first_visible_pending()
            && self
                .reported_surface_visibility()
                .is_some_and(|v| !v.has_window);
        if let Some(delay) = self
            .presentation
            .retry
            .wake_delay(now, refresh_delay, detached)
        {
            return Some(delay);
        }
        let deferred_ready = match self.presentation.deferred {
            DeferredPresent::None => false,
            DeferredPresent::UntilSurfaceReady => self.window.surface_ready(),
            DeferredPresent::CpuOccluded => {
                self.window.surface_ready()
                    && !self.explicitly_hidden
                    && !self.reported_surface_occluded()
            }
        };
        if self.resize_owed()
            || deferred_ready
            || self.driver.ui().is_animating()
            || self.with_diag_session(|this| this.driver.wants_frame())
        {
            return Some(refresh_delay);
        }
        let blink = self.driver.blink_wait_s().map(|w| {
            if !w.is_finite() || w <= 0.0 {
                refresh_delay
            } else {
                Duration::from_secs_f64(w.min(60.0))
            }
        });
        let first = self
            .first_visible_recheck
            .filter(|_| !detached)
            .map(|at| at.saturating_duration_since(now));
        let ui_health = self.ui_health_wake_delay(refresh_delay);
        let wall_clock = (self.first_visible_pending()
            && !self.wall_clock_visibility_timeout_reported)
            .then(|| {
                (self.opened_at + WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT)
                    .saturating_duration_since(now)
            });
        [blink, first, ui_health, wall_clock]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn wants_frame(&self) -> bool {
        self.last_animating
            || self.pace.owed
            || self.redraw_owed()
            || self.ui_health_followup_due()
            || match self.presentation.deferred {
                DeferredPresent::None => false,
                DeferredPresent::UntilSurfaceReady => self.window.surface_ready(),
                DeferredPresent::CpuOccluded => {
                    self.window.surface_ready()
                        && !self.explicitly_hidden
                        && !self.reported_surface_occluded()
                }
            }
            || self.driver.ui().is_animating()
            || self.with_diag_session(|this| this.driver.wants_frame())
    }

    #[cfg(test)]
    pub(crate) fn set_test_unseen_retry_for_wake(&mut self, retry_at: Option<Instant>) {
        self.presentation.retry = match retry_at {
            Some(until) => PresentRetry::UnseenBackoff { until },
            None => PresentRetry::None,
        };
    }

    /// Runs the editor until `stop` is set or the window asks to close.
    pub fn run(&mut self, stop: &AtomicBool) -> Result<(), WindowError> {
        self.run_with(stop, |_, _, _| false)
    }

    pub fn resize(&mut self, width: u32, height: u32, scale: f64) {
        if width == 0 || height == 0 {
            return;
        }
        let scale = clamp_scale(scale, self.scale);
        self.resize_surface(
            (width, height),
            (physical_dim(width, scale), physical_dim(height, scale)),
            scale,
        );
    }

    fn resize_surface(
        &mut self,
        (width, height): (u32, u32),
        (phys_w, phys_h): (u32, u32),
        scale: f64,
    ) {
        self.window.set_scale(scale);
        self.sync_window_min_size(scale);
        self.window.resize(phys_w, phys_h);
        self.apply_resize(width, height, phys_w, phys_h, scale);
    }

    pub fn set_declared_min_size(&mut self, min: (u32, u32)) {
        self.declared_min = (min.0.max(1), min.1.max(1));
    }
    #[must_use]
    pub const fn declared_min_size(&self) -> (u32, u32) {
        self.declared_min
    }
    #[must_use]
    pub const fn logical_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    #[must_use]
    pub const fn physical_size(&self) -> (u32, u32) {
        (self.phys_width, self.phys_height)
    }
    #[must_use]
    pub const fn scale(&self) -> f64 {
        self.scale
    }
    /// Read-only reference to the centralized [`morf::ViewportState`].
    #[must_use]
    pub fn viewport(&self) -> &morf::ViewportState {
        self.driver.viewport()
    }
    /// Sets an explicit Settings UI scale override (`None` = `1.0`).
    pub fn set_user_scale_override(&mut self, scale: Option<f32>) {
        self.with_diag_session_mut(|this| {
            this.driver.set_user_scale_override(scale);
        });
    }
    /// Returns the explicit host DPI scale override, if any (`Some(1.0)` is distinct from `None`).
    #[must_use]
    pub const fn host_scale_override(&self) -> Option<f64> {
        self.host_scale_override
    }
    /// Sets or clears an explicit host DPI scale override, updating the native window and resizing
    /// physical buffers atomically without letting OS DPI events clobber it.
    pub fn set_host_scale_override(&mut self, scale: Option<f64>) {
        self.with_diag_session_mut(|this| {
            let clamped = scale
                .filter(|s| s.is_finite() && *s > 0.0)
                .map(|s| s.clamp(0.25, 8.0));
            this.host_scale_override = clamped;
            this.driver.set_host_scale_override(clamped);
            this.window.set_host_scale_override(clamped);
            let eff_dpi = clamped.unwrap_or(this.driver.viewport().os_dpi);
            this.resize(this.width, this.height, eff_dpi);
        });
    }

    /// Size the native child and renderer from the same host decision.
    pub(crate) fn apply_host_geometry(&mut self, geometry: crate::plugin::PendingGeometry) {
        if geometry.logical.is_none() && geometry.scale.is_none() {
            return;
        }
        self.with_diag_session_mut(|this| {
            let scale = if let Some(scale) = geometry.scale {
                this.host_scale_override = Some(scale);
                this.driver.set_host_scale_override(Some(scale));
                this.window.set_host_scale_override(Some(scale));
                scale
            } else {
                this.scale
            };
            let logical = geometry.logical.unwrap_or_else(|| this.logical_size());
            if let Some(pixels) = geometry.pixels {
                this.resize_surface(logical, pixels, scale);
            } else {
                this.resize(logical.0, logical.1, scale);
            }
        });
    }

    fn sync_window_background_color(&mut self, linear_rgba: [f32; 4]) {
        sync_window_bg_color(&mut self.window, &mut self.last_window_bg_rgba, linear_rgba);
    }
    #[must_use]
    pub const fn backdrop(&self) -> Backdrop {
        self.backdrop
    }
    /// Live-updates the window and renderer backdrop, returning the platform-granted level.
    pub fn set_backdrop(&mut self, backdrop: Backdrop) -> Backdrop {
        let granted = self.window.set_backdrop(backdrop);
        self.backdrop = granted;
        let transparent = granted >= Backdrop::Translucent;
        let clear = if transparent {
            Color::oklcha(0.0, 0.0, 0.0, 0.0)
        } else {
            Color::from_linear_rgba(morf::theme::LinearRgba::new(0.02, 0.022, 0.028, 1.0))
        };
        self.renderer.set_clear_color(clear);
        self.sync_window_background_color(self.renderer.clear_color());
        if let Err(err) = self.gpu.set_surface_transparent(transparent) {
            self.handle_backdrop_surface_error(&err, Instant::now());
        }
        self.presentation.mark_needs_full();
        self.driver.mark_dirty();
        granted
    }

    fn handle_backdrop_surface_error(&mut self, err: &FfiError, now: Instant) -> GpuRecoveryAction {
        let class = err.classify();
        let reason = format!("backdrop surface reattach ({class:?}): {err}");
        if self.presentation.surface.is_attached() {
            self.detach_gpu_surface(&reason);
        } else {
            diagnostics::log_event("warn", "gpu.surface_detached", &reason);
            self.record_gpu_failure("gpu.surface_detached", &reason);
        }
        let action = if class == GpuErrorClass::DeviceLost {
            let act = self.record_device_loss(now);
            match act {
                GpuRecoveryAction::RebuildDevice => {
                    self.simulate_device_loss_if_hw();
                    self.presentation.schedule_reattach();
                }
                GpuRecoveryAction::RetireToCpuFallback => self.retire_gpu_to_cpu(None),
                _ => {}
            }
            act
        } else {
            self.gpu.record_submit_failure(class, now)
        };
        if action != GpuRecoveryAction::RetireToCpuFallback {
            self.enter_cpu_fallback_inner(FallbackCause::SubmitFailed, 0, &reason, false);
        }
        action
    }

    pub fn window_scale(&self) -> Option<f64> {
        (!cfg!(target_os = "macos") && self.scale.is_finite() && self.scale > 0.0)
            .then_some(self.scale)
    }
    /// Consumes the single-use [`UserIntent`] minted during the most recent pointer-press/release or key-down event.
    pub fn take_user_intent(&mut self) -> Option<UserIntent> {
        self.pending_intent.borrow_mut().take()
    }
    pub(crate) fn set_intent_cell(&mut self, cell: Rc<RefCell<Option<UserIntent>>>) {
        self.pending_intent = cell;
    }

    /// Drains widget edits recorded since the previous call (bounded to the most recent 4096
    /// edits when undrained so callers that rely solely on [`View`] callbacks never accumulate
    /// unbounded memory).
    pub fn drain_frame_edits(&mut self) -> Vec<(morf::Id, Edit)> {
        self.frame_edits.drain(..).collect()
    }

    #[must_use]
    pub fn min_size(&self) -> Size {
        self.with_diag_session(|this| this.driver.min_size())
    }
    pub fn set_max_size(&mut self, max: Option<(u32, u32)>) {
        self.max_size = max.filter(|&(w, h)| w > 0 && h > 0);
    }
    #[must_use]
    pub const fn max_size(&self) -> Option<(u32, u32)> {
        self.max_size
    }

    /// Clamps `(w, h)` to `[min_size, max_size]` for VST3 `checkSizeConstraint`.
    #[must_use]
    pub fn check_size_constraint(&self, w: u32, h: u32) -> (u32, u32) {
        let (min_w, min_h) = self.min_size_u32();
        let (mut cw, mut ch) = (w.max(min_w), h.max(min_h));
        if let Some((max_w, max_h)) = self.max_size {
            (cw, ch) = (cw.min(max_w.max(min_w)), ch.min(max_h.max(min_h)));
        }
        (cw, ch)
    }

    /// Adjusts `(w, h)` for CLAP resize hints consistently with [`Self::check_size_constraint`].
    #[must_use]
    pub fn adjust_size(&self, w: u32, h: u32) -> (u32, u32) {
        self.check_size_constraint(w, h)
    }
    #[must_use]
    pub const fn window(&self) -> &NativeWindow {
        &self.window
    }
    #[must_use]
    pub const fn window_mut(&mut self) -> &mut NativeWindow {
        &mut self.window
    }
    #[must_use]
    pub fn driver(&self) -> &Driver<V> {
        &self.driver
    }
    #[must_use]
    pub fn driver_mut(&mut self) -> &mut Driver<V> {
        &mut self.driver
    }
    fn log_fallback(&self, msg: &str) {
        let backend = self.gpu.capabilities().backend;
        diagnostics::log_event("warn", "gpu.fallback", &format!("{backend:?}: {msg}"));
        if backend != GpuActiveBackend::ParallelCpu {
            eprintln!("morf GPU fallback ({backend:?}): {msg}");
        }
    }

    fn retry_gate_armed(&self) -> bool {
        self.gpu.retry_gate().attempts() > 0 || self.gpu.retry_gate().is_retired()
    }

    fn evaluate_retry_gate_now(&mut self) -> bool {
        let current_fp = self.gpu.recovery_fingerprint();
        matches!(
            self.evaluate_gpu_retry_after_fallback(Instant::now(), &current_fp),
            HardwareRetryDecision::RetryHardware { .. }
        )
    }

    fn should_try_gpu(&mut self) -> bool {
        if self.presentation.policy.is_explicit_cpu() {
            return false;
        }
        let retry_armed = self.retry_gate_armed();
        if self.presentation.policy == GpuPolicy::RetiredToCpu {
            return retry_armed && self.evaluate_retry_gate_now();
        }
        match &mut self.presentation.gpu_state {
            GpuState::Active | GpuState::NeedsFull => true,
            GpuState::CpuFallback {
                cause: FallbackCause::Encode(why),
                fingerprint,
                ..
            } => fallback_fingerprint(self.driver.ui().scene(), *why) != *fingerprint,
            GpuState::CpuFallback {
                cause: FallbackCause::SubmitFailed | FallbackCause::NotDispatched,
                retry_in,
                ..
            } => {
                if retry_armed {
                    return self.evaluate_retry_gate_now();
                }
                if *retry_in > 0 {
                    *retry_in -= 1;
                    false
                } else {
                    true
                }
            }
        }
    }

    fn enter_cpu_fallback(&mut self, cause: FallbackCause, fingerprint: u64, msg: &str) {
        self.enter_cpu_fallback_inner(cause, fingerprint, msg, true);
    }

    fn enter_cpu_fallback_inner(
        &mut self,
        cause: FallbackCause,
        fingerprint: u64,
        msg: &str,
        record_failure: bool,
    ) {
        let prev = self.presentation.gpu_state;
        let same_cause = matches!(prev, GpuState::CpuFallback { cause: c, .. } if c == cause);
        let backoff = match cause {
            FallbackCause::Encode(_) => 0,
            FallbackCause::SubmitFailed | FallbackCause::NotDispatched => {
                let prev_backoff = match prev {
                    GpuState::CpuFallback { backoff, .. } => backoff,
                    _ => 0,
                };
                GpuState::next_backoff(prev_backoff)
            }
        };
        if !same_cause {
            self.log_fallback(msg);
            if let FallbackCause::Encode(fb) = cause {
                let bit = 1u8 << fb.index();
                if (self.reported_encode_fallbacks & bit) == 0 {
                    self.reported_encode_fallbacks |= bit;
                    self.record_error("ui.encode_fallback", &format!("{fb:?}: {msg}"));
                }
            } else if record_failure && self.raw_surface_handle().is_some() {
                let reason = if cause == FallbackCause::SubmitFailed {
                    "runtime.submit_failed"
                } else {
                    "runtime.not_dispatched"
                };
                self.record_gpu_failure(reason, msg);
            }
        }
        self.presentation.gpu_state = GpuState::cpu_fallback(cause, fingerprint, backoff);
    }

    fn encode_gpu(
        &mut self,
        eff_scale: f32,
        vp: [u32; 2],
        prepend_clear: Option<[f32; 4]>,
    ) -> Option<bool> {
        let mut atlas_grew = false;
        self.gpu_encoder
            .encode(self.driver.ui().scene(), eff_scale, vp, prepend_clear);
        if self.gpu_encoder.fallback() == Some(Fallback::Images)
            && !self.presentation.policy.is_cpu_locked()
            && self.gpu.capabilities().backend != GpuActiveBackend::ParallelCpu
            && !scene_has_unfit_image_beyond_max(
                self.driver.ui().scene(),
                self.atlas.image_max_side,
            )
        {
            while let Some(next_side) = crate::images::next_image_atlas_side(self.atlas.image_side)
                .filter(|&s| s <= self.atlas.image_max_side)
            {
                let desc = AtlasTextureDesc::images(AtlasTextureId::IMAGES, next_side)
                    .with_storage(self.atlas.images_has_storage);
                match self.gpu.register_atlas(desc) {
                    Ok(()) => {
                        self.atlas.image_side = next_side;
                        self.atlas.images_registered = true;
                        self.atlas.epoch = self.atlas.epoch.saturating_add(1);
                        atlas_grew = true;
                        self.presentation.mark_needs_full();
                        self.gpu_encoder.images_mut().resize_side(next_side);
                        self.gpu_encoder.set_cull(None);
                        self.gpu_encoder
                            .encode(self.driver.ui().scene(), eff_scale, vp, None);
                        self.sync_compute_handle();
                        if self.gpu_encoder.fallback() != Some(Fallback::Images) {
                            break;
                        }
                    }
                    Err(err) => {
                        self.atlas.image_max_side = self.atlas.image_side;
                        diagnostics::log_event(
                            "warn",
                            "gpu.atlas_grow_failed",
                            &format!(
                                "images atlas grow {} -> {} failed ({:?}): {err}",
                                self.atlas.image_side,
                                next_side,
                                self.gpu.capabilities().backend
                            ),
                        );
                        break;
                    }
                }
            }
        }
        if let Some(why) = self.gpu_encoder.fallback() {
            self.fallbacks.encode[why.index()] += 1;
            let fp = fallback_fingerprint(self.driver.ui().scene(), why);
            self.enter_cpu_fallback(FallbackCause::Encode(why), fp, &format!("encode: {why:?}"));
            return None;
        }
        Some(atlas_grew)
    }

    fn apply_gpu_present_retry(&mut self, drawn: bool, outcome: morf_hal_native::PresentOutcome) {
        let interval = self.refresh_interval();
        if self
            .presentation
            .record_gpu_present_outcome(drawn, outcome, interval, Instant::now())
        {
            self.gpu.trim_fx_pools();
        }
    }

    fn sync_gpu_frame(&mut self, eff_scale: f32) -> bool {
        let drawn = self.draw_gpu_frame(eff_scale);
        self.apply_gpu_present_retry(drawn, self.gpu.last_present_outcome());
        drawn
    }

    fn draw_gpu_frame(&mut self, eff_scale: f32) -> bool {
        self.draw_gpu_frame_with(eff_scale, |gpu, frame, rec_uploads, fx| {
            gpu.submit_frame_full(frame, rec_uploads, fx)
        })
    }

    fn record_compute_failure(&mut self, msg: String, mark_needs_full: bool) {
        self.gpu.clear_queued_compute();
        self.fallbacks.compute_failed += 1;
        self.compute.record_failure(msg);
        if mark_needs_full {
            self.presentation.gpu_state = GpuState::NeedsFull;
            self.sync_compute_handle();
        }
    }

    fn abort_queued_compute(&mut self, has_queued_compute: bool, msg: impl Into<String>) {
        if has_queued_compute {
            self.record_compute_failure(msg.into(), false);
        } else {
            self.gpu.clear_queued_compute();
        }
    }

    /// Computes a single authoritative [`FrameDamagePlan`] upfront before encoding so normal
    /// frames (partial UI, compute dirty subrect, resize, expose, backdrop/HDR transitions)
    /// execute at most one scene encode.
    fn plan_gpu_frame_damage(
        &self,
        eff_scale: f32,
        pw: u32,
        ph: u32,
        compute_ops: &[PendingComputeOp],
        has_target_compute: bool,
    ) -> FrameDamagePlan {
        let missing_slot = has_target_compute
            && compute_ops
                .iter()
                .filter_map(PendingComputeOp::target_image)
                .any(|(id, sz)| self.gpu_encoder.images().slot_origin(id, sz).is_none());
        let dmg_rects = self.renderer.last_damage_rects();
        let covers_all = |r: Rect| r.x <= 0.0 && r.y <= 0.0 && r.w >= pw as f32 && r.h >= ph as f32;
        let base = if self.presentation.needs_full_gpu_frame()
            || !self.gpu.keeps_target([pw, ph])
            || self.gpu_encoder.has_pending_atlas_reset()
            || missing_slot
        {
            FrameDamage::Full
        } else if dmg_rects.is_empty() {
            FrameDamage::None
        } else if dmg_rects.len() == 1 && covers_all(dmg_rects[0]) {
            FrameDamage::Full
        } else if dmg_rects.len() <= FrameDamage::MAX_TILES {
            damage_tiles_from_iter(self.renderer.damage_px(pw, ph))
        } else if let Some(c) =
            coalesce_damage_tiles(dmg_rects, FrameDamage::MAX_TILES, (pw as f32) * (ph as f32))
        {
            damage_tiles_from_iter(
                c.into_iter()
                    .map(|r| rect_to_px_clamped(r, pw, ph))
                    .filter(|px| px[2] > 0 && px[3] > 0),
            )
        } else {
            FrameDamage::Full
        };
        let mut damage = if has_target_compute {
            union_compute_dirty_damage(
                &base,
                compute_ops
                    .iter()
                    .filter_map(PendingComputeOp::target_dirty),
                |t| {
                    self.gpu_encoder
                        .image_damage_rects(t.image_id, t.image_size, t.dirty_rect)
                },
            )
        } else {
            base
        };
        if matches!(damage, FrameDamage::None)
            && self.presentation.presented_phys_size != Some((pw, ph))
        {
            damage = FrameDamage::Full;
        }
        damage =
            promote_translucent_gpu_damage(&damage, self.backdrop, self.gpu.capabilities().backend);
        let FrameDamage::Tiles { rects, len } = damage else {
            return FrameDamagePlan::from_frame_damage(&damage);
        };
        let merged = damage.merged_bbox();
        let req =
            scan_scene_gpu_requirements(self.driver.ui().scene(), eff_scale, &rects[..len], merged);
        if req.scene_has_effects != self.presentation.last_gpu_had_effects {
            return FrameDamagePlan::Full;
        }
        let (plan_dmg, fx, peak) = match (req.tile_merges_tiles, merged) {
            (true, Some(bbox)) => (
                FrameDamage::from_tiles(&[bbox]).unwrap_or(FrameDamage::Full),
                true,
                req.merged_hdr_peak,
            ),
            _ => (damage, req.tile_has_effects, req.tile_hdr_peak),
        };
        if self.gpu.switches_target(peak, fx, &plan_dmg) {
            return FrameDamagePlan::Full;
        }
        FrameDamagePlan::from_frame_damage(&plan_dmg)
    }

    fn fail_lazy_atlas_register(&mut self, name: &str, err: &FfiError) -> String {
        let detail = format!(
            "lazy {name} atlas registration failed ({:?}): {err}",
            self.gpu.capabilities().backend
        );
        diagnostics::log_event("warn", "gpu.atlas_register_failed", &detail);
        self.record_ffi_gpu_error(
            "gpu.atlas_register_failed",
            err,
            0,
            "RegisterAtlas",
            &detail,
        );
        self.enter_cpu_fallback(FallbackCause::SubmitFailed, 0, &detail);
        detail
    }

    fn draw_gpu_frame_with<F>(&mut self, eff_scale: f32, mut submit: F) -> bool
    where
        F: FnMut(
            &mut GpuPresenter,
            &GpuFrame<'_>,
            &[RecordUpload<'_>],
            &GpuFrameEffects<'_>,
        ) -> Result<GpuSubmitReceipt, GpuSubmitError>,
    {
        if !self.window.surface_ready() {
            self.presentation.defer(DeferredPresent::UntilSurfaceReady);
            self.gpu_encoder.images_mut().clear_pending_gpu_pins();
            return false;
        }
        // Always drain pending compute ops up front so CPU fallbacks never leak queued staging buffers.
        let compute_ops = self.compute.drain_pending();
        let (pw, ph) = (self.phys_width, self.phys_height);
        if pw == 0 || ph == 0 {
            self.gpu_encoder.images_mut().clear_pending_gpu_pins();
            return false;
        }
        let has_target_compute = compute_ops.iter().any(|p| p.target_image().is_some());
        if has_target_compute {
            if (!self.atlas.images_registered || !self.atlas.images_has_storage)
                && self.gpu.supports_compute()
            {
                match register_images_atlas_with(self.atlas.image_side, true, |d| {
                    self.gpu.register_atlas(d)
                }) {
                    Ok(side) => {
                        self.atlas.images_registered = true;
                        self.atlas.images_has_storage = true;
                        if self.atlas.resize_to(side) {
                            self.gpu_encoder.images_mut().resize_side(side);
                        } else {
                            self.atlas.epoch = self.atlas.epoch.saturating_add(1);
                        }
                        if !self.gpu_encoder.images().is_empty() {
                            self.gpu_encoder.images_mut().reset();
                        }
                        self.presentation.mark_needs_full();
                        self.sync_compute_handle();
                    }
                    Err(err) => {
                        let msg = format!("IMAGES storage atlas upgrade failed: {err}");
                        diagnostics::log_event("warn", "gpu.atlas_storage_upgrade_failed", &msg);
                        self.gpu_encoder.images_mut().clear_pending_gpu_pins();
                        self.record_compute_failure(msg, false);
                        self.sync_compute_handle();
                        return false;
                    }
                }
            }
            self.gpu_encoder.images_mut().set_pending_gpu_managed(
                compute_ops
                    .iter()
                    .filter_map(|p| p.target_image().map(|(id, _)| id)),
            );
        }
        let plan = self.plan_gpu_frame_damage(eff_scale, pw, ph, &compute_ops, has_target_compute);
        let mut damage = plan.frame_damage();
        let encoded_ok = match plan {
            FrameDamagePlan::None => true,
            FrameDamagePlan::Partial { rects, len } => {
                let mut cull = [[0.0f32; 4]; FrameDamage::MAX_TILES];
                for (dst, src) in cull.iter_mut().zip(&rects[..len]) {
                    *dst = src.map(|v| v as f32);
                }
                self.gpu_encoder.set_cull_rects(&cull[..len]);
                match self.encode_gpu(eff_scale, [pw, ph], Some(self.renderer.clear_color())) {
                    None => false,
                    Some(atlas_grew) => {
                        if atlas_grew || self.gpu_encoder.atlas_reset() {
                            damage = FrameDamage::Full;
                        }
                        true
                    }
                }
            }
            FrameDamagePlan::Full => {
                self.gpu_encoder.set_cull(None);
                self.encode_gpu(eff_scale, [pw, ph], None).is_some()
            }
        };
        self.gpu_encoder.images_mut().clear_pending_gpu_pins();
        if !encoded_ok {
            return false;
        }

        self.gpu.clear_queued_compute();
        let mut pending_receipts = Vec::with_capacity(compute_ops.len());
        let mut pending_uploads: Vec<(ComputeBufferId, u64)> = Vec::new();
        for pending in compute_ops {
            let op_res = match pending {
                PendingComputeOp::Direct(op) => Ok(op),
                PendingComputeOp::ImageDispatch {
                    image_id,
                    image_size,
                    build,
                    ..
                } => self
                    .gpu_encoder
                    .images()
                    .slot_origin(image_id, image_size)
                    .ok_or_else(|| {
                        format!(
                            "compute image {image_id} ({image_size:?}) missing from IMAGES atlas"
                        )
                    })
                    .and_then(|origin| {
                        build(ImageAtlasSlot {
                            atlas: AtlasTextureId::IMAGES,
                            origin,
                            size: image_size,
                        })
                    })
                    .map(ComputeOp::Dispatch),
            };
            let queued = op_res.and_then(|op| {
                let r = match &op {
                    ComputeOp::Dispatch(d) => Some(ComputeReceipt {
                        pipeline: d.pipeline,
                        workgroups: d.workgroups,
                        gpu_ns: None,
                    }),
                    _ => None,
                };
                let u = match &op {
                    ComputeOp::UploadBuffer(up) if !up.data.is_empty() => {
                        Some((up.buffer, up.data.len() as u64))
                    }
                    _ => None,
                };
                self.gpu
                    .queue_compute_op(op)
                    .map(|()| (r, u))
                    .map_err(|e| format!("queue_compute_op failed: {e}"))
            });
            match queued {
                Ok((r, u)) => {
                    pending_receipts.extend(r);
                    pending_uploads.extend(u);
                }
                Err(msg) => {
                    eprintln!("morf GPU compute failed: {msg}");
                    self.record_compute_failure(msg, true);
                    return false;
                }
            }
        }
        let has_queued_compute = !pending_receipts.is_empty() || !pending_uploads.is_empty();
        self.sync_compute_handle();
        let (submit_res, curves, ramps, images, data, records) = loop {
            let mut images = self.gpu_encoder.images().pending_bytes() > 0;
            if images && !self.atlas.images_registered {
                let Some(resized) = self.ensure_lazy_images_atlas(eff_scale, [pw, ph]) else {
                    self.abort_queued_compute(
                        has_queued_compute,
                        "lazy IMAGES atlas registration failed with queued compute",
                    );
                    return false;
                };
                if resized {
                    damage = FrameDamage::Full;
                }
                images = self.gpu_encoder.images().pending_bytes() > 0;
            }
            let data = self.gpu_encoder.data().pending_bytes() > 0;
            if data && !self.atlas.shader_data_registered {
                let desc = AtlasTextureDesc::shader_data(
                    AtlasTextureId::SHADER_DATA,
                    crate::images::DATA_TEXTURE_SIDE,
                );
                match self.gpu.register_atlas(desc) {
                    Ok(()) => self.atlas.shader_data_registered = true,
                    Err(err) => {
                        let detail = self.fail_lazy_atlas_register("SHADER_DATA", &err);
                        self.abort_queued_compute(has_queued_compute, detail);
                        return false;
                    }
                }
            }
            let curves = self.gpu_encoder.glyph_curves().dirty_rows().is_some();
            let ramps = !self.gpu_encoder.ramp_atlas().dirty_rows().is_empty();
            let records = self.gpu_encoder.record_arena().has_pending();
            let res = {
                let uploads: Vec<_> = pending_glyph_curve_uploads(
                    self.gpu_encoder.glyph_curves(),
                    AtlasTextureId::GLYPH_CURVES,
                    &mut self.curve_staging,
                )
                .into_iter()
                .chain(pending_ramp_atlas_uploads(
                    self.gpu_encoder.ramp_atlas(),
                    AtlasTextureId::COLOR_RAMP,
                    &mut self.ramp_staging,
                ))
                .chain(self.gpu_encoder.images().uploads(AtlasTextureId::IMAGES))
                .chain(self.gpu_encoder.data().uploads(AtlasTextureId::SHADER_DATA))
                .collect();
                if matches!(damage, FrameDamage::None)
                    && uploads.is_empty()
                    && !records
                    && !has_queued_compute
                {
                    return self.gpu_target();
                }
                let (prims, styles) = if matches!(damage, FrameDamage::None) {
                    (&[][..], &[][..])
                } else {
                    (self.gpu_encoder.prims(), self.gpu_encoder.styles())
                };
                let clear_color = matches!(damage, FrameDamage::Full).then(|| {
                    self.gpu_encoder
                        .cover()
                        .unwrap_or(self.renderer.clear_color())
                });
                #[cfg(feature = "hot-reload")]
                let resolved_shaders = self.hot_reload.resolve_gpu_list(self.gpu_encoder.shaders());
                #[cfg(feature = "hot-reload")]
                let shaders = resolved_shaders.as_slice();
                #[cfg(not(feature = "hot-reload"))]
                let shaders = self.gpu_encoder.shaders();
                let rec_uploads: Vec<_> = if records {
                    self.gpu_encoder.record_arena().pending_uploads().collect()
                } else {
                    Vec::new()
                };
                let fx = self.gpu_encoder.effects();
                self.gpu
                    .set_glyph_curve_generation(self.gpu_encoder.glyph_curves().generation());
                if self.backdrop == Backdrop::Opaque {
                    let bg_linear = self
                        .gpu_encoder
                        .cover()
                        .unwrap_or(self.renderer.clear_color());
                    sync_window_bg_color(
                        &mut self.window,
                        &mut self.last_window_bg_rgba,
                        bg_linear,
                    );
                }
                self.window.prepare_gpu_present(pw, ph);
                submit(
                    &mut self.gpu,
                    &GpuFrame {
                        damage,
                        prims,
                        styles,
                        atlas_uploads: &uploads,
                        viewport: [pw, ph],
                        clear_color,
                        shaders,
                    },
                    &rec_uploads,
                    &fx,
                )
            };
            // Runtime HAL safety-net retry (only on unexpected mid-frame target switch).
            if matches!(res, Err(GpuSubmitError::Ffi(FfiError::NeedsFullFrame)))
                && !matches!(damage, FrameDamage::Full)
            {
                self.gpu_encoder.set_cull(None);
                if self.encode_gpu(eff_scale, [pw, ph], None).is_none() {
                    self.abort_queued_compute(
                        has_queued_compute,
                        "full-frame retry encode failed with queued compute",
                    );
                    return false;
                }
                damage = FrameDamage::Full;
                continue;
            }
            break (res, curves, ramps, images, data, records);
        };
        match submit_res {
            Ok(receipt) => {
                self.last_gpu_receipt = Some(receipt);
                if receipt.hardware_dispatched {
                    if receipt.confirms_gpu_recovery() && !self.has_async_gpu_error_pending() {
                        let shown_sz =
                            (receipt.draw_calls > 0 || receipt.damage_px > 0).then_some((pw, ph));
                        self.presentation.on_gpu_confirmed_recovery(shown_sz);
                        self.gpu.record_submit_success();
                        self.release_cpu_buffers_if_gpu_active();
                    }
                    if receipt.executed_gpu_work() {
                        if matches!(damage, FrameDamage::Full) {
                            self.presentation.last_gpu_had_effects =
                                scene_has_gpu_effects(self.driver.ui().scene());
                        }
                        self.compute.record_upload_bytes(&pending_uploads);
                        for r in pending_receipts {
                            self.compute.record_receipt(r);
                        }
                        if curves {
                            self.gpu_encoder.glyph_curves_mut().clear_dirty();
                        }
                        if ramps {
                            self.gpu_encoder.ramp_atlas_mut().clear_dirty();
                        }
                        if images {
                            self.gpu_encoder.images_mut().sent();
                        }
                        if data {
                            self.gpu_encoder.data_mut().sent();
                        }
                        if records {
                            self.gpu_encoder.records_sent();
                        }
                    }
                } else {
                    if has_queued_compute {
                        self.record_compute_failure(
                            "frame fell back from hardware GPU before compute ran".to_owned(),
                            false,
                        );
                    }
                    self.fallbacks.not_dispatched += 1;
                    self.record_gpu_failure(
                        "gpu.submit_not_dispatched",
                        &format!(
                            "{:?}: frame not hardware-dispatched",
                            self.gpu.capabilities().backend
                        ),
                    );
                    if self.gpu.capabilities().backend == GpuActiveBackend::ParallelCpu {
                        self.detach_gpu_surface("backend degraded to ParallelCpu");
                    }
                    self.enter_cpu_fallback(
                        FallbackCause::NotDispatched,
                        0,
                        "frame not hardware-dispatched",
                    );
                }
                receipt.hardware_dispatched
            }
            Err(e) => {
                self.abort_queued_compute(
                    has_queued_compute,
                    format!("submit_frame failed with queued compute: {e}"),
                );
                let _ = self.handle_gpu_submit_error(&e, Instant::now());
                false
            }
        }
    }

    fn handle_gpu_submit_error(&mut self, e: &GpuSubmitError, now: Instant) -> GpuRecoveryAction {
        let error_class = if self.gpu.capabilities().backend == GpuActiveBackend::ParallelCpu {
            GpuErrorClass::DeviceLost
        } else {
            e.classify()
        };
        let action = if error_class == GpuErrorClass::DeviceLost {
            self.record_device_loss(now)
        } else {
            self.gpu.record_submit_failure(error_class, now)
        };
        self.fallbacks.submit_failed += 1;
        let reporting_backend = self.gpu.take_last_error_backend();
        let (api_call, default_domain, code) = e.structured_parts();
        let (domain, frame_no) = self
            .gpu
            .take_last_error_domain_and_frame()
            .unwrap_or((default_domain, None));
        let frame_tag = frame_no.map_or_else(String::new, |f| format!(", frame={f}"));
        let detail = format!(
            "{reporting_backend:?}: submit_frame failed ({error_class:?} -> {action:?}{frame_tag}): {e}"
        );
        let pipeline_id = match e {
            GpuSubmitError::Ffi(FfiError::PipelineCreationFailed { backend, .. }) => *backend,
            _ => "",
        };
        let action_str = format!("{action:?}");
        self.record_gpu_error_detail(
            "gpu.submit_failed",
            api_call,
            domain,
            code,
            pipeline_id,
            u32::from(self.presentation.surface.failed_attempts()),
            &action_str,
            &detail,
        );
        match action {
            GpuRecoveryAction::RebuildSwapchain | GpuRecoveryAction::ShrinkCachesAndRetry => {
                let tag = if action == GpuRecoveryAction::RebuildSwapchain {
                    self.gpu.invalidate_swapchain();
                    "swapchain rebuild"
                } else {
                    self.gpu.reclaim_memory_for_oom();
                    "oom cache shrink"
                };
                self.reset_encoder_gpu_resources();
                self.detach_gpu_surface_for_cpu_fallback(Some(&format!("{tag}: {e}")));
            }
            GpuRecoveryAction::RecreateSurface | GpuRecoveryAction::RetryAfterBackoff => {
                let (ok_msg, fail_msg) = if action == GpuRecoveryAction::RecreateSurface {
                    ("surface lost", "surface recovery retries exhausted")
                } else {
                    (
                        "transient backend submit error",
                        "backend submit retries exhausted",
                    )
                };
                if self.presentation.surface.failed_attempts() < MAX_GPU_REATTACH_ATTEMPTS {
                    self.reset_encoder_gpu_resources();
                    self.detach_surface_inner(&format!("{ok_msg}: {e}"), true, true);
                } else {
                    self.retire_gpu_to_cpu(Some(&format!("{fail_msg}: {e}")));
                }
            }
            GpuRecoveryAction::RebuildDevice => {
                self.detach_gpu_surface(&format!("device lost (bounded rebuild scheduled): {e}"));
                self.simulate_device_loss_if_hw();
                if self.raw_surface_handle().is_some() {
                    self.presentation.schedule_reattach();
                }
            }
            GpuRecoveryAction::RetireToCpuFallback => {
                self.retire_gpu_to_cpu(Some(&format!("fatal submit error ({error_class:?}): {e}")));
            }
        }
        if self.phys_width > 0
            && self.phys_height > 0
            && !self.pixmap.data().is_empty()
            && let Err(reason) = GpuPresenter::validate_cpu_fallback_buffer(
                self.phys_width,
                self.phys_height,
                self.pixmap.data().len(),
            )
        {
            self.pixmap
                .resize_in_place(self.phys_width, self.phys_height);
            diagnostics::log_event("warn", "gpu.cpu_fallback_pixmap_rebuilt", reason);
        }
        self.enter_cpu_fallback_inner(
            FallbackCause::SubmitFailed,
            0,
            &format!("submit_frame failed ({error_class:?}): {e}"),
            false,
        );
        action
    }

    fn evaluate_gpu_retry_after_fallback(
        &mut self,
        now: Instant,
        current_fp: &DriverFingerprint,
    ) -> HardwareRetryDecision {
        let driver_changed = current_fp != self.gpu.retry_gate().failed_fingerprint();
        let decision = self.gpu.evaluate_hardware_retry(now, current_fp);
        if let HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild,
        } = decision
        {
            if driver_changed {
                self.presentation.device_loss = DeviceLossTracker::default();
            }
            if !self.presentation.policy.is_explicit_cpu() {
                self.presentation.policy = GpuPolicy::Auto;
            }
            if force_full_target_rebuild {
                self.presentation.gpu_state = GpuState::NeedsFull;
                self.driver.mark_dirty();
            }
            if self.window.raw_surface_handle().is_some() {
                self.presentation.schedule_reattach();
            }
        }
        decision
    }

    /// Frames presented from the CPU pixmap because the GPU did not draw them, by reason.
    #[must_use]
    pub const fn fallback_counts(&self) -> FallbackCounts {
        self.fallbacks
    }

    #[must_use]
    pub const fn close_requested(&self) -> bool {
        self.close_requested
    }
    #[must_use]
    pub const fn gpu_backend(&self) -> GpuActiveBackend {
        self.gpu.capabilities().backend
    }
    #[must_use]
    pub const fn gpu_surface_attached(&self) -> bool {
        self.presentation.surface.is_attached()
    }
    /// Whether CPU presentation is locked (`MORF_FORCE_CPU=1`, tripped crash sentinel, atlas failure, or runtime GPU retirement).
    #[must_use]
    pub const fn gpu_forced_cpu_mode(&self) -> bool {
        self.presentation.policy.is_cpu_locked()
    }
    /// Outcome of initial GPU presenter selection and atlas registration.
    #[must_use]
    pub const fn gpu_init_status(&self) -> GpuInitStatus {
        self.gpu_init_status
    }
    /// Whether GPU initialization unexpectedly failed despite a hardware adapter being present.
    #[must_use]
    pub const fn had_gpu_init_failure(&self) -> bool {
        matches!(self.gpu_init_status, GpuInitStatus::InitFailed)
    }
    /// Cumulative number of GPU scene encode passes executed by this editor's encoder.
    ///
    /// Normal, partial, compute, effect-toggle, resize, expose, and reveal frames plan damage
    /// upfront and execute at most one encode pass; atlas growth/exhaustion or an unexpected
    /// runtime HAL `NeedsFullFrame` safety-net fallback can trigger at most one bounded retry.
    #[doc(hidden)]
    #[must_use]
    pub const fn gpu_scene_encode_count(&self) -> u64 {
        self.gpu_encoder.encode_passes()
    }
    /// Sets the HDR present pass. Without a surface, a config makes the offscreen present image the frame.
    pub fn set_present_config(&mut self, config: Option<PresentConfig>) {
        let key = |c: PresentConfig| {
            (
                c.bloom_intensity.to_bits(),
                c.bloom_threshold.to_bits(),
                c.exposure.to_bits(),
                c.dither,
                c.direct,
            )
        };
        let has_hdr = |c: PresentConfig| {
            c.bloom_intensity > 0.0 || (c.exposure - 1.0).abs() > 1e-6 || !c.direct
        };
        let changed = self.present_config.map(key) != config.map(key);
        let hdr_visual_changed =
            changed && (self.present_config.is_some_and(has_hdr) || config.is_some_and(has_hdr));
        self.present_config = config;
        let offscreen = config.is_some()
            && !self.presentation.surface.is_attached()
            && self.raw_surface_handle().is_none()
            && !self.presentation.policy.is_cpu_locked();
        self.presentation.offscreen_present = offscreen;
        if offscreen || hdr_visual_changed || (changed && self.presentation.surface.is_attached()) {
            if self.gpu_target() {
                self.presentation.gpu_state = GpuState::NeedsFull;
            }
            self.driver.mark_dirty();
            if hdr_visual_changed {
                self.pace.deferred_expose = true;
            }
        }
        let sw_hdr = config
            .filter(|&c| has_hdr(c))
            .map(|c| morf::gpu::HdrPresentConfig {
                bloom_intensity: c.bloom_intensity,
                bloom_threshold: c.bloom_threshold,
                exposure: c.exposure,
                dither: c.dither,
            });
        self.renderer.set_hdr_present(sw_hdr);
        self.gpu.set_present_config(config);
        self.sync_compute_handle();
    }
    fn sync_compute_handle(&mut self) {
        let cap = self.gpu.compute_capability();
        let avail = !self.presentation.policy.is_cpu_locked() && cap.supported && self.gpu_target();
        self.compute.sync_status(
            cap,
            avail,
            self.gpu_encoder
                .images()
                .reset_count()
                .saturating_add(self.atlas.epoch),
        );
    }
    /// Editor-thread handle for submitting generic zero-readback GPU compute passes into `AtlasTextureId::IMAGES`.
    #[must_use]
    pub fn compute_handle(&self) -> GpuComputeHandle {
        self.compute.clone()
    }
    /// Immediately releases all idle cached GPU FX render targets (also invoked automatically on
    /// hide, occlusion, and 0-Hz idle settle).
    pub fn trim_fx_pools(&mut self) {
        self.gpu.trim_fx_pools();
    }

    /// Resident RGBA16F bytes currently held in off-screen GPU FX target pools.
    #[must_use]
    pub fn fx_pool_resident_bytes(&self) -> u64 {
        self.gpu.fx_pool_resident_bytes()
    }

    /// Hardware compute capability of the active native GPU backend.
    #[must_use]
    pub fn compute_capability(&mut self) -> ComputeCapability {
        self.gpu.compute_capability()
    }
    /// Whether generic zero-readback GPU compute dispatch is supported by this editor's GPU backend.
    #[must_use]
    pub fn supports_compute(&mut self) -> bool {
        self.gpu.supports_compute()
    }
    /// Registers a GPU atlas texture on the active [`GpuPresenter`] (e.g. `AtlasTextureId::COMPUTE_TARGET`).
    pub fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
        let id = desc.id;
        let res = self.gpu.register_atlas(desc);
        if res.is_ok() {
            if id == AtlasTextureId::IMAGES {
                self.atlas.images_registered = true;
                self.atlas.image_side = desc.width;
                self.atlas.images_has_storage = desc.storage;
            } else if id == AtlasTextureId::SHADER_DATA {
                self.atlas.shader_data_registered = true;
            }
        }
        if let Err(err) = &res {
            let detail = format!("atlas {id:?}: {err}");
            diagnostics::log_event("error", "gpu.atlas_register_failed", &detail);
            self.record_ffi_gpu_error(
                "gpu.atlas_register_failed",
                err,
                0,
                "RegisterAtlas",
                &detail,
            );
        }
        res
    }

    fn ensure_lazy_images_atlas(&mut self, eff_scale: f32, vp: [u32; 2]) -> Option<bool> {
        match register_images_atlas_with(
            self.atlas.image_side,
            self.atlas.images_has_storage,
            |desc| self.gpu.register_atlas(desc),
        ) {
            Ok(side) => {
                self.atlas.images_registered = true;
                if !self.atlas.resize_to(side) {
                    return Some(false);
                }
                self.presentation.mark_needs_full();
                self.gpu_encoder.images_mut().resize_side(side);
                self.gpu_encoder.set_cull(None);
                self.encode_gpu(eff_scale, vp, None)?;
                self.sync_compute_handle();
                Some(true)
            }
            Err(err) => {
                let _ = self.fail_lazy_atlas_register("IMAGES", &err);
                None
            }
        }
    }
    const fn gpu_target(&self) -> bool {
        self.presentation.has_gpu_target()
    }
    #[must_use]
    pub const fn last_gpu_receipt(&self) -> Option<GpuSubmitReceipt> {
        self.last_gpu_receipt
    }
    #[must_use]
    pub const fn gpu_presenter(&self) -> &GpuPresenter {
        &self.gpu
    }
    #[must_use]
    pub const fn gpu_presenter_mut(&mut self) -> &mut GpuPresenter {
        &mut self.gpu
    }
    #[must_use]
    pub const fn gpu_encoder(&self) -> &GpuSceneEncoder {
        &self.gpu_encoder
    }
    /// The CPU pixmap: populated on CPU-presented and fallback frames. May be empty (`0×0`) while
    /// the GPU renders directly until a CPU fallback or explicit software render allocates it.
    #[must_use]
    pub const fn pixmap(&self) -> &Pixmap {
        &self.pixmap
    }
    #[must_use]
    pub const fn callback_guard(&self) -> &CallbackGuard {
        &self.guard
    }
    pub fn close(self) {}
}

const fn map_button(btn: NativeButton) -> Option<Button> {
    match btn {
        NativeButton::Primary => Some(Button::Primary),
        NativeButton::Secondary => Some(Button::Secondary),
        NativeButton::Middle => Some(Button::Middle),
        NativeButton::Back | NativeButton::Forward => None,
    }
}
const fn map_mods(m: NativeMods) -> Mods {
    Mods {
        shift: m.shift,
        ctrl: m.ctrl,
        alt: m.alt,
        meta: m.meta,
    }
}

/// Maps host-dispatched VST3/CLAP modifiers into [`Mods`].
///
/// Steinberg's VST3 SDK assigns the primary command/shortcut key (`Ctrl` on Windows/Linux, `Cmd`
/// on macOS) to `kCommandKey` (`modifiers.command`). Folding `command` into `ctrl` on non-macOS
/// keeps `Ctrl+V`/`Ctrl+C`/`Ctrl+X`/`Ctrl+Y`/`Ctrl+Insert` and AltGr (`Ctrl+Alt`) identical to
/// native OS key events.
const fn host_key_mods(m: moose_core::HostKeyModifiers) -> Mods {
    if cfg!(target_os = "macos") {
        Mods {
            shift: m.shift,
            ctrl: m.ctrl,
            alt: m.alt,
            meta: m.command,
        }
    } else {
        Mods {
            shift: m.shift,
            ctrl: m.ctrl || m.command,
            alt: m.alt,
            meta: false,
        }
    }
}

/// Returns `true` when `(key, mods)` is a paste chord (`Cmd/Ctrl+V` or CUA `Shift+Insert`)
/// whose OS clipboard payload must be pre-fetched before delivering the key to the UI.
#[inline]
const fn is_paste_shortcut(key: Option<Key>, mods: Mods) -> bool {
    match key {
        Some(Key::Char('v' | 'V')) => mods.command(),
        Some(Key::Insert) => mods.shift && !mods.ctrl && !mods.alt && !mods.meta,
        _ => false,
    }
}

const fn map_host_virtual_key(vk: moose_core::HostVirtualKey) -> Option<Key> {
    use moose_core::HostVirtualKey as V;
    Some(match vk {
        V::Backspace => Key::Backspace,
        V::Tab => Key::Tab,
        V::Return | V::Enter => Key::Enter,
        V::Escape => Key::Escape,
        V::Space => Key::Space,
        V::End => Key::End,
        V::Home => Key::Home,
        V::Left => Key::Left,
        V::Up => Key::Up,
        V::Right => Key::Right,
        V::Down => Key::Down,
        V::PageUp => Key::PageUp,
        V::PageDown => Key::PageDown,
        V::Insert => Key::Insert,
        V::Delete => Key::Delete,
        V::F1 => Key::F(1),
        V::F2 => Key::F(2),
        V::F3 => Key::F(3),
        V::F4 => Key::F(4),
        V::F5 => Key::F(5),
        V::F6 => Key::F(6),
        V::F7 => Key::F(7),
        V::F8 => Key::F(8),
        V::F9 => Key::F(9),
        V::F10 => Key::F(10),
        V::F11 => Key::F(11),
        V::F12 => Key::F(12),
        _ => return None,
    })
}

const fn map_key(key: NativeKey) -> Option<Key> {
    Some(match key {
        NativeKey::Char(c) => Key::Char(c),
        NativeKey::Enter => Key::Enter,
        NativeKey::Escape => Key::Escape,
        NativeKey::Backspace => Key::Backspace,
        NativeKey::Delete => Key::Delete,
        NativeKey::Insert => Key::Insert,
        NativeKey::Tab => Key::Tab,
        NativeKey::Left => Key::Left,
        NativeKey::Right => Key::Right,
        NativeKey::Up => Key::Up,
        NativeKey::Down => Key::Down,
        NativeKey::Home => Key::Home,
        NativeKey::End => Key::End,
        NativeKey::PageUp => Key::PageUp,
        NativeKey::PageDown => Key::PageDown,
        NativeKey::Space => Key::Space,
        NativeKey::F(n) => Key::F(n),
        NativeKey::Unknown(_) => return None,
    })
}

macro_rules! map_same_variants {
    ($val:expr, $src:ident => $dst:ident : $($v:ident),* $(,)?) => {
        match $val {
            $($src::$v => $dst::$v,)*
        }
    };
}

const fn map_physical_key(code: morf_os::PhysicalKey) -> morf::PhysicalKey {
    use morf::PhysicalKey as D;
    use morf_os::PhysicalKey as S;
    map_same_variants!(code, S => D :
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM,
        KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
        Space, Enter, Escape, Backspace, Tab, Insert, Delete,
        Minus, Equal, BracketLeft, BracketRight, Backslash, Semicolon, Quote, Backquote,
        Comma, Period, Slash,
        ArrowLeft, ArrowRight, ArrowUp, ArrowDown, Home, End, PageUp, PageDown,
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
        Numpad0, Numpad1, Numpad2, Numpad3, Numpad4, Numpad5, Numpad6, Numpad7, Numpad8, Numpad9,
        NumpadDecimal, NumpadAdd, NumpadSubtract, NumpadMultiply, NumpadDivide, NumpadEnter
    )
}

fn damage_tiles_from_iter(iter: impl IntoIterator<Item = [u32; 4]>) -> FrameDamage {
    let (mut tiles, mut len) = ([[0u32; 4]; FrameDamage::MAX_TILES], 0usize);
    for (t, r) in tiles.iter_mut().zip(iter) {
        (*t, len) = (r, len + 1);
    }
    if len == 0 {
        FrameDamage::None
    } else {
        FrameDamage::Tiles { rects: tiles, len }
    }
}

/// True iff `key` represents a pure XKB modifier keysym (Shift/Control/Alt/Meta/Super/Hyper,
/// `AltGr` `0xFE03`, or `NumLock` `0xFF7F`) that must never evict keyboard focus when reported in
/// `NativeEvent::KeyPassed`.
const fn is_modifier_native_key(key: NativeKey) -> bool {
    matches!(key, NativeKey::Unknown(0xFFE1..=0xFFEE | 0xFE03 | 0xFF7F))
}

/// Maximum fraction of viewport area allowed for coalesced partial-damage tiles before
/// escalating to [`FrameDamage::Full`].
const DAMAGE_COALESCE_AREA_LIMIT: f32 = 0.55;

#[inline]
fn rect_area(r: Rect) -> f32 {
    r.w.max(0.0) * r.h.max(0.0)
}

#[cfg(test)]
#[inline]
fn rects_overlap(a: Rect, b: Rect) -> bool {
    let ax1 = a.x + a.w.max(0.0);
    let ay1 = a.y + a.h.max(0.0);
    let bx1 = b.x + b.w.max(0.0);
    let by1 = b.y + b.h.max(0.0);
    a.x < bx1 && b.x < ax1 && a.y < by1 && b.y < ay1
}

#[inline]
fn rect_to_px_clamped(r: Rect, vw: u32, vh: u32) -> [u32; 4] {
    let x0 = (r.x.floor().max(0.0) as u32).min(vw);
    let y0 = (r.y.floor().max(0.0) as u32).min(vh);
    let x1 = ((r.x + r.w).ceil().max(0.0) as u32).min(vw);
    let y1 = ((r.y + r.h).ceil().max(0.0) as u32).min(vh);
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

/// Coalesces damage rects down to `<= max_tiles` pairwise-disjoint rects via
/// [`morf::gpu::compositor::TileGrid::extract_damage_rects`]. Returns `None` (triggering
/// [`FrameDamage::Full`]) if `viewport_area <= 0.0` (or non-finite), `max_tiles == 0` with
/// non-empty input, or the final total area exceeds 55% of `viewport_area`.
fn coalesce_damage_tiles(
    rects: &[Rect],
    max_tiles: usize,
    viewport_area: f32,
) -> Option<Vec<Rect>> {
    if !viewport_area.is_finite() || viewport_area <= 0.0 {
        return None;
    }
    if rects.is_empty() {
        return Some(Vec::new());
    }
    if max_tiles == 0 {
        return None;
    }
    let area_limit = viewport_area * DAMAGE_COALESCE_AREA_LIMIT;
    if rects.len() <= max_tiles {
        let total_area: f32 = rects.iter().copied().map(rect_area).sum();
        return (total_area <= area_limit).then(|| rects.to_vec());
    }
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    for &r in rects {
        if !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()) {
            return None;
        }
        if r.w > 0.0 && r.h > 0.0 {
            (min_x, min_y) = (min_x.min(r.x), min_y.min(r.y));
            (max_x, max_y) = (max_x.max(r.x + r.w), max_y.max(r.y + r.h));
        }
    }
    if !min_x.is_finite() {
        return Some(Vec::new());
    }
    let (ox, oy) = (min_x.floor(), min_y.floor());
    let (sw, sh) = (max_x - ox, max_y - oy);
    if !sw.is_finite() || !sh.is_finite() || sw > 65_536.0 || sh > 65_536.0 {
        return None;
    }
    let (gw, gh) = (sw.ceil() as u32, sh.ceil() as u32);
    let mut grid = morf::gpu::compositor::TileGrid::new(gw, gh);
    for &r in rects {
        if r.w > 0.0 && r.h > 0.0 {
            let x0 = (r.x - ox).floor().max(0.0) as u32;
            let y0 = (r.y - oy).floor().max(0.0) as u32;
            let x1 = ((r.x + r.w - ox).ceil().max(0.0) as u32).min(gw);
            let y1 = ((r.y + r.h - oy).ceil().max(0.0) as u32).min(gh);
            if x1 > x0 && y1 > y0 {
                grid.mark_rect([x0, y0, x1 - x0, y1 - y0]);
            }
        }
    }
    let mut spans = Vec::with_capacity(max_tiles);
    if !grid.extract_damage_rects(max_tiles, 1.0, &mut spans) {
        return None;
    }
    let total_area: f32 = spans.iter().map(|p| (p[2] as f32) * (p[3] as f32)).sum();
    if total_area > area_limit {
        return None;
    }
    Some(
        spans
            .into_iter()
            .map(|p| Rect {
                x: ox + p[0] as f32,
                y: oy + p[1] as f32,
                w: p[2] as f32,
                h: p[3] as f32,
            })
            .collect(),
    )
}

/// Applies translucent Metal/D3D11 full-frame promotion AFTER compute-target damage union and
/// size-owed promotion so compute frames that upgrade `FrameDamage::None` to `FrameDamage::Tiles`
/// cannot leave alpha ghosting on translucent surfaces.
const fn promote_translucent_gpu_damage(
    damage: &FrameDamage,
    backdrop: Backdrop,
    backend: GpuActiveBackend,
) -> FrameDamage {
    if !matches!(*damage, FrameDamage::None)
        && matches!(backdrop, Backdrop::Translucent | Backdrop::Frosted)
        && matches!(backend, GpuActiveBackend::Metal | GpuActiveBackend::D3d11)
    {
        FrameDamage::Full
    } else {
        *damage
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ComputeTargetDamage {
    image_id: u64,
    image_size: [u32; 2],
    dirty_rect: Option<[u32; 4]>,
}

/// Unions projected screen-space damage rects for every compute target write into `damage`,
/// merging overlapping tiles into pairwise-disjoint rects so neither translucent double-blending
/// nor stale pixels outside partial UI damage can occur. Escalates to [`FrameDamage::Full`] if
/// any target image has no known screen-space consumer or if the union would exceed
/// [`FrameDamage::MAX_TILES`].
fn union_compute_dirty_damage(
    damage: &FrameDamage,
    targets: impl IntoIterator<Item = ComputeTargetDamage>,
    resolve_rects: impl Fn(ComputeTargetDamage) -> Option<Vec<[u32; 4]>>,
) -> FrameDamage {
    let (mut tiles, mut len) = match *damage {
        FrameDamage::Full => return FrameDamage::Full,
        FrameDamage::None => ([[0u32; 4]; FrameDamage::MAX_TILES], 0usize),
        FrameDamage::Tiles { rects, len } => (rects, len.min(FrameDamage::MAX_TILES)),
    };
    let overlaps = |a: [u32; 4], b: [u32; 4]| {
        let (ax1, ay1) = (a[0].saturating_add(a[2]), a[1].saturating_add(a[3]));
        let (bx1, by1) = (b[0].saturating_add(b[2]), b[1].saturating_add(b[3]));
        a[0] < bx1 && b[0] < ax1 && a[1] < by1 && b[1] < ay1
    };
    let merge = |a: [u32; 4], b: [u32; 4]| {
        let x0 = a[0].min(b[0]);
        let y0 = a[1].min(b[1]);
        let x1 = a[0].saturating_add(a[2]).max(b[0].saturating_add(b[2]));
        let y1 = a[1].saturating_add(a[3]).max(b[1].saturating_add(b[3]));
        [x0, y0, x1 - x0, y1 - y0]
    };
    for target in targets {
        let Some(rects) = resolve_rects(target) else {
            return FrameDamage::Full;
        };
        for mut r in rects {
            if r[2] == 0 || r[3] == 0 {
                continue;
            }
            // Merge with any overlapping existing tile to guarantee disjoint scissors & save slots.
            loop {
                let mut merged_any = false;
                let mut i = 0;
                while i < len {
                    if overlaps(tiles[i], r) {
                        r = merge(tiles[i], r);
                        len -= 1;
                        tiles[i] = tiles[len];
                        merged_any = true;
                    } else {
                        i += 1;
                    }
                }
                if !merged_any {
                    break;
                }
            }
            if len >= FrameDamage::MAX_TILES {
                return FrameDamage::Full;
            }
            tiles[len] = r;
            len += 1;
        }
    }
    if len == 0 {
        FrameDamage::None
    } else {
        FrameDamage::Tiles { rects: tiles, len }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn union_compute_target_damage(
        damage: &FrameDamage,
        target_ids: impl IntoIterator<Item = u64>,
        screen_rect: impl Fn(u64) -> Option<[u32; 4]>,
    ) -> FrameDamage {
        union_compute_dirty_damage(
            damage,
            target_ids.into_iter().map(|image_id| ComputeTargetDamage {
                image_id,
                image_size: [0, 0],
                dirty_rect: None,
            }),
            |target| {
                let r = screen_rect(target.image_id)?;
                if r[2] == 0 || r[3] == 0 {
                    return None;
                }
                Some(vec![r])
            },
        )
    }
    use crate::testing::probe;
    use morf::prelude::{block, col, row, spacer, text};
    use morf::raw::Focus as _;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TestParam {
        Gain,
        Mix,
    }
    impl ParamIndex for TestParam {
        const COUNT: usize = 2;
        fn index(self) -> usize {
            match self {
                Self::Gain => 0,
                Self::Mix => 1,
            }
        }
    }

    struct DemoView {
        bridge: Bridge,
        drive: f32,
    }
    impl View for DemoView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            self.drive = self.bridge.get_param(0);
            let (k, changed) = probe::drag(ui, "drive", &mut self.drive, (52.0, 60.0));
            if changed {
                self.bridge.set_param(0, self.drive);
            }
            row([text("DEMO"), k]).pad(8.0)
        }
        fn changed(&mut self) -> bool {
            self.bridge.take_dirty()
        }
    }

    #[derive(Default)]
    struct HiDpiRightButtonView {
        clicks: usize,
    }
    impl View for HiDpiRightButtonView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if ui.clicked("right_btn") {
                self.clicks += 1;
            }
            col([
                spacer().h(64.0),
                row([
                    spacer().w(220.0),
                    block(200.0, 80.0)
                        .fill(morf::Color::from_rgb8(200, 200, 200))
                        .focusable()
                        .id("right_btn"),
                ]),
            ])
        }
    }

    #[derive(Default)]
    struct TextEditView {
        value: String,
    }
    impl View for TextEditView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            row([probe::text(
                ui,
                "preset_name",
                &mut self.value,
                (200.0, 32.0),
            )])
            .pad(8.0)
        }
    }

    /// A named group with a button and a disabled one, as a kit builds them.
    #[derive(Default)]
    struct NamedView {
        clicks: u32,
    }
    impl View for NamedView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            self.clicks += u32::from(ui.clicked("play"));
            let named =
                |id: &str, role: &str| block(60.0, 30.0).id(id).control(morf::A11y::new(id, role));
            row([named("play", "button"), named("stop", "button").disabled()])
                .id("transport")
                .a11y(morf::A11y::new("Transport", "group"))
        }
    }

    #[test]
    fn a_screen_reader_sees_named_controls_and_its_press_and_focus_reach_them() {
        let mut ed = open_ed(400, 200, 2.0, NamedView::default());
        assert!(ed.driver.ui().access_nodes().is_empty(), "off until asked");
        ed.driver.ui_mut().set_accessibility(true);
        ed.driver.mark_dirty();
        ed.tick(1.0 / 60.0).expect("tick");

        let nodes = ed.driver.ui().access_nodes();
        let index = |name: &str| nodes.iter().position(|n| n.a11y.name == name).expect(name);
        let (group, play, stop) = (index("Transport"), index("play"), index("stop"));
        assert_eq!(nodes[play].parent, Some(group));
        assert!(nodes[stop].disabled && !nodes[play].disabled);
        let (id, r) = (access_id(nodes[play].id), nodes[play].rect);

        ed.handle_event(NativeEvent::FocusControl(id))
            .expect("focus");
        ed.tick(1.0 / 60.0).expect("tick");
        assert!(ed.driver.ui().focused("play"));

        let s = ed.eff_scale;
        click(&mut ed, (r.x + r.w * 0.5) * s, (r.y + r.h * 0.5) * s);
        ed.tick(1.0 / 60.0).expect("tick");
        ed.tick(1.0 / 60.0).expect("tick");
        assert_eq!(ed.driver.view().clicks, 1);
    }

    struct PanickingView;
    impl View for PanickingView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            panic!("simulated plugin ui panic");
        }
    }

    struct MinSizedView;
    impl View for MinSizedView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            row([text("MIN")]).min_w(200.0).min_h(120.0)
        }
    }

    fn max_rgb_diff(a: [u8; 4], b: [u8; 4]) -> u8 {
        a[0].abs_diff(b[0])
            .max(a[1].abs_diff(b[1]))
            .max(a[2].abs_diff(b[2]))
    }
    fn open_ed<V: View>(w: u32, h: u32, scale: f64, view: V) -> MorfEditor<V> {
        let mut ed =
            MorfEditor::open(ParentWindow::Headless, w, h, scale, "T", view).expect("open");
        assert!(ed.tick(1.0 / 60.0).expect("init"));
        ed
    }
    fn click<V: View>(ed: &mut MorfEditor<V>, x: f32, y: f32) -> bool {
        let m = NativeMods::default();
        ed.handle_event(NativeEvent::PointerDown(NativeButton::Primary, x, y, m))
            .expect("down");
        ed.handle_event(NativeEvent::PointerUp(NativeButton::Primary, x, y, m))
            .expect("up");
        ed.tick(1.0 / 60.0).expect("click tick")
    }
    fn key_down<V: View>(ed: &mut MorfEditor<V>, key: NativeKey, text: &str, mods: NativeMods) {
        ed.handle_event(NativeEvent::KeyDown {
            key,
            code: None,
            text: text.into(),
            mods,
            repeat: false,
        })
        .expect("key");
    }

    #[test]
    fn hidpi_2x_editor_renders_full_880x312_pixmap_and_clicks_align() {
        let mut ed = open_ed(440, 156, 2.0, HiDpiRightButtonView::default());
        assert_eq!((ed.pixmap.width(), ed.pixmap.height()), (880, 312));
        let bg = ed.pixmap.pixel(0, 0);
        let non_bg_far: usize = (201..312)
            .flat_map(|y| (501..880).map(move |x| (x, y)))
            .filter(|&(x, y)| max_rgb_diff(ed.pixmap.pixel(x, y), bg) > 8)
            .count();
        assert!(
            non_bg_far > 100,
            "expected rendered pixels past x > 500, y > 200 (got {non_bg_far})"
        );
        let m = NativeMods::default();
        ed.handle_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            600.0,
            220.0,
            m,
        ))
        .expect("down");
        assert!(ed.tick(1.0 / 60.0).expect("down tick"));
        ed.handle_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            600.0,
            220.0,
            m,
        ))
        .expect("up");
        assert!(ed.tick(1.0 / 60.0).expect("up tick"));
        assert_eq!(
            ed.driver().view().clicks,
            1,
            "physical (600, 220) at 2x must click right-side button"
        );
        ed.handle_event(NativeEvent::ScaleChanged(1.5))
            .expect("scale change");
        assert!(ed.tick(1.0 / 60.0).expect("scale tick"));
        assert_eq!((ed.pixmap.width(), ed.pixmap.height()), (660, 234));
        assert!(ed.min_size().w >= 0.0 && ed.min_size().h >= 0.0);
        ed.close();
    }

    #[test]
    fn keyboard_typing_clipboard_paste_and_copy_roundtrip() {
        let mut ed = open_ed(320, 96, 1.0, TextEditView::default());
        let r = ed
            .driver()
            .ui()
            .rect("preset_name")
            .expect("text_input rect");
        let no_mods = NativeMods::default();
        assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5));
        for ch in ['H', 'i', ' '] {
            let key = if ch == ' ' {
                NativeKey::Space
            } else {
                NativeKey::Char(ch)
            };
            key_down(&mut ed, key, &ch.to_string(), no_mods);
            ed.handle_event(NativeEvent::KeyUp {
                key,
                code: None,
                mods: no_mods,
            })
            .expect("key up");
        }
        assert!(ed.tick(1.0 / 60.0).expect("type tick") && ed.driver().view().value == "Hi ");
        ed.window_mut().clipboard_set("MORF");
        let cmd = NativeMods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..NativeMods::default()
        };
        key_down(&mut ed, NativeKey::Char('v'), "v", cmd);
        assert!(ed.tick(1.0 / 60.0).expect("paste tick") && ed.driver().view().value == "Hi MORF");
        ed.window_mut().clipboard_set("");
        key_down(&mut ed, NativeKey::Char('a'), "a", cmd);
        key_down(&mut ed, NativeKey::Char('c'), "c", cmd);
        assert!(
            ed.tick(1.0 / 60.0).expect("copy tick")
                && ed.window().clipboard_get().as_deref() == Some("Hi MORF")
        );
        ed.handle_event(NativeEvent::PointerLeave).expect("leave");
        assert!(ed.input.pos.is_none());
        ed.handle_event(NativeEvent::FocusChanged(false))
            .expect("blur");
        assert!(ed.input.buttons.is_empty());
        ed.close();
    }

    #[test]
    fn typed_bridge_edit_brackets_host_sync_and_cancel_active() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TypedBridge<TestParam>>();
        let (bridge, mut edits) = (TypedBridge::<TestParam>::new(2), Vec::new());
        let ui = bridge.clone();
        ui.end_edit(TestParam::Gain);
        ui.begin_edit(TestParam::Gain);
        ui.begin_edit(TestParam::Gain);
        for v in [f32::NAN, -0.0, 0.75, 0.75] {
            ui.set_param(TestParam::Gain, v);
        }
        ui.end_edit(TestParam::Gain);
        ui.end_edit(TestParam::Gain);
        assert!(
            (bridge.get_param(TestParam::Gain) - 0.75).abs() < 1e-6
                && bridge.take_dirty()
                && !bridge.take_dirty()
        );
        assert!(bridge.try_drain_edits(&mut edits));
        assert_eq!(
            edits,
            vec![
                ParamEdit::Begin(TestParam::Gain),
                ParamEdit::Set(TestParam::Gain, 0.75),
                ParamEdit::End(TestParam::Gain)
            ]
        );
        edits.clear();
        {
            let _guard = bridge.lock_edits();
            assert!(!bridge.try_drain_edits(&mut edits));
        }
        bridge.set_from_host(TestParam::Mix, 0.5);
        assert!((ui.get_param(TestParam::Mix) - 0.5).abs() < 1e-6 && ui.take_dirty());
        bridge.drain_edits(&mut edits);
        assert!(
            edits.is_empty(),
            "set_from_host must not echo edits back to host"
        );
        bridge.push_meter(1, 0.42);
        assert!((ui.read_meter(1) - 0.42).abs() < 1e-6);
        ui.begin_edit(TestParam::Mix);
        bridge.drain_edits(&mut edits);
        assert_eq!(edits, vec![ParamEdit::Begin(TestParam::Mix)]);
        edits.clear();
        ui.cancel_active_edits();
        bridge.drain_edits(&mut edits);
        assert_eq!(edits, vec![ParamEdit::End(TestParam::Mix)]);
        edits.clear();
        ui.cancel_active_edits();
        bridge.drain_edits(&mut edits);
        assert!(edits.is_empty());

        // L4A-08 bounded RT drain: pops at most existing spare capacity from the VecDeque in O(k)
        // with zero reallocation, leaves overflow queued, and reports false under contention.
        ui.begin_edit(TestParam::Gain);
        ui.set_param(TestParam::Gain, 0.25);
        ui.end_edit(TestParam::Gain);
        let mut bounded = Vec::with_capacity(2);
        let initial_cap = bounded.capacity();
        assert!(bridge.try_drain_edits_bounded(&mut bounded));
        assert_eq!(bounded.capacity(), initial_cap);
        assert_eq!(
            bounded,
            vec![
                ParamEdit::Begin(TestParam::Gain),
                ParamEdit::Set(TestParam::Gain, 0.25),
            ]
        );
        bounded.clear();
        assert!(bridge.try_drain_edits_bounded(&mut bounded));
        assert_eq!(bounded.capacity(), initial_cap);
        assert_eq!(bounded, vec![ParamEdit::End(TestParam::Gain)]);

        {
            let _held = bridge.lock_edits();
            assert!(!bridge.try_drain_edits_bounded(&mut bounded));
        }
    }

    #[test]
    fn editor_drag_wheel_scale_and_expose_behavior() {
        let audio = Bridge::new(1, 1);
        audio.set_param(0, f32::NAN);
        audio.set_param(0, -0.0);
        assert_eq!(audio.get_param(0).to_bits(), 0.0f32.to_bits());
        let mut ed = open_ed(
            200,
            100,
            2.0,
            DemoView {
                bridge: audio.clone(),
                drive: 0.0,
            },
        );
        assert_eq!(
            ed.window().headless_pixels().expect("pixels").len(),
            400 * 200 * 4
        );
        let r = ed.driver().ui().rect("drive").expect("knob");
        let (cx, cy, m) = (
            (r.x + r.w * 0.5) * 2.0,
            (r.y + r.h * 0.5) * 2.0,
            NativeMods::default(),
        );
        for ev in [
            NativeEvent::PointerDown(NativeButton::Primary, cx, cy, m),
            NativeEvent::PointerMove(cx, cy - 96.0, m),
            NativeEvent::PointerUp(NativeButton::Primary, cx, cy - 96.0, m),
        ] {
            ed.handle_event(ev).expect("event");
            assert!(ed.tick(0.016).expect("tick"));
        }
        assert!(
            ed.driver().view().drive > 0.1
                && audio.get_param(0) > 0.1
                && ed.input.buttons.is_empty()
        );
        let frame_edits = ed.drain_frame_edits();
        assert!(
            frame_edits
                .iter()
                .any(|(id, e)| id == "drive" && *e == Edit::Begin)
                && frame_edits
                    .iter()
                    .any(|(id, e)| id == "drive" && *e == Edit::End)
        );
        ed.handle_event(NativeEvent::Wheel(0.0, 1.0, m))
            .expect("wheel");
        assert!(ed.input.buttons.is_empty() && ed.tick(0.016).expect("wheel tick"));
        assert!(
            ed.handle_event(NativeEvent::Expose).expect("expose")
                && ed.window().headless_pixels() == Some(ed.pixmap.data())
        );
        ed.handle_event(NativeEvent::CloseRequested)
            .expect("close req");
        assert!(ed.close_requested());
        ed.close();
    }

    #[test]
    fn l4a04_undrained_frame_edits_stays_strictly_bounded_at_cap() {
        let mut buf = VecDeque::new();
        let total = MAX_FRAME_EDITS + 250;
        for i in 0..total {
            let id = morf::Id::from(format!("drive-{i}").as_str());
            let edit = if i % 2 == 0 { Edit::Begin } else { Edit::End };
            push_bounded_frame_edits(&mut buf, &[(id, edit)]);
        }
        assert_eq!(
            buf.len(),
            MAX_FRAME_EDITS,
            "undrained frame_edits must remain strictly bounded at MAX_FRAME_EDITS"
        );
        assert_eq!(
            buf.front(),
            Some(&(morf::Id::from("drive-250"), Edit::Begin)),
            "oldest edits beyond cap must be evicted FIFO"
        );
        let last_edit = if (total - 1) % 2 == 0 {
            Edit::Begin
        } else {
            Edit::End
        };
        assert_eq!(
            buf.back(),
            Some(&(
                morf::Id::from(format!("drive-{}", total - 1).as_str()),
                last_edit
            )),
            "newest edits must be preserved"
        );

        // A single oversized batch also caps cleanly to the trailing MAX_FRAME_EDITS items.
        let oversized: Vec<(morf::Id, Edit)> = (0..(MAX_FRAME_EDITS + 17))
            .map(|i| {
                let id = morf::Id::from(format!("mix-{i}").as_str());
                let edit = if i % 2 == 0 { Edit::Begin } else { Edit::End };
                (id, edit)
            })
            .collect();
        push_bounded_frame_edits(&mut buf, &oversized);
        assert_eq!(buf.len(), MAX_FRAME_EDITS);
        assert_eq!(buf.front(), Some(&(morf::Id::from("mix-17"), Edit::End)));
        assert_eq!(
            buf.back(),
            Some(&(
                morf::Id::from(format!("mix-{}", MAX_FRAME_EDITS + 16).as_str()),
                Edit::Begin
            ))
        );
    }

    #[test]
    fn focus_changed_true_hands_back_focus_on_non_text_click_and_unhandled_space() {
        let mut ed = open_ed(320, 120, 1.0, TextEditView::default());
        assert!(!ed.keyboard_focused);
        ed.handle_event(NativeEvent::FocusChanged(true))
            .expect("focus gain");
        assert!(ed.keyboard_focused);
        let _ = click(&mut ed, 300.0, 100.0);
        assert!(
            !ed.keyboard_focused,
            "clicking non-text widget must hand keyboard focus back"
        );
        ed.handle_event(NativeEvent::FocusChanged(true))
            .expect("focus gain 2");
        assert!(ed.keyboard_focused);
        key_down(&mut ed, NativeKey::Space, " ", NativeMods::default());
        assert!(
            !ed.keyboard_focused,
            "unhandled Spacebar must hand keyboard focus back"
        );
        let r = ed
            .driver()
            .ui()
            .rect("preset_name")
            .expect("text_input rect");
        assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5) && ed.keyboard_focused);
        assert!(click(&mut ed, 300.0, 100.0) && !ed.keyboard_focused);
        ed.close();
    }

    #[test]
    fn callback_guard_catches_panicking_view_and_exposes_gpu_backend_and_refresh_hz() {
        let mut ed = MorfEditor::open(ParentWindow::Headless, 160, 96, 1.0, "Guard", PanickingView)
            .expect("open");
        assert_eq!(ed.gpu_backend(), ed.gpu.capabilities().backend);
        assert!(matches!(
            ed.gpu_backend(),
            GpuActiveBackend::ParallelCpu
                | GpuActiveBackend::Vulkan
                | GpuActiveBackend::Metal
                | GpuActiveBackend::D3d11
        ));
        assert!((ed.window().refresh_hz() - 60.0).abs() < f64::EPSILON);
        assert!(
            !ed.tick(1.0 / 60.0)
                .expect("panicking tick must not crash host")
                && ed.callback_guard().panic_count == 1
        );
        assert!(
            ed.callback_guard()
                .last_panic
                .as_ref()
                .is_some_and(|p| p.message.contains("simulated plugin ui panic"))
        );
        ed.handle_event(NativeEvent::CloseRequested)
            .expect("close req");
        ed.run(&AtomicBool::new(false))
            .expect("run returns once close is requested");
        ed.close();
    }

    #[test]
    fn below_min_size_resize_crops_pixmap_without_shrinking_layout() {
        let mut ed = open_ed(320, 160, 1.0, MinSizedView);
        let (min_w, min_h) = ed.min_size_u32();
        assert!(min_w >= 200 && min_h >= 120);
        ed.handle_event(NativeEvent::Resize(60, 20))
            .expect("below-min resize");
        // Immediately after NativeEvent::Resize, logical and physical remain 1:1 synced (no silent logical-only inflation).
        assert_eq!(
            ((ed.width, ed.height), (ed.phys_width, ed.phys_height)),
            ((60, 20), (60, 20))
        );
        // On tick, grow-to-minimum resizes logical, physical, window, and pixmap atomically in lockstep.
        assert!(ed.tick(1.0 / 60.0).expect("tick after resize"));
        assert_eq!(
            (
                (ed.width, ed.height),
                (ed.pixmap.width(), ed.pixmap.height())
            ),
            ((min_w, min_h), (min_w, min_h))
        );
        assert_eq!(
            ed.window().headless_pixels().expect("pixels").len(),
            (min_w * min_h * 4) as usize
        );
        ed.close();
    }

    #[test]
    fn escape_and_release_focus_to_parent_hand_back_keyboard_focus() {
        let mut ed = open_ed(320, 120, 1.0, TextEditView::default());
        ed.handle_event(NativeEvent::FocusChanged(true))
            .expect("focus");
        assert!(ed.keyboard_focused);
        key_down(&mut ed, NativeKey::Escape, "", NativeMods::default());
        assert!(
            !ed.keyboard_focused,
            "Esc must hand keyboard focus back to parent"
        );
        ed.handle_event(NativeEvent::FocusChanged(true))
            .expect("focus 2");
        assert!(ed.keyboard_focused);
        ed.release_focus_to_parent();
        assert!(!ed.keyboard_focused);
        ed.close();
    }

    #[test]
    fn focus_release_defers_during_drag_and_ignores_self_blur() {
        let mut ed = open_ed(320, 120, 1.0, TextEditView::default());
        let (r, m) = (
            ed.driver().ui().rect("preset_name").expect("rect"),
            NativeMods::default(),
        );
        assert!(click(&mut ed, r.x + 8.0, r.y + 8.0) && ed.keyboard_focused);
        ed.handle_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            300.0,
            100.0,
            m,
        ))
        .expect("outside down");
        let _ = ed.tick(1.0 / 60.0).expect("drag tick");
        assert!(
            ed.keyboard_focused && !ed.input.buttons.is_empty(),
            "must defer focus release while pointer button is down"
        );
        ed.handle_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            300.0,
            100.0,
            m,
        ))
        .expect("outside up");
        let _ = ed.tick(1.0 / 60.0).expect("release tick");
        assert!(!ed.keyboard_focused && ed.self_releasing_focus);
        ed.handle_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            300.0,
            100.0,
            m,
        ))
        .expect("redown");
        ed.handle_event(NativeEvent::FocusChanged(false))
            .expect("self blur");
        assert!(
            !ed.input.buttons.is_empty(),
            "self-triggered FocusChanged(false) must not clear buttons"
        );
        ed.handle_event(NativeEvent::FocusChanged(false))
            .expect("ext blur");
        assert!(
            !ed.keyboard_focused && !ed.input.buttons.is_empty(),
            "external FocusChanged(false) mid-press drops keyboard focus but keeps the press"
        );
        ed.handle_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            300.0,
            100.0,
            m,
        ))
        .expect("up");
        ed.handle_event(NativeEvent::FocusChanged(false))
            .expect("idle blur");
        assert!(
            ed.input.buttons.is_empty(),
            "external FocusChanged(false) with no button held clears input"
        );
        ed.close();
    }

    /// Diego (Zorin/X11, VST3): the WM takes focus back between press and release; clicks must land.
    #[test]
    fn a_window_manager_taking_focus_back_mid_press_does_not_cancel_the_click() {
        let mut ed = open_ed(440, 156, 1.0, HiDpiRightButtonView::default());
        let r = ed.driver().ui().rect("right_btn").expect("rect");
        let (x, y, m) = (r.x + r.w / 2.0, r.y + r.h / 2.0, NativeMods::default());
        for n in 1..=2 {
            ed.handle_event(NativeEvent::PointerDown(NativeButton::Primary, x, y, m))
                .expect("down");
            ed.handle_event(NativeEvent::FocusChanged(true))
                .expect("focus in");
            let _ = ed.tick(1.0 / 60.0).expect("down tick");
            ed.handle_event(NativeEvent::FocusChanged(false))
                .expect("wm takes focus back");
            ed.handle_event(NativeEvent::PointerUp(NativeButton::Primary, x, y, m))
                .expect("up");
            let _ = ed.tick(1.0 / 60.0).expect("up tick");
            assert_eq!(ed.driver().view().clicks, n, "click {n} must land");
        }
        ed.close();
    }

    #[test]
    fn resize_and_scale_changed_update_min_size_clamp_scale_and_keep_window_pixmap_in_sync() {
        let mut ed = open_ed(320, 160, 1.0, MinSizedView);
        let (min_w, min_h) = ed.min_size_u32();
        ed.resize(60, 20, 2.0);
        assert_eq!(
            ed.window().min_size(),
            Some((physical_dim(min_w, 2.0), physical_dim(min_h, 2.0)))
        );
        assert_eq!(
            (
                ed.window().size(),
                (ed.pixmap.width(), ed.pixmap.height()),
                (ed.width, ed.height)
            ),
            ((120, 40), (120, 40), (60, 20))
        );
        for (req, expected) in [(20.0, 8.0), (0.05, 0.25)] {
            ed.handle_event(NativeEvent::ScaleChanged(req))
                .expect("scale");
            assert!(
                (ed.scale - expected).abs() < f64::EPSILON
                    && ed.window().min_size()
                        == Some((physical_dim(min_w, expected), physical_dim(min_h, expected)))
                    && ed.window().size() == (ed.pixmap.width(), ed.pixmap.height())
            );
        }
        ed.close();
    }

    #[test]
    fn bounded_min_size_is_zoom_aware_and_host_scale_override_blocks_os_dpi_clobber() {
        let mut ed = open_ed(400, 300, 1.0, MinSizedView);
        ed.set_user_scale_override(Some(1.5));
        assert!(ed.tick(1.0 / 60.0).expect("tick with 1.5x user scale"));
        // MinSizedView has 200x120 layout floor -> at 1.5x zoom, bounded_min_size is 300x180.
        let (bmw, bmh) = ed.bounded_min_size();
        assert!(
            bmw >= 300 && bmh >= 180,
            "expected >= (300, 180), got ({bmw}, {bmh})"
        );

        // Explicit host_scale_override = Some(1.0) must not be clobbered by OS ScaleChanged(2.0).
        ed.set_host_scale_override(Some(1.0));
        assert_eq!(ed.host_scale_override(), Some(1.0));
        ed.handle_event(NativeEvent::ScaleChanged(2.0))
            .expect("os dpi change");
        assert!((ed.scale() - 1.0).abs() < f64::EPSILON);
        assert!((ed.viewport().os_dpi - 2.0).abs() < f64::EPSILON);
        assert_eq!(ed.viewport().host_override, Some(1.0));
        ed.close();
    }

    #[test]
    fn union_compute_target_damage_always_includes_image_even_with_partial_playhead_tiles() {
        // Non-empty partial damage (playhead inside spectrogram + disjoint scrollbar below).
        let playhead = [240, 0, 16, 160];
        let scrollbar = [0, 180, 320, 12];
        let spec_rect = [0, 0, 320, 160];
        let base = FrameDamage::from_tiles(&[playhead, scrollbar]).expect("base tiles");
        let combined =
            union_compute_target_damage(&base, [42u64], |id| (id == 42).then_some(spec_rect));
        let FrameDamage::Tiles { rects, len } = combined else {
            panic!("expected FrameDamage::Tiles, got {combined:?}");
        };
        assert_eq!(
            len, 2,
            "playhead tile must merge into spec_rect while keeping disjoint scrollbar"
        );
        assert!(rects[..len].contains(&spec_rect));
        assert!(rects[..len].contains(&scrollbar));

        // Unknown compute target escalates safely to FrameDamage::Full.
        assert_eq!(
            union_compute_target_damage(&base, [99u64], |_| None),
            FrameDamage::Full
        );

        // Overflowing MAX_TILES with disjoint tiles escalates cleanly to FrameDamage::Full.
        let full_tiles: Vec<[u32; 4]> = (0..FrameDamage::MAX_TILES as u32)
            .map(|i| [i * 20, 200, 10, 10])
            .collect();
        let maxed = FrameDamage::from_tiles(&full_tiles).expect("maxed tiles");
        assert_eq!(
            union_compute_target_damage(&maxed, [42u64], |_| Some(spec_rect)),
            FrameDamage::Full
        );
    }

    #[test]
    fn cpu_fallback_breaks_encode_storm_and_resumes_gpu_when_cause_clears() {
        struct FallbackStormView {
            bridge: Bridge,
            unfit: morf::Image,
        }
        impl View for FallbackStormView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let tick = self.bridge.get_param(0);
                let bad = self.bridge.get_param(1) > 0.5;
                let meter = block(16.0 + tick * 40.0, 12.0).fill(Color::oklch(0.65, 0.14, 150.0));
                if bad {
                    // An oversized nine-slice image cannot tile and triggers Fallback::Images in 1 pass.
                    let img = morf::prelude::image(self.unfit.clone())
                        .nine_slice([4.0; 4])
                        .size(80.0, 24.0);
                    col([meter, img]).pad(4.0)
                } else {
                    col([
                        meter,
                        block(80.0, 24.0).fill(Color::oklch(0.35, 0.04, 240.0)),
                    ])
                    .pad(4.0)
                }
            }
            fn changed(&mut self) -> bool {
                self.bridge.take_dirty()
            }
        }
        let bridge = Bridge::new(2, 0);
        bridge.set_param(1, 1.0);
        let side = crate::images::IMAGE_TEXTURE_SIDE + 32;
        let unfit = morf::Image::from_rgba(side, 16, vec![200u8; (side as usize) * 16 * 4])
            .expect("unfit image");
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            200,
            96,
            1.0,
            "FallbackBreaker",
            FallbackStormView {
                bridge: bridge.clone(),
                unfit,
            },
        )
        .expect("open");
        ed.allow_cpu_fallback = true;
        ed.set_present_config(Some(PresentConfig::default()));

        // Frame 0 hits Fallback::Images once and enters CpuFallback.
        assert!(ed.tick(1.0 / 60.0).expect("frame 0"));
        assert_eq!(ed.gpu_encoder().encode_passes(), 1);
        assert_eq!(ed.fallback_counts().encode[Fallback::Images.index()], 1);

        // Next 10 animated frames mutate the meter while the unfit image stays in the scene:
        // GpuState must skip GPU encode completely (0 retries, 0 fallback count bumps).
        for k in 1..=10 {
            bridge.set_param(0, k as f32 / 10.0);
            assert!(ed.tick(1.0 / 60.0).expect("animated fallback tick"));
        }
        assert_eq!(
            ed.gpu_encoder().encode_passes(),
            1,
            "animated frames during persistent fallback must not re-run GPU encode"
        );
        assert_eq!(
            ed.fallback_counts().encode[Fallback::Images.index()],
            1,
            "fallback count must not storm across animated frames"
        );

        // Removing the offending image changes the fallback fingerprint -> GPU encode resumes immediately on the next tick.
        bridge.set_param(1, 0.0);
        assert!(ed.tick(1.0 / 60.0).expect("recovery tick"));
        assert_eq!(
            ed.gpu_encoder().encode_passes(),
            2,
            "clearing the fallback cause must immediately resume GPU encoding"
        );
        assert!(
            ed.gpu_encoder().is_complete(),
            "recovered frame must encode completely for GPU"
        );
        ed.close();
    }

    #[test]
    fn gpu_fallback_never_latches_blank_and_recovers_with_bounded_backoff() {
        struct SimpleView {
            bridge: Bridge,
        }
        impl View for SimpleView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let v = self.bridge.get_param(0);
                block(40.0 + v * 40.0, 24.0).fill(Color::oklch(0.62, 0.12, 200.0))
            }
            fn changed(&mut self) -> bool {
                self.bridge.take_dirty()
            }
        }
        let bridge = Bridge::new(1, 0);
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            160,
            80,
            1.0,
            "BlankTrapRegression",
            SimpleView {
                bridge: bridge.clone(),
            },
        )
        .expect("open");
        ed.allow_cpu_fallback = true;
        ed.presentation.surface = GpuSurfaceState::Attached;
        assert!(
            !ed.has_live_wayland_gpu_surface(),
            "headless / Windows / macOS / X11 surfaces must never trigger the Wayland wl_shm guard"
        );
        ed.enter_cpu_fallback(FallbackCause::SubmitFailed, 0, "simulated submit failure");
        assert!(
            matches!(ed.presentation.gpu_state, GpuState::CpuFallback { .. }),
            "entering CpuFallback must keep CpuFallback retry backoff active"
        );

        // Verify bounded exponential backoff schedule: 30 -> 60 -> 120 -> 240 -> 240.
        // With `retry_in = N`, `should_try_gpu()` skips `N` frames (`retry_in: N -> 0`) and retries on frame `N + 1`.
        for expected_interval in [30u32, 60, 120, 240, 240] {
            for _ in 0..expected_interval {
                assert!(
                    !ed.should_try_gpu(),
                    "must not retry before backoff interval {expected_interval}"
                );
            }
            assert!(
                ed.should_try_gpu(),
                "must retry after backoff interval {expected_interval}"
            );
            // Simulate retry still failing -> doubles interval up to cap 240.
            ed.enter_cpu_fallback(FallbackCause::SubmitFailed, 0, "still failing");
        }

        // Fatal detach clears gpu_surface_attached and allows clean CPU presentation.
        ed.detach_gpu_surface("simulated fatal device loss");
        assert!(
            !ed.gpu_surface_attached(),
            "fatal detach must clear gpu_surface_attached"
        );
        bridge.set_param(0, 0.5);
        assert!(ed.tick(1.0 / 60.0).expect("cpu fallback tick after detach"));
        assert!(
            ed.pixmap().data().iter().any(|&b| b != 0),
            "CPU fallback frame must present non-blank pixels after GPU surface detach"
        );
        ed.close();
    }

    #[test]
    fn force_cpu_skips_hardware_probe_and_renders_via_cpu() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        let mut sentinel = CrashSentinel::new(MemSentinelStore::new());
        let probe_calls = AtomicUsize::new(0);
        let (gpu, forced_cpu, status) = init_gpu_with_sentinel(&mut sentinel, true, || {
            probe_calls.fetch_add(1, AtomicOrdering::SeqCst);
            GpuPresenter::probe()
        });
        assert_eq!(
            probe_calls.load(AtomicOrdering::SeqCst),
            0,
            "MORF_FORCE_CPU=1 must skip hardware GPU probe"
        );
        assert!(forced_cpu, "force_cpu must report forced_cpu=true");
        assert_eq!(status, GpuInitStatus::UserForcedCpu);
        assert_eq!(gpu.capabilities().backend, GpuActiveBackend::ParallelCpu);

        // Verify env parser accepts truthy values and rejects falsy/empty values.
        use std::ffi::OsStr;
        assert!(diagnostics::parse_truthy_env(Some(OsStr::new("1"))));
        assert!(diagnostics::parse_truthy_env(Some(OsStr::new("true"))));
        assert!(diagnostics::parse_truthy_env(Some(OsStr::new("YES"))));
        assert!(!diagnostics::parse_truthy_env(Some(OsStr::new("0"))));
        assert!(!diagnostics::parse_truthy_env(Some(OsStr::new("false"))));
        assert!(!diagnostics::parse_truthy_env(None));
    }

    #[test]
    fn crash_sentinel_trips_on_probe_panic_and_persists_across_restarts() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        let dir = std::env::temp_dir().join(format!("morf-sentinel-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // First startup: hardware probe panics -> CrashSentinel catches it, leaves tripped marker
        // on disk, and falls back cleanly to ParallelCpu.
        let mut first_sentinel = CrashSentinel::new(FileSentinelStore::new(&dir));
        let (gpu1, forced1, status1) = init_gpu_with_sentinel(&mut first_sentinel, false, || {
            panic!("simulated driver crash during GPU probe");
        });
        assert!(forced1, "panicked probe must fall back to forced CPU mode");
        assert_eq!(status1, GpuInitStatus::InitFailed);
        assert_eq!(gpu1.capabilities().backend, GpuActiveBackend::ParallelCpu);

        // Second startup in the same sentinel directory: tripped marker must short-circuit BEFORE
        // calling the hardware probe closure at all!
        let mut second_sentinel = CrashSentinel::new(FileSentinelStore::new(&dir));
        let second_probe_calls = AtomicUsize::new(0);
        let (gpu2, forced2, status2) = init_gpu_with_sentinel(&mut second_sentinel, false, || {
            second_probe_calls.fetch_add(1, AtomicOrdering::SeqCst);
            GpuPresenter::probe()
        });
        assert_eq!(
            second_probe_calls.load(AtomicOrdering::SeqCst),
            0,
            "tripped CrashSentinel must skip probe on restart"
        );
        assert!(forced2);
        assert_eq!(status2, GpuInitStatus::InitFailed);
        assert_eq!(gpu2.capabilities().backend, GpuActiveBackend::ParallelCpu);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn register_atlas_propagates_invalid_dimensions_error() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(32.0, 32.0)
            }
        }
        let mut ed = MorfEditor::open(ParentWindow::Headless, 128, 64, 1.0, "AtlasErr", EmptyView)
            .expect("open");
        let bad_desc = AtlasTextureDesc::storage_rgba8(AtlasTextureId(99), 0, 0);
        let err = ed
            .register_atlas(bad_desc)
            .expect_err("zero-dimension atlas must fail explicitly");
        assert_eq!(
            err,
            FfiError::InvalidDimensions {
                width: 0,
                height: 0
            }
        );
        ed.close();
    }

    #[test]
    fn present_expose_during_cpu_fallback_guards_wayland_only_and_presents_elsewhere() {
        // Guard matrix: strictly live Wayland + hardware backend.
        let wl = Some(RawSurfaceHandle::Wayland {
            display: 1,
            surface: 2,
        });
        let x11 = Some(RawSurfaceHandle::Xlib {
            display: 1,
            window: 2,
        });
        let win32 = Some(RawSurfaceHandle::Win32 {
            hinstance: 1,
            hwnd: 2,
        });
        let metal = Some(RawSurfaceHandle::Metal { ns_view: 1 });
        assert!(should_skip_cpu_present_for_wayland(
            true,
            GpuActiveBackend::Vulkan,
            wl
        ));
        assert!(!should_skip_cpu_present_for_wayland(
            false,
            GpuActiveBackend::Vulkan,
            wl
        ));
        assert!(!should_skip_cpu_present_for_wayland(
            true,
            GpuActiveBackend::ParallelCpu,
            wl
        ));
        assert!(!should_skip_cpu_present_for_wayland(
            true,
            GpuActiveBackend::Vulkan,
            x11
        ));
        assert!(!should_skip_cpu_present_for_wayland(
            true,
            GpuActiveBackend::D3d11,
            win32
        ));
        assert!(!should_skip_cpu_present_for_wayland(
            true,
            GpuActiveBackend::Metal,
            metal
        ));
        assert!(!should_skip_cpu_present_for_wayland(
            true,
            GpuActiveBackend::Vulkan,
            None
        ));

        // On a non-Wayland surface in CpuFallback, Expose must NOT latch gpu_force_full and MUST
        // present non-blank CPU pixels.
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(80.0, 40.0).fill(Color::oklch(0.65, 0.14, 210.0))
            }
        }
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            120,
            60,
            1.0,
            "ExposeFallback",
            SolidView,
        )
        .expect("open");
        ed.allow_cpu_fallback = true;
        ed.set_present_config(Some(PresentConfig::default()));
        // Initial GPU-backed tick runs `prepare_scaled` (marking CPU pixels stale while leaving pixmap 1x1).
        assert!(ed.tick(1.0 / 60.0).expect("initial tick"));
        ed.enter_cpu_fallback(FallbackCause::SubmitFailed, 0, "transient submit error");
        assert!(matches!(
            ed.presentation.gpu_state,
            GpuState::CpuFallback { .. }
        ));
        ed.present_expose()
            .expect("present_expose during CpuFallback must succeed");
        assert!(
            matches!(ed.presentation.gpu_state, GpuState::CpuFallback { .. }),
            "present_expose during CpuFallback must not clobber CpuFallback state"
        );
        assert_eq!(
            ed.window().headless_pixels(),
            Some(ed.pixmap.data()),
            "present_expose during CpuFallback on non-Wayland must blit the CPU pixmap"
        );
        assert!(
            ed.pixmap().data().iter().any(|&b| b != 0),
            "present_expose during CpuFallback on non-Wayland must render non-blank CPU pixels"
        );
        ed.close();
    }

    #[test]
    fn present_retry_distinguishes_busy_queue_from_occluded_backoff() {
        use morf_hal_native::PresentOutcome;
        assert_eq!(
            classify_present_retry(false, PresentOutcome::Hidden),
            PresentRetryKind::None
        );
        assert_eq!(
            classify_present_retry(true, PresentOutcome::Shown),
            PresentRetryKind::None
        );
        assert_eq!(
            classify_present_retry(true, PresentOutcome::Busy),
            PresentRetryKind::BusyNextRefresh
        );
        assert_eq!(
            classify_present_retry(true, PresentOutcome::Hidden),
            PresentRetryKind::UnseenBackoff
        );
        assert_eq!(
            classify_present_retry(true, PresentOutcome::Retry),
            PresentRetryKind::BusyNextRefresh
        );

        struct CounterView {
            value: u32,
        }
        impl View for CounterView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(80.0 + (self.value % 4) as f32, 40.0).fill(Color::oklch(0.65, 0.14, 210.0))
            }
        }

        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            120,
            60,
            1.0,
            "RetryPolicy",
            CounterView { value: 0 },
        )
        .expect("open");
        ed.allow_cpu_fallback = true;
        ed.set_present_config(Some(PresentConfig::default()));
        assert!(ed.tick(1.0 / 60.0).expect("initial tick"));

        // 1. Busy queue (`WAS_STILL_DRAWING`): static settled frame repaints on the very next
        //    refresh interval without pausing for 100ms `UNSEEN_RETRY`.
        ed.presentation.retry = PresentRetry::BusyImmediate { streak: 1 };
        ed.presentation.mark_needs_full();
        assert!(ed.redraw_owed());
        assert!(ed.wants_frame());
        assert!(
            ed.tick(1.0 / 60.0).expect("busy static retry tick"),
            "busy_retry must repaint a settled static frame on the next refresh interval"
        );
        assert!(!matches!(
            ed.presentation.retry,
            PresentRetry::BusyImmediate { .. }
        ));
        assert!(!matches!(
            ed.presentation.retry,
            PresentRetry::UnseenBackoff { .. }
        ));

        // 2. Busy queue during active animation: dirty tick renders immediately on the next
        //    refresh interval (never blocked for 100ms).
        ed.presentation.retry = PresentRetry::BusyImmediate { streak: 1 };
        ed.presentation.mark_needs_full();
        ed.driver.view_mut().value += 1;
        ed.driver.mark_dirty();
        assert!(
            ed.tick(1.0 / 60.0).expect("busy animated retry tick"),
            "busy_retry must not stall animated frames behind 100ms UNSEEN_RETRY"
        );
        assert!(!matches!(
            ed.presentation.retry,
            PresentRetry::BusyImmediate { .. }
        ));

        // 3. Genuine occlusion/minimization (`UnseenBackoff`): dirty ticks before 100ms deadline
        //    skip presentation and latch `NeedsFull`.
        ed.presentation.retry = PresentRetry::UnseenBackoff {
            until: Instant::now() + UNSEEN_RETRY,
        };
        ed.presentation.gpu_state = GpuState::Active;
        ed.driver.view_mut().value += 1;
        ed.driver.mark_dirty();
        assert!(ed.redraw_owed());
        assert!(
            !ed.tick(1.0 / 60.0).expect("occluded backoff tick"),
            "unseen_retry must skip presentation while occluded within 100ms backoff window"
        );
        assert!(
            ed.presentation.needs_full_gpu_frame(),
            "unseen_retry skip must latch NeedsFull for recovery"
        );

        // 4. Exponential backoff on consecutive busy frames:
        //    streak 0 -> immediate next refresh (`None`), 1 -> 2x, 2 -> 4x, 3+ -> capped at 100ms,
        //    and shown frame resets streak back to 0.
        let hz60 = 1.0 / 60.0;
        assert_eq!(busy_retry_delay(0, hz60), None);
        let d1 = busy_retry_delay(1, hz60).expect("streak 1 delay");
        let d2 = busy_retry_delay(2, hz60).expect("streak 2 delay");
        let d3 = busy_retry_delay(3, hz60).expect("streak 3 delay");
        let d9 = busy_retry_delay(9, hz60).expect("capped delay");
        assert!((d1.as_secs_f64() - 2.0 * hz60).abs() < 1e-6);
        assert!((d2.as_secs_f64() - 4.0 * hz60).abs() < 1e-6);
        assert_eq!(d3, UNSEEN_RETRY);
        assert_eq!(d9, UNSEEN_RETRY);

        ed.presentation.retry = PresentRetry::None;
        // First busy frame: immediate next refresh, streak advances to 1.
        ed.apply_gpu_present_retry(true, PresentOutcome::Busy);
        assert_eq!(
            ed.presentation.retry,
            PresentRetry::BusyImmediate { streak: 1 }
        );
        // Second consecutive busy frame: switches to exponential BusyBackoff, streak -> 2.
        ed.apply_gpu_present_retry(true, PresentOutcome::Busy);
        assert!(matches!(
            ed.presentation.retry,
            PresentRetry::BusyBackoff { streak: 2, .. }
        ));
        // Transient swapchain retry uses BusyNextRefresh.
        ed.presentation.retry = PresentRetry::None;
        ed.presentation.gpu_state = GpuState::Active;
        ed.apply_gpu_present_retry(true, PresentOutcome::Retry);
        assert_eq!(
            ed.presentation.retry,
            PresentRetry::BusyImmediate { streak: 1 }
        );
        assert!(ed.presentation.needs_full_gpu_frame());
        ed.apply_gpu_present_retry(true, PresentOutcome::Retry);
        assert!(matches!(
            ed.presentation.retry,
            PresentRetry::BusyBackoff { streak: 2, .. }
        ));
        // Hidden/occluded frame switches to 100 ms UnseenBackoff, forces full redraw, and clears busy state.
        ed.presentation.gpu_state = GpuState::Active;
        ed.apply_gpu_present_retry(true, PresentOutcome::Hidden);
        assert!(matches!(
            ed.presentation.retry,
            PresentRetry::UnseenBackoff { .. }
        ));
        assert!(ed.presentation.needs_full_gpu_frame());
        assert_eq!(ed.presentation.retry.busy_streak(), 0);
        // Shown frame resets streak and clears all retry state.
        ed.apply_gpu_present_retry(true, PresentOutcome::Shown);
        assert_eq!(ed.presentation.retry, PresentRetry::None);
        ed.close();
    }

    #[test]
    fn apply_resize_clears_busy_backoff_while_preserving_hidden_window_backoff() {
        use morf::dsl::Len;
        use morf_hal_native::PresentOutcome;

        struct SimpleView;
        impl View for SimpleView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(Len::Fill, Len::Fill)
            }
        }

        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            160,
            100,
            1.0,
            "R5BusyBackoff",
            SimpleView,
        )
        .expect("open");
        ed.allow_cpu_fallback = true;
        ed.set_present_config(Some(PresentConfig::default()));
        assert!(ed.tick(1.0 / 60.0).expect("initial tick"));

        // Two consecutive `Retry` outcomes arm exponential busy backoff (2x refresh -> up to 100ms).
        ed.apply_gpu_present_retry(true, PresentOutcome::Retry);
        ed.apply_gpu_present_retry(true, PresentOutcome::Retry);
        assert_eq!(ed.presentation.retry.busy_streak(), 2);
        assert!(ed.redraw_owed(), "busy backoff must owe a redraw");

        ed.apply_resize(240, 140, 240, 140, 1.0);
        assert_eq!(
            ed.presentation.retry.busy_streak(),
            0,
            "R5: physical resize must reset busy_streak"
        );
        assert!(
            ed.tick(1.0 / 60.0).expect("resize tick after busy backoff"),
            "R5: resize must present immediately instead of stalling behind busy Retry backoff"
        );

        ed.apply_gpu_present_retry(true, PresentOutcome::Hidden);
        assert!(matches!(
            ed.presentation.retry,
            PresentRetry::UnseenBackoff { .. }
        ));
        ed.apply_resize(260, 150, 260, 150, 1.0);
        assert!(
            matches!(ed.presentation.retry, PresentRetry::UnseenBackoff { .. }),
            "R5: apply_resize must preserve hidden-window unseen_retry backoff"
        );
        assert!(
            !ed.tick(1.0 / 60.0).expect("hidden resize tick"),
            "R5: hidden window must remain backed off during unseen_retry window"
        );
        ed.close();
    }

    #[test]
    fn platform_gpu_fallback_and_reattach_contracts() {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        use moose_core::diagnostics::{SessionGuard, SessionInfo};
        use morf_hal_native::resilience::{GpuErrorClass, GpuRecoveryAction};
        use std::sync::atomic::{AtomicU64, Ordering};

        struct SimpleView;
        impl View for SimpleView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(100.0, 100.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-gpu-fallback-contracts-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let diag_guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: "com.matari.test.gpu_fallback_contracts".to_owned(),
                plugin_name: "GpuFallbackContracts".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Standalone,
                host_name: "TestHost".to_owned(),
            },
        );
        let diag_handle = diag_guard.handle();

        // DXGI_ERROR_NOT_CURRENTLY_AVAILABLE (0x887A0022) must be recognized as a
        // transient/deferrable attach error that retries cleanly within MAX_GPU_REATTACH_ATTEMPTS
        // without recording ANY `gpu_failure:*` breadcrumb until retries exhaust.
        let dxgi_not_avail = FfiError::D3d11 {
            call: "IDXGIFactory::CreateSwapChain(BitBlt)",
            hresult: 0x887A_0022u32 as i32,
        };
        assert_eq!(dxgi_not_avail.classify(), GpuErrorClass::SwapchainOutOfDate);
        assert!(is_transient_initial_surface_attach_error(&dxgi_not_avail));
        assert!(is_deferrable_surface_attach_error(&dxgi_not_avail));

        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            120,
            80,
            1.0,
            "GpuFallbackContracts",
            SimpleView,
        )
        .expect("open");
        ed.bind_diagnostics_session(diag_handle.clone());
        ed.test_surface_handle = Some(RawSurfaceHandle::Win32 {
            hinstance: 1,
            hwnd: 2,
        });
        ed.allow_cpu_fallback = true;
        ed.presentation.surface = GpuSurfaceState::NeedsReattach { attempts: 0 };

        for attempt in 1..MAX_GPU_REATTACH_ATTEMPTS {
            ed.handle_reattach_surface_error(&dxgi_not_avail);
            assert_eq!(ed.presentation.surface.failed_attempts(), attempt);
            assert!(
                ed.presentation.surface.needs_reattach(),
                "transient 0x887A0022 attempt {attempt} must stay queued for retry"
            );
            assert_eq!(
                ed.fallbacks.surface_attach_failed, 0,
                "transient 0x887A0022 attempt {attempt} must defer without recording attach failure"
            );
            let snap = diag_handle.snapshot();
            assert!(
                snap.breadcrumbs
                    .iter()
                    .all(|b| !b.milestone.starts_with("gpu_failure:")),
                "deferred 0x887A0022 attempt {attempt} must NOT record any gpu_failure breadcrumb; got {:?}",
                snap.breadcrumbs
            );
        }
        // Final attempt exhausts the bounded budget and records gpu_failure:gpu.surface_attach_failed.
        ed.handle_reattach_surface_error(&dxgi_not_avail);
        assert_eq!(
            ed.presentation.surface.failed_attempts(),
            MAX_GPU_REATTACH_ATTEMPTS
        );
        assert!(!ed.presentation.surface.needs_reattach());
        assert_eq!(ed.fallbacks.surface_attach_failed, 1);
        let snap_after = diag_handle.snapshot();
        assert!(
            snap_after
                .breadcrumbs
                .iter()
                .any(|b| b.milestone == "gpu_failure:gpu.surface_attach_failed"),
            "exhausted 0x887A0022 retries must record gpu_failure:gpu.surface_attach_failed; got {:?}",
            snap_after.breadcrumbs
        );

        // Wayland set_visible(true) must NOT arm gpu_surface_needs_reattach on ParallelCpu,
        // while real hardware backends (Vulkan) still re-attach on remap.
        assert!(!should_reattach_wayland_on_show(
            GpuPolicy::Auto,
            false,
            GpuActiveBackend::ParallelCpu
        ));
        assert!(should_reattach_wayland_on_show(
            GpuPolicy::Auto,
            false,
            GpuActiveBackend::Vulkan
        ));
        assert!(!should_reattach_wayland_on_show(
            GpuPolicy::ForcedCpu,
            false,
            GpuActiveBackend::Vulkan
        ));
        assert!(!should_reattach_wayland_on_show(
            GpuPolicy::Auto,
            true,
            GpuActiveBackend::Vulkan
        ));

        // Permanent Metal pipeline creation failure must retire immediately to CPU
        // fallback instead of looping RetryAfterBackoff.
        let metal_pso_err = GpuSubmitError::Ffi(FfiError::PipelineCreationFailed {
            backend: "Metal",
            domain: "MTLLibraryErrorDomain",
            code: 3,
        });
        assert_eq!(metal_pso_err.classify(), GpuErrorClass::Permanent);
        let action = ed.handle_gpu_submit_error(&metal_pso_err, Instant::now());
        assert_eq!(
            action,
            GpuRecoveryAction::RetireToCpuFallback,
            "permanent Metal PSO creation failure must immediately retire to CPU"
        );
        assert!(
            !ed.presentation.surface.needs_reattach(),
            "retired GPU must not keep requesting re-attach"
        );

        // Linux VM/headless vkCreateInstance -9 (INCOMPATIBLE_DRIVER) and -7
        // (EXTENSION_NOT_PRESENT) must classify as benign software_render, while real device
        // errors still report gpu.probe_failed.
        assert!(is_benign_probe_error(None));
        assert!(is_benign_probe_error(Some(&FfiError::NoHardwareAdapter(
            morf_hal_native::FallbackReason::NoAdaptersFound
        ))));
        assert!(is_benign_probe_error(Some(&FfiError::Vulkan {
            call: "vkCreateInstance",
            result: -9,
        })));
        assert!(is_benign_probe_error(Some(&FfiError::Vulkan {
            call: "vkCreateInstance",
            result: -7,
        })));
        assert!(!is_benign_probe_error(Some(&FfiError::Vulkan {
            call: "vkCreateDevice",
            result: -4,
        })));
        assert!(!is_benign_probe_error(Some(&FfiError::Vulkan {
            call: "vkCreateInstance",
            result: -1,
        })));
        ed.close();
    }

    #[test]
    fn from_window_preserves_logical_size_when_unscaled_hwnd_opens_on_hidpi_monitor() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(800.0, 500.0)
            }
        }
        // Pre-DPI 1.0x open on a 2.0x Retina / Win32 GetDpiForWindow monitor:
        // `window.size()` starts at (800, 500) while `window.scale_factor()` reports 2.0.
        // Must adopt 2.0x (never clobbering `window.scale_factor()` to 1.0), preserve logical
        // (800, 500) (avoiding 0.5x double-division to 400x250), and resize the native window
        // to (1600, 1000) physical pixels.
        let mut win_unscaled =
            NativeWindow::open(ParentWindow::Headless, 800, 500, "HidpiOpen").expect("open");
        win_unscaled.set_scale(2.0);
        let ed = MorfEditor::from_window(win_unscaled, 800, 500, 1.0, Backdrop::Opaque, EmptyView)
            .expect("from_window");
        assert_eq!(ed.logical_size(), (800, 500));
        assert_eq!((ed.phys_width, ed.phys_height), (1600, 1000));
        assert_eq!(ed.window().size(), (1600, 1000));
        assert!((ed.scale() - 2.0).abs() < 1e-6);
        assert!((ed.window().scale_factor() - 2.0).abs() < 1e-6);
        assert!((ed.viewport().os_dpi - 2.0).abs() < 1e-6);
        if !cfg!(target_os = "macos") {
            assert_eq!(ed.window_scale(), Some(2.0));
        }
        ed.close();

        // Pre-scaled 2.0x window scenario: window physical size is ALREADY 1600x1000 at 2.0x.
        // Caller passes scale=1.0; must adopt window's 2.0x scale and keep logical 800x500
        // without 2x inflation to 3200x2000.
        let mut win_retina =
            NativeWindow::open(ParentWindow::Headless, 1600, 1000, "Retina").expect("open");
        win_retina.set_scale(2.0);
        let ed_retina =
            MorfEditor::from_window(win_retina, 800, 500, 1.0, Backdrop::Opaque, EmptyView)
                .expect("from_window");
        assert_eq!(ed_retina.logical_size(), (800, 500));
        assert_eq!((ed_retina.phys_width, ed_retina.phys_height), (1600, 1000));
        assert_eq!(ed_retina.window().size(), (1600, 1000));
        assert!((ed_retina.scale() - 2.0).abs() < 1e-6);
        assert!((ed_retina.window().scale_factor() - 2.0).abs() < 1e-6);
        ed_retina.close();

        // Explicit host_scale_override = Some(1.0) on a 2.0x monitor must keep 1.0x physical (800, 500)
        // while preserving viewport.os_dpi == 2.0.
        let mut win_hosted =
            NativeWindow::open(ParentWindow::Headless, 800, 500, "Host1x").expect("open");
        win_hosted.set_scale(2.0);
        let ed_hosted = MorfEditor::from_window_with_compute_and_host_scale(
            win_hosted,
            800,
            500,
            1.0,
            Some(1.0),
            Backdrop::Opaque,
            GpuComputeHandle::new_unavailable(),
            |_| EmptyView,
        )
        .expect("from_window hosted");
        assert_eq!(ed_hosted.logical_size(), (800, 500));
        assert_eq!((ed_hosted.phys_width, ed_hosted.phys_height), (800, 500));
        assert!((ed_hosted.scale() - 1.0).abs() < 1e-6);
        assert_eq!(ed_hosted.host_scale_override(), Some(1.0));
        assert!((ed_hosted.viewport().os_dpi - 2.0).abs() < 1e-6);
        ed_hosted.close();
    }

    #[test]
    fn unsolicited_scale_changed_invokes_host_callback_and_preserves_host_committed_resize() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(640.0, 360.0)
            }
        }
        let mut ed = open_ed(640, 360, 1.0, EmptyView);
        let recorded = Rc::new(RefCell::new(Vec::<(f64, (u32, u32))>::new()));
        let rec_cb = Rc::clone(&recorded);
        ed.on_unsolicited_scale_changed(move |ns, sz| {
            rec_cb.borrow_mut().push((ns, sz));
            true
        });

        // Unsolicited ScaleChanged(2.0) when host_scale_override is None notifies host callback.
        ed.handle_event(NativeEvent::ScaleChanged(2.0))
            .expect("scale 2.0");
        assert_eq!(recorded.borrow().as_slice(), &[(2.0, (640, 360))]);
        assert_eq!(ed.window().size(), (1280, 720));

        // Duplicate ScaleChanged(2.0) does not spam duplicate host callbacks.
        ed.handle_event(NativeEvent::ScaleChanged(2.0))
            .expect("dup scale 2.0");
        assert_eq!(recorded.borrow().len(), 1);

        // Host-committed resize preserves native window.resize(phys_w, phys_h).
        ed.resize(800, 450, 2.0);
        assert_eq!(ed.logical_size(), (800, 450));
        assert_eq!(ed.window().size(), (1600, 900));

        // When host_scale_override is Some(_), OS ScaleChanged updates os_dpi only and does NOT fire host callback.
        ed.set_host_scale_override(Some(1.5));
        ed.handle_event(NativeEvent::ScaleChanged(2.5))
            .expect("blocked scale 2.5");
        assert_eq!(recorded.borrow().len(), 1);
        assert!((ed.scale() - 1.5).abs() < 1e-6);
        assert!((ed.viewport().os_dpi - 2.5).abs() < 1e-6);
        assert_eq!(ed.window().size(), (1200, 675));
        ed.close();
    }

    struct SpaceShortcutView;
    impl View for SpaceShortcutView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(200.0, 120.0)
        }
        fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
            matches!(key, Key::Space | Key::Char('a' | 'z'))
        }
    }

    #[test]
    fn ignored_focus_request_allows_blur_and_click_retry() {
        let mut ed = open_ed(200, 120, 1.0, SpaceShortcutView);
        ed.focus_requested = true;
        ed.sync_keyboard_focus(None);
        assert!(!ed.focus_requested);
        for pending in [false, true] {
            ed.focus_requested = pending;
            click(&mut ed, 50.0, 50.0);
            assert!(ed.keyboard_focused && !ed.focus_requested);
            ed.release_focus_to_parent();
        }
        ed.close();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn standalone_x11_reacquires_retained_focus_without_focus_event() {
        // anti-slop:allow-silent-return requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let mut ed = MorfEditor::open(
            ParentWindow::X11(0),
            200,
            120,
            1.0,
            "Focus",
            SpaceShortcutView,
        )
        .expect("open");
        ed.set_visible(true);
        ed.request_keyboard_focus();
        assert!(ed.keyboard_focused);
        ed.release_focus_to_parent();
        assert!(!ed.keyboard_focused);
        ed.request_keyboard_focus();
        assert!(ed.keyboard_focused && !ed.focus_requested);
        ed.close();
    }

    #[test]
    fn modifier_key_passed_never_evicts_keyboard_focus() {
        let mut ed = open_ed(200, 120, 1.0, SpaceShortcutView);
        let _ = ed.tick(0.016);
        // Click to acquire focus on a view that claims shortcuts.
        let _ = ed.handle_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            50.0,
            50.0,
            NativeMods::default(),
        ));
        let _ = ed.handle_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            50.0,
            50.0,
            NativeMods::default(),
        ));
        assert!(
            ed.keyboard_focused,
            "clicking a shortcut-claiming view must hold keyboard focus"
        );

        // Pressing XKB modifier keysyms (Shift / Control / Alt / Super / AltGr / NumLock) must
        // NEVER call key_passed() or evict focus.
        for keysym in [0xFFE1u32, 0xFFE2, 0xFFE3, 0xFFE9, 0xFFEB, 0xFE03, 0xFF7F] {
            let mods = NativeMods {
                ctrl: true,
                ..NativeMods::default()
            };
            let _ = ed.handle_event(NativeEvent::KeyPassed {
                key: NativeKey::Unknown(keysym),
                mods,
                pressed: true,
                xkb: None,
            });
            assert!(
                ed.keyboard_focused,
                "modifier KeyPassed (0x{keysym:X}) must NOT evict keyboard focus"
            );
            assert!(
                ed.input.mods.ctrl,
                "modifier KeyPassed must still update live modifier state"
            );
        }

        // An actual unclaimed non-modifier key (e.g. Ctrl+S) still releases focus back to host.
        let _ = ed.handle_event(NativeEvent::KeyPassed {
            key: NativeKey::Char('s'),
            mods: NativeMods {
                ctrl: true,
                ..NativeMods::default()
            },
            pressed: true,
            xkb: None,
        });
        assert!(
            !ed.keyboard_focused,
            "genuine unclaimed non-modifier KeyPassed must release focus"
        );
        ed.close();
    }

    #[test]
    fn modifiers_changed_updates_live_mods_without_evicting_keyboard_focus() {
        #[derive(Default)]
        struct ShortcutView;
        impl View for ShortcutView {
            fn claims_key(&self, key: &Key, mods: Mods) -> bool {
                *key == Key::Char('a') && mods.ctrl
            }
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(200.0, 100.0)
            }
        }

        let mut ed = open_ed(200, 100, 1.0, ShortcutView);
        let _ = ed.tick(1.0 / 60.0).expect("initial tick");
        ed.handle_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            50.0,
            50.0,
            NativeMods::default(),
        ))
        .expect("click");
        ed.handle_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            50.0,
            50.0,
            NativeMods::default(),
        ))
        .expect("release");
        assert!(ed.keyboard_focused);

        let ctrl_shift = NativeMods {
            ctrl: true,
            shift: true,
            ..NativeMods::default()
        };
        ed.handle_event(NativeEvent::ModifiersChanged(ctrl_shift))
            .expect("modifiers changed");
        let _ = ed.tick(1.0 / 60.0).expect("tick after modifiers changed");
        assert!(
            ed.keyboard_focused,
            "ModifiersChanged must never evict keyboard focus"
        );
        assert!(ed.input.mods.ctrl && ed.input.mods.shift);
        assert!(ed.driver().ui().mods().ctrl && ed.driver().ui().mods().shift);

        ed.handle_event(NativeEvent::ModifiersChanged(NativeMods::default()))
            .expect("modifiers cleared");
        let _ = ed.tick(1.0 / 60.0).expect("tick after modifiers cleared");
        assert!(ed.keyboard_focused);
        assert_eq!(ed.driver().ui().mods(), Mods::default());
        ed.close();
    }

    #[test]
    fn sentinel_fingerprint_uses_v2_epoch_to_unpoison_legacy_markers() {
        let (backend, fp) = platform_driver_fingerprint();
        assert!(
            fp.driver_version.ends_with("-v2"),
            "fingerprint must carry v2 epoch: {}",
            fp.driver_version
        );
        let legacy = DriverFingerprint {
            backend: backend.to_owned(),
            vendor_id: 0,
            device_id: 0,
            driver_version: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        };
        assert_ne!(
            fp.key(),
            legacy.key(),
            "v2 fingerprint key must differ from legacy un-epoched key so old poisoned sentinels do not block GPU"
        );
    }

    #[test]
    fn bounded_reattach_budget_clears_needs_reattach_only_after_max_attempts() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 60.0)
            }
        }
        let mut ed = open_ed(120, 60, 1.0, EmptyView);
        assert_eq!(ed.presentation.surface.failed_attempts(), 0);
        // Simulate exhausted reattach attempts: try_reattach_gpu_surface must clear needs_reattach.
        ed.presentation.surface = GpuSurfaceState::NeedsReattach {
            attempts: MAX_GPU_REATTACH_ATTEMPTS,
        };
        ed.try_reattach_gpu_surface();
        assert!(!ed.presentation.surface.needs_reattach());
        ed.close();
    }

    #[test]
    fn transient_initial_surface_attach_errors_arm_retry_and_linux_detail_logs_display_and_size() {
        let init_failed = FfiError::Vulkan {
            call: "vkCreateSwapchainKHR",
            result: -3,
        };
        let surface_lost = FfiError::Vulkan {
            call: "vkCreateSwapchainKHR",
            result: -1_000_000_000,
        };
        let device_lost = FfiError::Vulkan {
            call: "vkCreateSwapchainKHR",
            result: -4,
        };
        assert!(is_transient_initial_surface_attach_error(&init_failed));
        assert!(is_transient_initial_surface_attach_error(&surface_lost));
        assert!(!is_transient_initial_surface_attach_error(&device_lost));
        assert!(!is_transient_initial_surface_attach_error(
            &FfiError::Backend("no native presentation backend")
        ));

        let xwayland = format_surface_attach_failed_detail_linux(
            GpuActiveBackend::Vulkan,
            &init_failed,
            960,
            640,
            None,
            true,
        );
        assert!(xwayland.contains("wayland_display=1"), "{xwayland}");
        assert!(xwayland.contains("size=960x640"), "{xwayland}");
        assert!(xwayland.contains("vkCreateSwapchainKHR"), "{xwayland}");

        let native_xorg_retry = format_surface_attach_failed_detail_linux(
            GpuActiveBackend::Vulkan,
            &surface_lost,
            1280,
            720,
            Some(2),
            false,
        );
        assert!(
            native_xorg_retry.contains("wayland_display=0"),
            "{native_xorg_retry}"
        );
        assert!(
            native_xorg_retry.contains("size=1280x720"),
            "{native_xorg_retry}"
        );
        assert!(
            native_xorg_retry.contains("attempt 2/3"),
            "{native_xorg_retry}"
        );
    }

    #[test]
    fn recoverable_gpu_errors_preserve_hardware_while_device_lost_retires_and_retry_respects_time_and_fingerprint()
     {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 60.0)
            }
        }
        let mut ed = open_ed(120, 60, 1.0, EmptyView);
        if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
            // Host has no hardware adapter; verify real probe behavior separately below.
            ed.close();
            return;
        }
        let t0 = Instant::now();
        let fp_orig = ed.gpu.driver_fingerprint();
        assert!(
            fp_orig.is_hardware_identified(),
            "live hardware GPU must populate non-zero DriverFingerprint: {fp_orig:?}"
        );

        // 1. SwapchainOutOfDate -> RebuildSwapchain, must NOT retire GPU.
        let out_of_date = GpuSubmitError::Ffi(FfiError::Vulkan {
            call: "vkAcquireNextImageKHR",
            result: -1_000_001_004,
        });
        assert_eq!(
            ed.handle_gpu_submit_error(&out_of_date, t0),
            GpuRecoveryAction::RebuildSwapchain
        );
        assert!(
            !ed.gpu_forced_cpu_mode(),
            "SwapchainOutOfDate must not retire GPU"
        );
        assert!(
            ed.presentation.needs_full_gpu_frame(),
            "fallback transition must force full target reconstruction"
        );

        // 2. SurfaceLost -> RecreateSurface, must NOT retire GPU.
        let surface_lost = GpuSubmitError::Ffi(FfiError::Vulkan {
            call: "vkAcquireNextImageKHR",
            result: -1_000_000_000,
        });
        assert_eq!(
            ed.handle_gpu_submit_error(&surface_lost, t0 + Duration::from_millis(600)),
            GpuRecoveryAction::RecreateSurface
        );
        assert!(!ed.gpu_forced_cpu_mode(), "SurfaceLost must not retire GPU");

        // 3. OutOfMemory (within budget) -> ShrinkCachesAndRetry; reaching max_attempts (3)
        // immediately returns RetireToCpuFallback + sets retired = true (no stuck-Wayland gap).
        let oom = GpuSubmitError::Ffi(FfiError::Vulkan {
            call: "vkAllocateMemory",
            result: -2,
        });
        assert_eq!(
            ed.handle_gpu_submit_error(&oom, t0 + Duration::from_millis(1200)),
            GpuRecoveryAction::RetireToCpuFallback,
            "3rd consecutive failure (max_attempts) must immediately retire GPU and detach surface"
        );
        assert!(ed.gpu.retry_gate().is_retired());
        assert!(ed.gpu_forced_cpu_mode());
        assert!(!ed.gpu_surface_attached());

        // Reset via successful frame, then verify OOM recovers within budget and wall-clock
        // backoff is enforced by production `should_try_gpu()`.
        ed.presentation.policy = GpuPolicy::Auto;
        ed.gpu.record_submit_success();
        let t_fail = Instant::now();
        assert_eq!(
            ed.handle_gpu_submit_error(&oom, t_fail),
            GpuRecoveryAction::ShrinkCachesAndRetry
        );
        assert!(
            !ed.gpu_forced_cpu_mode(),
            "bounded OutOfMemory must not retire GPU"
        );
        assert!(
            !ed.should_try_gpu(),
            "production should_try_gpu() must respect wall-clock GpuRetryGate cooldown immediately after failure"
        );
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_fail + Duration::from_millis(100), &fp_orig),
            HardwareRetryDecision::StayCpu,
            "bounded retry must wait for elapsed cooldown before retrying same driver"
        );
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_fail + Duration::from_millis(600), &fp_orig),
            HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            }
        );
        assert!(ed.presentation.needs_full_gpu_frame());
        assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);

        // Production present_cpu() enforces CpuFallbackPixelContract even if pixmap was mismatched.
        ed.pixmap = Pixmap::new(1, 1);
        ed.present_cpu_inner(false, false)
            .expect("present_cpu must rebuild mismatched pixmap to match contract");
        assert_eq!(
            (ed.pixmap.width(), ed.pixmap.height()),
            (ed.phys_width, ed.phys_height)
        );
        assert_eq!(
            GpuPresenter::validate_cpu_fallback_buffer(
                ed.phys_width,
                ed.phys_height,
                ed.pixmap.data().len()
            ),
            Ok(
                morf_hal_native::resilience::CpuFallbackPixelContract::rgba8_straight_srgb(
                    ed.phys_width,
                    ed.phys_height
                )
            )
        );
        assert_eq!(
            ed.window().headless_last_alpha_mode(),
            Some(morf_os::CpuAlphaMode::Straight)
        );

        // 4. DeviceLost -> bounded RebuildDevice recovery with backoff cooldown on the same
        //    DriverFingerprint before retiring permanently once the retry budget is exhausted.
        ed.presentation.policy = GpuPolicy::Auto;
        ed.gpu.record_submit_success();
        let device_lost = GpuSubmitError::Ffi(FfiError::Vulkan {
            call: "vkQueueSubmit",
            result: -4,
        });
        let t_lost = t_fail + Duration::from_secs(1);
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t_lost),
            GpuRecoveryAction::RebuildDevice,
            "first DeviceLost must schedule bounded rebuild rather than retiring permanently"
        );
        assert!(
            !ed.gpu_forced_cpu_mode(),
            "bounded DeviceLost rebuild must not permanently force CPU"
        );
        assert!(!ed.gpu_surface_attached());
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_lost + Duration::from_millis(100), &fp_orig),
            HardwareRetryDecision::StayCpu,
            "bounded DeviceLost rebuild must wait for backoff cooldown"
        );
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_lost + Duration::from_millis(600), &fp_orig),
            HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            },
            "bounded DeviceLost rebuild must retry hardware on same fingerprint after cooldown"
        );

        // Second DeviceLost still retries within budget (max_attempts = 3); 3rd retires permanently.
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t_lost + Duration::from_secs(2)),
            GpuRecoveryAction::RebuildDevice
        );
        assert!(!ed.gpu_forced_cpu_mode());
        let t_retire = t_lost + Duration::from_secs(4);
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t_retire),
            GpuRecoveryAction::RetireToCpuFallback
        );
        assert!(
            ed.gpu_forced_cpu_mode(),
            "exhausted DeviceLost budget must retire cleanly into CPU fallback"
        );
        assert!(!ed.gpu_surface_attached());
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_retire + Duration::from_secs(60), &fp_orig),
            HardwareRetryDecision::StayCpu,
            "retired DeviceLost must stay on CPU while DriverFingerprint is unchanged"
        );
        let live_probed = GpuPresenter::probe_driver_fingerprint().fingerprint;
        assert_eq!(
            live_probed, fp_orig,
            "live probe_driver_fingerprint() must match GpuPresenter::driver_fingerprint()"
        );
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_retire + Duration::from_secs(9), &live_probed),
            HardwareRetryDecision::StayCpu
        );

        // 5. DriverFingerprint change unlocks recovery and forces full target reconstruction.
        let mut fp_updated = fp_orig;
        fp_updated.driver_version.push_str("-upgraded");
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_retire, &fp_updated),
            HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            }
        );
        assert!(!ed.gpu_forced_cpu_mode());
        assert!(ed.presentation.needs_full_gpu_frame());
        assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);
        ed.close();
    }

    #[test]
    fn device_loss_preserves_hw_fingerprint_and_resumes_identical_hardware_pixels() {
        struct ColoredSceneView;
        impl View for ColoredSceneView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                morf::prelude::stack([
                    block(120.0, 80.0).fill(morf::Color::from_rgb8(26, 38, 51)),
                    block(60.0, 40.0).fill(morf::Color::from_rgb8(217, 89, 51)),
                ])
                .full()
            }
        }
        let mut fresh = open_ed(120, 80, 1.0, ColoredSceneView);
        if fresh.gpu_backend() == GpuActiveBackend::ParallelCpu {
            // silent-skip-ok: no hardware GPU adapter on this host.
            fresh.close();
            return;
        }
        fresh.set_present_config(Some(PresentConfig::default()));
        let _ = fresh.tick(0.016).expect("fresh tick");
        let expected_px = fresh.gpu.read_present_rgba8().expect("fresh pixels");
        fresh.close();

        let mut ed = open_ed(120, 80, 1.0, ColoredSceneView);
        ed.set_present_config(Some(PresentConfig::default()));
        let _ = ed.tick(0.016).expect("initial tick");
        let fp_orig = ed.gpu.driver_fingerprint();
        assert!(fp_orig.is_hardware_identified());

        // Inject real device loss: backend drops to ParallelCpu, yet failed_fingerprint preserves fp_orig.
        // First DeviceLost schedules a bounded rebuild on the SAME fingerprint after cooldown.
        let t_lost = Instant::now();
        ed.gpu.simulate_device_loss();
        assert_eq!(ed.gpu_backend(), GpuActiveBackend::ParallelCpu);
        let device_lost = GpuSubmitError::Ffi(FfiError::Vulkan {
            call: "vkQueueSubmit",
            result: -4,
        });
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t_lost),
            GpuRecoveryAction::RebuildDevice
        );
        assert_eq!(
            ed.gpu.retry_gate().failed_fingerprint(),
            &fp_orig,
            "failed_fingerprint must preserve pre-drop hardware fingerprint, not cpu zero sentinel"
        );
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_lost + Duration::from_millis(100), &fp_orig),
            HardwareRetryDecision::StayCpu
        );
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_lost + Duration::from_millis(600), &fp_orig),
            HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            }
        );

        // Exhausting the bounded DeviceLost budget retires permanently on the unchanged fingerprint.
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t_lost + Duration::from_secs(1)),
            GpuRecoveryAction::RebuildDevice
        );
        let t_retire = t_lost + Duration::from_secs(2);
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t_retire),
            GpuRecoveryAction::RetireToCpuFallback
        );
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_retire + Duration::from_secs(60), &fp_orig),
            HardwareRetryDecision::StayCpu
        );
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(
                t_retire + Duration::from_secs(60),
                &ed.gpu.recovery_fingerprint()
            ),
            HardwareRetryDecision::StayCpu
        );

        // Trigger recovery (e.g. driver fingerprint change) and drive rebuild automatically through `ed.tick(...)`.
        let mut fp_upgraded = fp_orig.clone();
        fp_upgraded.driver_version.push_str("-recovered");
        assert_eq!(
            ed.evaluate_gpu_retry_after_fallback(t_retire + Duration::from_secs(1), &fp_upgraded),
            HardwareRetryDecision::RetryHardware {
                force_full_target_rebuild: true,
            }
        );
        ed.last_gpu_receipt = None;
        let drew = ed.tick(0.016).expect("recovered tick");
        assert!(
            drew,
            "recovered tick must rebuild backend and redraw a full hardware frame"
        );
        assert_ne!(
            ed.gpu_backend(),
            GpuActiveBackend::ParallelCpu,
            "ed.tick() must automatically rebuild the native GPU backend"
        );
        assert!(
            ed.last_gpu_receipt.is_some_and(|r| r.hardware_dispatched),
            "hardware frames must resume after backend rebuild"
        );
        assert!(
            !ed.gpu.retry_gate().is_retired(),
            "retry_gate must reset after successful backend rebuild"
        );
        let recovered_px = ed.gpu.read_present_rgba8().expect("recovered pixels");
        assert_eq!(
            recovered_px, expected_px,
            "recovered hardware pixels must match fresh editor"
        );
        ed.close();
    }

    #[test]
    fn presentation_policy_respects_no_hardware_adapter_probe_without_invoking_probe_fn() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        let mut sentinel = CrashSentinel::new(MemSentinelStore::new());
        let calls = AtomicUsize::new(0);
        let (gpu, forced_cpu, status) = init_gpu_with_probe(
            &mut sentinel,
            false,
            AdapterProbeInfo::no_hardware("vulkan"),
            || {
                calls.fetch_add(1, AtomicOrdering::SeqCst);
                GpuPresenter::probe()
            },
        );
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 0);
        assert!(forced_cpu);
        assert_eq!(status, GpuInitStatus::NoHardwareAdapter);
        assert_eq!(gpu.capabilities().backend, GpuActiveBackend::ParallelCpu);
    }

    #[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
    #[test]
    fn platform_driver_fingerprint_is_nonzero_on_live_vulkan() {
        let probe = platform_adapter_probe();
        assert_eq!(probe.backend, "vulkan");
        if GpuPresenter::probe().capabilities().backend == GpuActiveBackend::Vulkan {
            assert!(probe.has_hw_adapter);
            assert!(
                probe.fingerprint.is_hardware_identified(),
                "live Vulkan platform_driver_fingerprint must be non-zero: {:?}",
                probe.fingerprint
            );
        }
    }

    #[test]
    fn coalesce_damage_tiles_passes_through_when_within_max_tiles() {
        let rects: Vec<Rect> = (0..16)
            .map(|i| Rect {
                x: (i % 4) as f32 * 50.0,
                y: (i / 4) as f32 * 50.0,
                w: 20.0,
                h: 20.0,
            })
            .collect();
        let viewport_area = 1000.0 * 1000.0;
        let out = coalesce_damage_tiles(&rects, FrameDamage::MAX_TILES, viewport_area)
            .expect("<= 16 small rects should not fall back to Full");
        assert_eq!(out, rects);
    }

    #[test]
    fn coalesce_damage_tiles_merges_twenty_small_rects_without_full_fallback() {
        // 20 small modulated cards/meters laid out in a 5x4 grid inside a 1200x800 viewport.
        let rects: Vec<Rect> = (0..20)
            .map(|i| Rect {
                x: 20.0 + (i % 5) as f32 * 60.0,
                y: 20.0 + (i / 5) as f32 * 60.0,
                w: 24.0,
                h: 24.0,
            })
            .collect();
        let viewport_area = 1200.0 * 800.0;
        let out = coalesce_damage_tiles(&rects, FrameDamage::MAX_TILES, viewport_area)
            .expect("20 small rects should coalesce cleanly to <= 16 tiles");
        assert!(out.len() <= FrameDamage::MAX_TILES);
        assert!(!out.is_empty());
        // Every input rect must be fully contained in at least one output tile.
        for r in &rects {
            assert!(
                out.iter().any(|t| {
                    t.x <= r.x && t.y <= r.y && t.x + t.w >= r.x + r.w && t.y + t.h >= r.y + r.h
                }),
                "coalesced tiles must cover input rect {r:?}"
            );
        }
        // Coalesced tiles must remain pairwise disjoint.
        for i in 0..out.len() {
            for j in (i + 1)..out.len() {
                assert!(
                    !rects_overlap(out[i], out[j]),
                    "coalesced tiles {i} and {j} must be disjoint: {:?} vs {:?}",
                    out[i],
                    out[j]
                );
            }
        }
    }

    #[test]
    fn coalesce_damage_tiles_falls_back_to_none_above_area_threshold_or_zero_viewport() {
        let huge = vec![
            Rect {
                x: 0.0,
                y: 0.0,
                w: 600.0,
                h: 500.0,
            },
            Rect {
                x: 0.0,
                y: 500.0,
                w: 600.0,
                h: 500.0,
            },
        ];
        // 600_000 / 1_000_000 = 60% > 55% threshold => None (FrameDamage::Full).
        assert!(coalesce_damage_tiles(&huge, FrameDamage::MAX_TILES, 1_000_000.0).is_none());
        // Zero / negative viewport area => None.
        let small = vec![Rect {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
        }];
        assert!(coalesce_damage_tiles(&small, FrameDamage::MAX_TILES, 0.0).is_none());
        assert!(coalesce_damage_tiles(&small, FrameDamage::MAX_TILES, -100.0).is_none());
    }

    #[test]
    fn ordered_input_pump_preserves_pointer_across_ime_and_cancels_on_pointer_cancel() {
        type PointerSnapshot = (Option<Vec2>, Buttons, Mods);
        struct CaptureView {
            seen_ime: Rc<RefCell<Vec<Ime>>>,
            seen_files: Rc<RefCell<Vec<FileDrag>>>,
            pointer_during_ime: Rc<RefCell<Vec<PointerSnapshot>>>,
        }
        impl View for CaptureView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if !ui.ime().is_empty() {
                    self.seen_ime.borrow_mut().extend(ui.ime().iter().cloned());
                    self.pointer_during_ime.borrow_mut().push((
                        ui.last_pointer(),
                        ui.last_buttons(),
                        ui.mods(),
                    ));
                }
                if let Some(files) = ui.files() {
                    self.seen_files.borrow_mut().push(files.clone());
                }
                row([text("CAP")])
            }
        }

        let seen_ime = Rc::new(RefCell::new(Vec::new()));
        let seen_files = Rc::new(RefCell::new(Vec::new()));
        let pointer_during_ime = Rc::new(RefCell::new(Vec::new()));
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            200,
            100,
            1.0,
            "ordered-input",
            CaptureView {
                seen_ime: Rc::clone(&seen_ime),
                seen_files: Rc::clone(&seen_files),
                pointer_during_ime: Rc::clone(&pointer_during_ime),
            },
        )
        .expect("open");
        ed.tick(0.016).expect("initial tick");

        let shift = NativeMods {
            shift: true,
            ..NativeMods::default()
        };
        ed.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            50.0,
            25.0,
            shift,
        ));
        ed.window_mut()
            .push_ime_event(NativeImeEvent::Preedit("ni".into()));
        ed.window_mut()
            .push_ime_event(NativeImeEvent::Commit("日".into()));
        ed.window_mut()
            .push_file_drop(InboundDropEvent::Enter(DropData::Files(vec![
                "/tmp/sample.wav".into(),
            ])));
        ed.tick(0.016).expect("ordered tick");

        assert_eq!(
            *seen_ime.borrow(),
            vec![Ime::Preedit("ni".into()), Ime::Commit("日".into())],
            "IME events must be pumped via the unified ordered event queue"
        );
        assert!(
            pointer_during_ime
                .borrow()
                .iter()
                .all(|&(pos, btns, mods)| pos == Some(Vec2::new(50.0, 25.0))
                    && btns == Buttons::PRIMARY
                    && mods.shift),
            "IME events must preserve pointer pos, buttons, and mods: {:?}",
            pointer_during_ime.borrow()
        );
        assert!(
            ed.dnd.inbound_active().is_some(),
            "inbound file drag should be active after Enter"
        );

        // Start a fresh IME composition, then deliver PointerCancel and verify capture,
        // active inbound drag, and active IME composition are all cleaned up.
        seen_ime.borrow_mut().clear();
        ed.window_mut()
            .push_ime_event(NativeImeEvent::Preedit("ho".into()));
        ed.window_mut().push_event(NativeEvent::PointerCancel);
        ed.tick(0.016).expect("cancel tick");

        assert!(
            ed.input.buttons.is_empty(),
            "PointerCancel must clear held buttons"
        );
        assert!(
            ed.dnd.inbound_active().is_none(),
            "PointerCancel must clear active inbound drag"
        );
        assert!(
            !ed.ime_composing,
            "PointerCancel must clear active IME composition state"
        );
        assert_eq!(
            *seen_ime.borrow(),
            vec![Ime::Preedit("ho".into()), Ime::Clear],
            "PointerCancel must emit Ime::Clear when composition was active"
        );
    }

    #[test]
    fn pointer_leave_preserves_inbound_file_drag_while_cancel_and_drop_leave_clear_it() {
        type HoverSnapshot = (Option<Vec2>, Option<FileDrag>);
        struct DragSpy {
            snapshots: Rc<RefCell<Vec<HoverSnapshot>>>,
        }
        impl View for DragSpy {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                self.snapshots
                    .borrow_mut()
                    .push((ui.last_pointer(), ui.files().cloned()));
                row([text("DND")])
            }
        }

        let snapshots = Rc::new(RefCell::new(Vec::new()));
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            400,
            300,
            1.0,
            "pointer-leave-dnd",
            DragSpy {
                snapshots: Rc::clone(&snapshots),
            },
        )
        .expect("headless editor");
        ed.tick(0.016).expect("initial tick");
        snapshots.borrow_mut().clear();

        // During an inbound OS file drag from an external app, our window holds no mouse buttons
        // (`input.buttons.is_empty() == true`) and compositors routinely emit `PointerLeave`
        // (Wayland wl_pointer::leave on wl_data_device::enter, Win32 WM_MOUSELEAVE, X11 NotifyGrab).
        // PointerLeave MUST NOT cancel the active inbound OS file drag.
        ed.window_mut()
            .push_file_drop(InboundDropEvent::Enter(DropData::Files(vec![
                "/tmp/stem.wav".into(),
            ])));
        ed.window_mut().push_event(NativeEvent::PointerLeave);
        ed.window_mut()
            .push_file_drop(InboundDropEvent::Hover { x: 120.0, y: 80.0 });
        ed.tick(0.016).expect("drag hover after PointerLeave");

        assert!(
            ed.input.buttons.is_empty(),
            "inbound external file drag should not require local held buttons"
        );
        assert!(
            ed.dnd.inbound_active().is_some(),
            "PointerLeave must NOT prematurely cancel an active inbound OS file drag"
        );
        assert!(
            snapshots.borrow().iter().any(|(pos, files)| {
                *pos == Some(Vec2::new(120.0, 80.0))
                    && files.as_ref().is_some_and(|f| {
                        !f.dropped && f.paths == vec![std::path::PathBuf::from("/tmp/stem.wav")]
                    })
            }),
            "inbound drag hover after PointerLeave must still reach the view with active paths: {:?}",
            snapshots.borrow()
        );

        // Protocol drag-exit (`InboundDropEvent::Leave`) cleanly ends the inbound drag.
        ed.window_mut().push_file_drop(InboundDropEvent::Leave);
        ed.tick(0.016).expect("drag leave tick");
        assert!(
            ed.dnd.inbound_active().is_none(),
            "InboundDropEvent::Leave must clear active inbound drag"
        );

        // Re-entering and receiving `PointerCancel` still cleanly aborts the active inbound drag.
        ed.window_mut()
            .push_file_drop(InboundDropEvent::Enter(DropData::Files(vec![
                "/tmp/stem2.wav".into(),
            ])));
        ed.tick(0.016).expect("re-enter tick");
        assert!(ed.dnd.inbound_active().is_some());

        ed.window_mut().push_event(NativeEvent::PointerCancel);
        ed.tick(0.016).expect("cancel tick");
        assert!(
            ed.dnd.inbound_active().is_none(),
            "PointerCancel must still clear active inbound drag"
        );
    }

    #[test]
    fn delayed_surface_readiness_defers_gpu_attach_and_cpu_present_until_ready_then_redraws() {
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                row([text("WAYLAND READY")])
            }
        }

        let mut win = NativeWindow::open(ParentWindow::Headless, 200, 100, "delayed-configure")
            .expect("headless window");
        win.set_headless_surface_ready(false);

        let mut ed = MorfEditor::from_window(win, 200, 100, 1.0, Backdrop::Opaque, SolidView)
            .expect("editor");
        assert_eq!(
            ed.presentation.deferred,
            DeferredPresent::UntilSurfaceReady,
            "opening on an unconfigured surface must defer initial presentation"
        );
        assert!(!ed.gpu_surface_attached());

        // Ticking while unconfigured must NOT commit CPU buffers or attempt GPU attach.
        assert!(
            !ed.tick(0.0).expect("unready tick(0.0)"),
            "tick(0.0) while unconfigured must defer presentation"
        );
        assert!(
            !ed.tick(0.016).expect("unready tick(0.016)"),
            "subsequent ticks while unconfigured must defer presentation"
        );
        ed.present_expose().expect("unready present_expose");
        assert!(
            ed.window()
                .headless_pixels()
                .expect("headless pixels")
                .iter()
                .all(|&b| b == 0),
            "unconfigured surface must never receive a CPU buffer commit"
        );

        // Even if GPU reattach is pending, `try_reattach_gpu_surface` must not burn attempts
        // or clear `gpu_surface_needs_reattach` while `!window.surface_ready()`.
        ed.presentation.surface = GpuSurfaceState::NeedsReattach { attempts: 0 };
        ed.try_reattach_gpu_surface();
        assert!(
            ed.presentation.surface.needs_reattach(),
            "unconfigured surface must retain pending GPU attach until surface_ready"
        );
        assert_eq!(
            ed.presentation.surface.failed_attempts(),
            0,
            "unconfigured surface must not attempt GPU swapchain attach"
        );

        // Compositor delivers initial `ack_configure` -> `surface_ready()` flips to `true`.
        ed.window_mut().set_headless_surface_ready(true);
        assert!(
            ed.wants_frame(),
            "transitioning to surface_ready with a deferred present must request a frame"
        );
        assert!(
            ed.tick(0.016).expect("ready tick"),
            "first tick after surface_ready must present a full redraw"
        );
        assert_eq!(ed.presentation.deferred, DeferredPresent::None);
        assert!(
            ed.window()
                .headless_pixels()
                .expect("headless pixels")
                .iter()
                .any(|&b| b != 0),
            "configured surface must render non-blank pixels once ready"
        );

        // Simulate unmap (`set_visible(false)`) -> remap awaiting fresh configure:
        // expose while unready defers cleanly, and becoming ready again triggers redraw.
        ed.window_mut().set_headless_surface_ready(false);
        ed.window_mut().push_event(NativeEvent::Expose);
        assert!(
            !ed.tick(0.016).expect("unmapped expose tick"),
            "expose while unmapped must defer until reconfigured"
        );
        assert_eq!(ed.presentation.deferred, DeferredPresent::UntilSurfaceReady);

        ed.window_mut().set_headless_surface_ready(true);
        assert!(
            ed.tick(0.016).expect("remapped ready tick"),
            "completing remap configure must trigger a full redraw"
        );
        assert_eq!(ed.presentation.deferred, DeferredPresent::None);
    }

    #[test]
    fn morf_editor_ui_probe_binds_to_owning_session_not_global_fallback() {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0)
            }
        }
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
            with_active_session,
        };
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{Duration, Instant};

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-ui-probe-session-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let sample_info = |id: &str| SessionInfo {
            plugin_id: id.to_owned(),
            plugin_name: id.to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        };

        let id_a = "com.matari.test.morf_ui_probe.a";
        let id_b = "com.matari.test.morf_ui_probe.b";
        let id_c = "com.matari.test.morf_ui_probe.c";

        // 1. Open editor A without TLS active session (only `current_session()` sees A).
        //    `HangProbe::new` would leave `ui_probe` unbound here; `HangProbe::new_for_session`
        //    must bind `ui_probe` directly to session A.
        let guard_a = SessionGuard::begin_in(&dir, sample_info(id_a));
        let handle_a = guard_a.handle();
        let mut ed_a = MorfEditor::open(ParentWindow::Headless, 120, 80, 1.0, "ProbeA", EmptyView)
            .expect("open A");
        assert_eq!(
            ed_a.diag_session
                .as_ref()
                .expect("editor A captures session A")
                .snapshot()
                .plugin_id,
            id_a
        );
        assert_eq!(ed_a.ui_probe.stage(), "ui.frame");

        // 2. Create session C, then session B so PROCESS_ACTIVE_SESSION points at B.
        let guard_c = SessionGuard::begin_in(&dir, sample_info(id_c));
        let handle_c = guard_c.handle();
        let _guard_b = SessionGuard::begin_in(&dir, sample_info(id_b));

        // 3. Opening under `with_active_session(&handle_a, ...)` while B is process-active
        //    must bind strictly to A, never B.
        let ed_a_tls = with_active_session(&handle_a, || {
            MorfEditor::open(ParentWindow::Headless, 120, 80, 1.0, "ProbeATls", EmptyView)
                .expect("open A under TLS")
        });
        assert_eq!(
            ed_a_tls
                .diag_session
                .as_ref()
                .expect("editor A TLS captures session A")
                .snapshot()
                .plugin_id,
            id_a
        );

        // 4. Open an editor under B, then explicitly rebind it to C via `bind_diagnostics_session`.
        let mut ed_rebound = MorfEditor::open(
            ParentWindow::Headless,
            120,
            80,
            1.0,
            "ProbeRebound",
            EmptyView,
        )
        .expect("open rebound");
        ed_rebound.bind_diagnostics_session(handle_c);
        // Keep this hang-watchdog test's 5s+ unticked drop cleanup off the process-wide
        // `UI_HEALTH_PROCESS_CAP` budget shared by `ui_health_e2e_*` tests in `cargo test`.
        let watchdog_ui_health_sink = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        ed_a.set_ui_health_test_sink(std::rc::Rc::clone(&watchdog_ui_health_sink));
        ed_rebound.set_ui_health_test_sink(watchdog_ui_health_sink);
        assert_eq!(
            ed_rebound
                .diag_session
                .as_ref()
                .expect("rebound editor holds session C")
                .snapshot()
                .plugin_id,
            id_c
        );

        // 5. Stall both `ed_a.ui_probe` and `ed_rebound.ui_probe` while PROCESS_ACTIVE_SESSION
        //    points at B and TLS is unset. Live watchdog must attribute strictly to A and C,
        //    never to B.
        let _busy_a = ed_a.ui_probe.enter();
        let _sub_a = ed_a.ui_probe.enter_stage("test.editor_a_stall");
        let _busy_c = ed_rebound.ui_probe.enter();
        let _sub_c = ed_rebound.ui_probe.enter_stage("test.editor_c_rebind");

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut hang_a = Vec::new();
        let mut hang_c = Vec::new();
        while Instant::now() < deadline {
            if hang_a.is_empty() {
                hang_a.extend(
                    take_pending_crash_reports_in(&dir, id_a)
                        .into_iter()
                        .filter(|p| p.report.kind == ReportKind::Hang),
                );
            }
            if hang_c.is_empty() {
                hang_c.extend(
                    take_pending_crash_reports_in(&dir, id_c)
                        .into_iter()
                        .filter(|p| p.report.kind == ReportKind::Hang),
                );
            }
            if !hang_a.is_empty() && !hang_c.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let hang_b: Vec<_> = take_pending_crash_reports_in(&dir, id_b)
            .into_iter()
            .filter(|p| p.report.kind == ReportKind::Hang)
            .collect();

        assert_eq!(
            hang_a.len(),
            1,
            "stalled editor A ui_probe must report hang strictly to session A"
        );
        assert_eq!(hang_a[0].report.last_milestone, "hang:ui.frame");
        assert!(
            hang_a[0]
                .report
                .breadcrumbs
                .last()
                .is_some_and(|b| b.detail.contains("substage=test.editor_a_stall")),
            "session A hang breadcrumb must preserve substage: {:?}",
            hang_a[0].report.breadcrumbs.last()
        );

        assert_eq!(
            hang_c.len(),
            1,
            "rebound editor C ui_probe must report hang strictly to session C"
        );
        assert_eq!(hang_c[0].report.last_milestone, "hang:ui.frame");
        assert!(
            hang_c[0]
                .report
                .breadcrumbs
                .last()
                .is_some_and(|b| b.detail.contains("substage=test.editor_c_rebind")),
            "session C hang breadcrumb must preserve substage: {:?}",
            hang_c[0].report.breadcrumbs.last()
        );

        assert!(
            hang_b.is_empty(),
            "unrelated newer PROCESS_ACTIVE_SESSION B must receive zero hang reports"
        );

        drop(_sub_c);
        drop(_busy_c);
        drop(_sub_a);
        drop(_busy_a);
        ed_rebound.close();
        ed_a_tls.close();
        ed_a.close();
    }

    #[test]
    fn warp_software_gpu_degrades_to_cpu_tile_grid_unless_explicitly_opted_in() {
        // Production default: emulated GPU software rasterizer (D3D11 WARP / llvmpipe) degrades to native CPU TileGrid.
        assert!(should_degrade_software_gpu_to_cpu(true, false, false));
        // Explicit opt-in (MORF_ALLOW_WARP / MORF_FORCE_WARP / MORF_ALLOW_SOFTWARE_GPU) preserves opted-in backend.
        assert!(!should_degrade_software_gpu_to_cpu(true, true, false));
        // MORF_REQUIRE_GPU preserves GPU path for fail-closed CI.
        assert!(!should_degrade_software_gpu_to_cpu(true, false, true));
        // Real hardware GPU is never degraded.
        assert!(!should_degrade_software_gpu_to_cpu(false, false, false));
        assert!(!should_degrade_software_gpu_to_cpu(false, true, true));

        // WARP-only D3D11 probe (no hardware adapter) skips device creation and routes directly to ParallelCpu.
        let mut sentinel = CrashSentinel::new(MemSentinelStore::new());
        let mut probe_calls = 0usize;
        let (gpu, forced_cpu, status) = init_gpu_with_probe(
            &mut sentinel,
            false,
            AdapterProbeInfo::no_hardware("d3d11"),
            || {
                probe_calls += 1;
                GpuPresenter::probe()
            },
        );
        assert_eq!(probe_calls, 0);
        assert!(forced_cpu);
        assert_eq!(status, GpuInitStatus::NoHardwareAdapter);
        assert_eq!(gpu.capabilities().backend, GpuActiveBackend::ParallelCpu);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn run_with_coalescing_loop_breaks_immediately_on_child_fd_wake() {
        use std::io::{Read as _, Write as _};
        use std::os::fd::AsRawFd as _;

        struct StaticView;
        impl View for StaticView {
            fn build(&mut self, _ui: &mut morf::Ui) -> morf::prelude::El {
                morf::prelude::block(200.0, 120.0)
            }
        }

        let (mut child_rx, mut child_tx) = std::io::pipe().expect("pipe");
        let child_fd = child_rx.as_raw_fd();
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            200,
            120,
            1.0,
            "wake-test",
            StaticView,
        )
        .expect("open headless editor");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_writer = Arc::clone(&stop);
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (wrote_tx, wrote_rx) = std::sync::mpsc::sync_channel::<Instant>(1);

        let writer = std::thread::spawn(move || {
            if entered_rx.recv_timeout(Duration::from_secs(2)).is_ok() {
                std::thread::sleep(Duration::from_millis(1));
                let sent_at = Instant::now();
                let _ = child_tx.write_all(&[1]);
                let _ = wrote_tx.send(sent_at);
            }
            // Safety fuse so a regression cannot hang CI.
            std::thread::sleep(Duration::from_millis(500));
            stop_for_writer.store(true, Ordering::Release);
        });

        let mut steps = 0usize;
        let mut woke_at: Option<Instant> = None;
        let mut entered = Some(entered_tx);
        ed.run_with(&stop, |_ed, _dt, fds| {
            steps += 1;
            fds.push(child_fd);
            if steps == 1 {
                if let Some(tx) = entered.take() {
                    let _ = tx.send(());
                }
            } else {
                woke_at = Some(Instant::now());
                let mut buf = [0u8; 4];
                let _ = child_rx.read(&mut buf);
                stop.store(true, Ordering::Release);
            }
            false
        })
        .expect("run_with");

        let sent_at = wrote_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("writer sent");
        let woke_at = woke_at.expect("second step must fire after child fd wake");
        let latency = woke_at.saturating_duration_since(sent_at);
        assert!(
            latency < Duration::from_millis(12),
            "coalescing loop must break immediately on child fd wake (latency {latency:?}, expected < 12ms vs 16.7ms frame period)"
        );
        let _ = writer.join();
    }

    #[test]
    fn function_paging_and_insert_keys_roundtrip_native_and_host() {
        #[derive(Default)]
        struct KeySinkView {
            seen: Vec<(Key, Mods)>,
        }
        impl View for KeySinkView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                for kp in ui.keys() {
                    self.seen.push((kp.key, kp.mods));
                }
                block(100.0, 40.0)
            }
            fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
                matches!(
                    key,
                    Key::PageUp | Key::PageDown | Key::Insert | Key::F(1..=12)
                )
            }
        }

        let mut ed = open_ed(200, 100, 1.0, KeySinkView::default());
        assert!(ed.driver().view_claims_any_key());
        let claims = ed.driver().key_claims();
        let shift_native = NativeMods {
            shift: true,
            ..NativeMods::default()
        };
        for expected in [
            NativeKey::PageUp,
            NativeKey::PageDown,
            NativeKey::Insert,
            NativeKey::F(1),
            NativeKey::F(10),
            NativeKey::F(12),
        ] {
            assert!(
                claims.shortcuts.contains(&(expected, shift_native)),
                "key_claims must include {expected:?} with Shift"
            );
        }

        // Round-trip via NativeEvent::KeyDown.
        let mut expected_native = vec![
            (NativeKey::PageUp, Key::PageUp),
            (NativeKey::PageDown, Key::PageDown),
            (NativeKey::Insert, Key::Insert),
        ];
        for n in 1u8..=12 {
            expected_native.push((NativeKey::F(n), Key::F(n)));
        }
        for &(nk, k) in &expected_native {
            ed.driver_mut().view_mut().seen.clear();
            key_down(&mut ed, nk, "", shift_native);
            assert!(ed.tick(1.0 / 60.0).expect("native key tick"));
            assert_eq!(
                ed.driver().view().seen,
                vec![(
                    k,
                    Mods {
                        shift: true,
                        ..Mods::default()
                    }
                )],
                "NativeKey {nk:?} must arrive as {k:?}"
            );
        }

        // Round-trip via host-dispatched VST3-style HostKeyEvent.
        use moose_core::{HostKeyEvent, HostKeyModifiers, HostVirtualKey as V};
        let host_pairs = [
            (V::PageUp, Key::PageUp),
            (V::PageDown, Key::PageDown),
            (V::Insert, Key::Insert),
            (V::F1, Key::F(1)),
            (V::F2, Key::F(2)),
            (V::F3, Key::F(3)),
            (V::F4, Key::F(4)),
            (V::F5, Key::F(5)),
            (V::F6, Key::F(6)),
            (V::F7, Key::F(7)),
            (V::F8, Key::F(8)),
            (V::F9, Key::F(9)),
            (V::F10, Key::F(10)),
            (V::F11, Key::F(11)),
            (V::F12, Key::F(12)),
        ];
        for (vk, k) in host_pairs {
            ed.driver_mut().view_mut().seen.clear();
            let consumed = ed.handle_host_key(HostKeyEvent {
                character: None,
                virtual_key: Some(vk),
                modifiers: HostKeyModifiers::default(),
                pressed: true,
            });
            assert!(consumed, "host key {vk:?} must be claimed");
            assert!(ed.tick(1.0 / 60.0).expect("host key tick"));
            assert_eq!(ed.driver().view().seen, vec![(k, Mods::default())]);
        }
        ed.close();
    }

    #[test]
    fn on_demand_clipboard_request_delivers_non_empty_and_empty_responses() {
        #[derive(Default)]
        struct ClipMenuView {
            ask_now: bool,
            responses: Vec<Option<String>>,
        }
        impl View for ClipMenuView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if let Some(resp) = ui.take_clipboard_response() {
                    self.responses.push(resp);
                }
                if std::mem::take(&mut self.ask_now) {
                    ui.request_clipboard();
                }
                block(120.0, 60.0)
            }
        }

        let mut ed = open_ed(160, 80, 1.0, ClipMenuView::default());

        // 1. Fresh headless window has an empty (`None`) clipboard: request still delivers
        // `Some(None)` on the next tick so callers do not wait indefinitely.
        ed.driver_mut().view_mut().ask_now = true;
        ed.driver_mut().mark_dirty();
        assert!(ed.tick(1.0 / 60.0).expect("empty request frame"));
        assert!(
            ed.driver().wants_frame(),
            "empty clipboard response must still wake the next frame"
        );
        assert!(ed.tick(1.0 / 60.0).expect("empty delivery frame"));
        assert_eq!(ed.driver().view().responses, vec![None]);

        // 2. Populated clipboard delivers text without any Ctrl/Cmd+V key press.
        ed.window_mut().clipboard_set("patch-json-payload");
        ed.driver_mut().view_mut().ask_now = true;
        ed.driver_mut().mark_dirty();
        assert!(ed.tick(1.0 / 60.0).expect("request frame"));
        assert!(
            ed.driver().wants_frame(),
            "clipboard response must wake the next frame immediately"
        );
        assert!(ed.tick(1.0 / 60.0).expect("delivery frame"));
        assert_eq!(
            ed.driver().view().responses,
            vec![None, Some("patch-json-payload".to_owned())]
        );
        ed.close();
    }

    #[test]
    fn view_on_close_requested_can_veto_and_allow_close() {
        #[derive(Default)]
        struct DirtyCloseView {
            dirty: bool,
            prompt_open: bool,
            close_attempts: usize,
            builds: usize,
        }
        impl View for DirtyCloseView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                self.builds += 1;
                block(120.0, 60.0)
            }
            fn on_close_requested(&mut self) -> bool {
                self.close_attempts += 1;
                if self.dirty {
                    self.prompt_open = true;
                    false
                } else {
                    true
                }
            }
        }

        let mut ed = open_ed(
            160,
            80,
            1.0,
            DirtyCloseView {
                dirty: true,
                ..DirtyCloseView::default()
            },
        );
        let builds_before = ed.driver().view().builds;
        ed.handle_event(NativeEvent::CloseRequested)
            .expect("vetoed close");
        assert!(
            !ed.close_requested(),
            "returning false from on_close_requested must veto close"
        );
        assert!(ed.driver().view().prompt_open);
        assert_eq!(ed.driver().view().close_attempts, 1);
        assert!(
            ed.tick(1.0 / 60.0).expect("render confirm prompt"),
            "vetoed close must mark driver dirty so confirmation prompt renders"
        );
        assert!(ed.driver().view().builds > builds_before);

        // Once document is clean (or user confirmed), CloseRequested succeeds.
        ed.driver_mut().view_mut().dirty = false;
        ed.handle_event(NativeEvent::CloseRequested)
            .expect("allowed close");
        assert!(ed.close_requested());
        assert_eq!(ed.driver().view().close_attempts, 2);
        ed.close();
    }

    #[test]
    fn win32_gpu_submit_error_records_submit_failed_before_detach_and_benign_fallback_skips_failure()
     {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
        };
        use std::sync::atomic::{AtomicU64, Ordering};

        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-win32-gpu-err-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let sample_info = |id: &str| SessionInfo {
            plugin_id: id.to_owned(),
            plugin_name: id.to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        };
        let win32_handle = Some(RawSurfaceHandle::Win32 {
            hinstance: 1,
            hwnd: 2,
        });
        let submit_err = GpuSubmitError::Ffi(FfiError::D3d11 {
            call: "IDXGISwapChain::Present",
            hresult: 0x887A_0001u32.cast_signed(),
        });

        // 1. GPU submit failure on Win32 must record `gpu.submit_failed` with the real error
        //    BEFORE detaching the surface, and the detach reason must also carry the error.
        let submit_id = "com.matari.test.win32_gpu_error_order.submit";
        let guard = SessionGuard::begin_in(&dir, sample_info(submit_id));
        let handle = guard.handle();
        let mut ed = open_ed(120, 80, 1.0, EmptyView);
        ed.bind_diagnostics_session(handle.clone());
        ed.test_surface_handle = win32_handle;
        ed.presentation.surface = GpuSurfaceState::Attached;

        let _ = ed.handle_gpu_submit_error(&submit_err, Instant::now());
        assert!(!ed.gpu_surface_attached());

        let snap = handle.snapshot();
        let gpu_crumbs: Vec<_> = snap
            .breadcrumbs
            .iter()
            .filter(|b| b.milestone.starts_with("gpu_failure:"))
            .collect();
        assert!(
            gpu_crumbs.len() >= 2,
            "expected submit_failed + surface_detached breadcrumbs, got {gpu_crumbs:?}"
        );
        assert_eq!(
            gpu_crumbs[0].milestone, "gpu_failure:gpu.submit_failed",
            "first GPU failure breadcrumb must be gpu.submit_failed, not surface_detached"
        );
        assert!(
            gpu_crumbs[0].detail.contains("IDXGISwapChain::Present"),
            "gpu.submit_failed detail must retain original error: {}",
            gpu_crumbs[0].detail
        );
        let detach_crumb = gpu_crumbs
            .iter()
            .find(|b| b.milestone == "gpu_failure:gpu.surface_detached")
            .expect("surface_detached breadcrumb");
        assert!(
            detach_crumb.detail.contains("IDXGISwapChain::Present")
                && detach_crumb.detail != "win32_cpu_fallback",
            "surface_detached detail must retain underlying error: {}",
            detach_crumb.detail
        );
        let sw_crumb = snap
            .breadcrumbs
            .iter()
            .find(|b| b.milestone == "software_render:runtime.surface_detached")
            .expect("software_render breadcrumb");
        assert!(
            sw_crumb.detail.contains("IDXGISwapChain::Present"),
            "software_render detach detail must retain underlying error: {}",
            sw_crumb.detail
        );

        drop(ed);
        drop(guard);
        let pending: Vec<_> = take_pending_crash_reports_in(&dir, submit_id)
            .into_iter()
            .filter(|p| p.report.kind == ReportKind::GpuFailure)
            .collect();
        let submit_reports: Vec<_> = pending
            .iter()
            .filter(|p| p.report.last_milestone == "gpu_failure:gpu.submit_failed")
            .collect();
        assert_eq!(
            submit_reports.len(),
            1,
            "expected 1 deduplicated gpu.submit_failed incident, got {pending:?}"
        );
        assert!(
            pending
                .iter()
                .all(|p| p.report.last_milestone != "gpu_failure:runtime.submit_failed"),
            "must not emit redundant runtime.submit_failed after gpu.submit_failed"
        );
        let gpu_err = submit_reports[0]
            .report
            .gpu_error
            .as_ref()
            .expect("structured gpu_error populated on submit_failed");
        assert_eq!(gpu_err.api_call, "IDXGISwapChain::Present");
        assert_eq!(gpu_err.code, -2_005_270_527);
        assert!(
            submit_reports[0]
                .report
                .breadcrumbs
                .iter()
                .any(|b| b.milestone == "gpu_failure:gpu.submit_failed"
                    && b.detail.contains("IDXGISwapChain::Present")),
            "emitted GPU incident must preserve original submit error: {:?}",
            submit_reports[0].report.breadcrumbs
        );

        // 2. Benign non-failure Win32 CPU fallback detach (e.g. scene encode fallback on Expose)
        //    must detach for GDI visibility WITHOUT emitting a GpuFailure incident or consuming
        //    the per-process GPU incident slot needed by a later real failure.
        let benign_id = "com.matari.test.win32_gpu_error_order.benign";
        let benign_guard = SessionGuard::begin_in(&dir, sample_info(benign_id));
        let benign_handle = benign_guard.handle();
        let mut benign_ed = open_ed(120, 80, 1.0, EmptyView);
        benign_ed.bind_diagnostics_session(benign_handle.clone());
        benign_ed.allow_cpu_fallback = true;
        benign_ed.presentation.policy = GpuPolicy::Auto;
        benign_ed.test_surface_handle = win32_handle;
        benign_ed.presentation.surface = GpuSurfaceState::Attached;
        benign_ed.enter_cpu_fallback(FallbackCause::Encode(Fallback::Images), 1, "encode: Images");
        benign_ed
            .present_expose()
            .expect("benign Win32 expose fallback must succeed");
        assert!(!benign_ed.gpu_surface_attached());
        assert!(benign_ed.presentation.surface.needs_reattach());

        let benign_snap = benign_handle.snapshot();
        assert!(
            benign_snap
                .breadcrumbs
                .iter()
                .all(|b| !b.milestone.starts_with("gpu_failure:")),
            "benign Win32 CPU fallback detach must not record gpu_failure breadcrumbs: {:?}",
            benign_snap.breadcrumbs
        );
        assert!(
            benign_snap
                .breadcrumbs
                .iter()
                .all(|b| b.milestone != "software_render:runtime.surface_detached"),
            "benign Win32 CPU fallback detach must not record software_render breadcrumb: {:?}",
            benign_snap.breadcrumbs
        );
        let premature: Vec<_> = take_pending_crash_reports_in(&dir, benign_id)
            .into_iter()
            .filter(|p| p.report.kind == ReportKind::GpuFailure)
            .collect();
        assert!(
            premature.is_empty(),
            "benign Win32 CPU fallback detach must not emit a GpuFailure incident"
        );

        // A later real GPU submit error in the same session still emits its GpuFailure incident.
        benign_ed.presentation.surface = GpuSurfaceState::Attached;
        let _ = benign_ed.handle_gpu_submit_error(&submit_err, Instant::now());
        drop(benign_ed);
        drop(benign_guard);
        let after_real: Vec<_> = take_pending_crash_reports_in(&dir, benign_id)
            .into_iter()
            .filter(|p| p.report.kind == ReportKind::GpuFailure)
            .collect();
        assert_eq!(
            after_real
                .iter()
                .filter(|p| p.report.last_milestone == "gpu_failure:gpu.submit_failed")
                .count(),
            1
        );
    }

    #[test]
    fn draw_gpu_frame_needs_full_frame_retries_once_and_bounds_repeat() {
        struct PartialDamageView {
            bridge: Bridge,
        }
        impl View for PartialDamageView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let v = self.bridge.get_param(0);
                let fill = if v > 0.5 {
                    Color::from_rgb8(210, 90, 48)
                } else {
                    Color::from_rgb8(48, 120, 210)
                };
                col([block(24.0, 24.0).fill(fill), spacer().h(96.0)]).pad(8.0)
            }
            fn changed(&mut self) -> bool {
                self.bridge.take_dirty()
            }
        }

        let ok_receipt = |viewport| GpuSubmitReceipt {
            backend: GpuActiveBackend::Vulkan,
            hardware_dispatched: true,
            frame_index: 1,
            primitive_count: 1,
            style_count: 1,
            uploaded_bytes: 0,
            viewport,
            command_count: 1,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: u64::from(viewport[0]) * u64::from(viewport[1]),
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Shown,
        };

        let bridge = Bridge::new(1, 0);
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            200,
            120,
            1.0,
            "NeedsFullFrameRetry",
            PartialDamageView {
                bridge: bridge.clone(),
            },
        )
        .expect("open");
        ed.allow_cpu_fallback = true;
        ed.set_present_config(Some(PresentConfig::default()));
        assert!(ed.tick(1.0 / 60.0).expect("initial tick"));

        // Prepare a small partial-damage update without forcing a full frame.
        let prepare_partial_damage = |ed: &mut MorfEditor<PartialDamageView>, v: f32| {
            bridge.set_param(0, v);
            assert!(ed.driver.advance(1.0 / 60.0).is_some());
            ed.renderer.prepare_scaled(
                ed.driver.ui().scene(),
                ed.eff_scale,
                ed.phys_width,
                ed.phys_height,
            );
            ed.presentation.gpu_state = GpuState::Active;
        };

        // 1. NeedsFullFrame on an incremental tile frame runs assemble-and-submit exactly twice:
        //    attempt 0 submits Tiles (clear_color = None), attempt 1 re-encodes and submits Full.
        prepare_partial_damage(&mut ed, 1.0);
        let passes_before = ed.gpu_encoder().encode_passes();
        let mut seen = Vec::new();
        let drew = ed.draw_gpu_frame_with(ed.eff_scale, |_gpu, frame, _recs, _fx| {
            seen.push((
                frame.damage,
                frame.clear_color.is_some(),
                !frame.prims.is_empty(),
            ));
            if seen.len() == 1 {
                Err(GpuSubmitError::Ffi(FfiError::NeedsFullFrame))
            } else {
                Ok(ok_receipt(frame.viewport))
            }
        });
        assert!(drew, "retry with FrameDamage::Full must succeed");
        assert_eq!(
            seen.len(),
            2,
            "NeedsFullFrame must trigger exactly two submit attempts"
        );
        assert!(
            matches!(seen[0].0, FrameDamage::Tiles { .. }) && !seen[0].1,
            "attempt 0 must be incremental tile damage without clear_color: {:?}",
            seen[0]
        );
        assert_eq!(seen[1], (FrameDamage::Full, true, true));
        assert_eq!(ed.gpu_encoder().encode_passes(), passes_before + 2);
        assert!(ed.last_gpu_receipt.is_some_and(|r| r.hardware_dispatched));

        // 2. Repeated NeedsFullFrame must NOT infinite-loop: stops after the single full retry.
        prepare_partial_damage(&mut ed, 0.0);
        let submit_fails_before = ed.fallback_counts().submit_failed;
        let mut repeat_seen = Vec::new();
        let drew_repeat = ed.draw_gpu_frame_with(ed.eff_scale, |_gpu, frame, _recs, _fx| {
            repeat_seen.push(frame.damage);
            Err(GpuSubmitError::Ffi(FfiError::NeedsFullFrame))
        });
        assert!(!drew_repeat, "repeated NeedsFullFrame must report failure");
        assert_eq!(
            repeat_seen.len(),
            2,
            "repeated NeedsFullFrame must terminate after 2 attempts"
        );
        assert!(matches!(repeat_seen[0], FrameDamage::Tiles { .. }));
        assert_eq!(repeat_seen[1], FrameDamage::Full);
        assert_eq!(ed.fallback_counts().submit_failed, submit_fails_before + 1);
        ed.close();
    }

    #[test]
    fn ime_to_logical_rect_scales_by_zoom_and_guards_non_finite() {
        let base = Some((Vec2::new(40.0, 20.0), Size::new(2.0, 16.0)));
        assert_eq!(
            ime_to_logical_rect(base, 1.0),
            Some(morf_os::LogicalRect::new(40.0, 20.0, 2.0, 16.0))
        );
        assert_eq!(
            ime_to_logical_rect(base, 2.0),
            Some(morf_os::LogicalRect::new(80.0, 40.0, 4.0, 32.0))
        );
        assert_eq!(
            ime_to_logical_rect(base, 1.5),
            Some(morf_os::LogicalRect::new(60.0, 30.0, 3.0, 24.0))
        );
        assert_eq!(ime_to_logical_rect(None, 2.0), None);
        assert_eq!(
            ime_to_logical_rect(Some((Vec2::new(f32::NAN, 10.0), Size::new(2.0, 16.0))), 1.0),
            None
        );
    }

    #[test]
    fn editor_sync_frame_os_dedups_scales_and_clears_ime_cursor_rect() {
        use morf::prelude::{A11y, block, col};

        struct ImeView {
            caret: Rc<RefCell<Option<Rect>>>,
        }
        impl View for ImeView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if ui.focused("field")
                    && let Some(r) = *self.caret.borrow()
                {
                    ui.set_ime_local_rect("field", r);
                }
                col([
                    block(160.0, 28.0)
                        .control(A11y::new("Field", "textbox"))
                        .id("field"),
                    block(80.0, 28.0)
                        .control(A11y::new("Button", "button"))
                        .id("btn"),
                ])
            }
        }

        // 1. 100% OS DPI (scale = 1.0), 100% -> 200% user UI zoom.
        let caret = Rc::new(RefCell::new(Some(Rect {
            x: 40.0,
            y: 4.0,
            w: 2.0,
            h: 16.0,
        })));
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            160,
            1.0,
            "ime-sync-1x",
            ImeView {
                caret: Rc::clone(&caret),
            },
        )
        .expect("open 1x");
        ed.tick(0.016).expect("initial tick");
        assert_eq!(ed.last_ime_rect, None);
        assert_eq!(ed.ime_rect_updates, 0);

        // Focus textbox -> publishes 1x logical caret rect once.
        ed.driver.ui_mut().focus("field");
        ed.driver.mark_dirty();
        ed.tick(0.016).expect("focus tick");
        assert_eq!(
            ed.last_ime_rect,
            Some(morf_os::LogicalRect::new(40.0, 4.0, 2.0, 16.0))
        );
        assert_eq!(ed.ime_rect_updates, 1);

        // Identical caret on subsequent frames is deduplicated (zero OS FFI spam).
        ed.driver.mark_dirty();
        ed.tick(0.016).expect("unchanged tick");
        assert_eq!(ed.ime_rect_updates, 1);

        // Moving caret updates the OS rect once.
        *caret.borrow_mut() = Some(Rect {
            x: 72.0,
            y: 4.0,
            w: 2.0,
            h: 16.0,
        });
        ed.driver.mark_dirty();
        ed.tick(0.016).expect("moved caret tick");
        assert_eq!(
            ed.last_ime_rect,
            Some(morf_os::LogicalRect::new(72.0, 4.0, 2.0, 16.0))
        );
        assert_eq!(ed.ime_rect_updates, 2);

        // 200% user UI zoom (`eff_scale = 2.0`, `zoom = 2.0`) scales UI layout rect into OS logical
        // window points (`2x`).
        ed.set_user_scale_override(Some(2.0));
        ed.tick(0.016).expect("200% zoom tick");
        assert!((ed.eff_scale - 2.0).abs() < 1e-4);
        assert_eq!(
            ed.last_ime_rect,
            Some(morf_os::LogicalRect::new(144.0, 8.0, 4.0, 32.0))
        );
        assert_eq!(ed.ime_rect_updates, 3);

        // OS DPI monitor change (`1.0 -> 2.0`) keeps the logical rect identical, yet MUST re-emit
        // `set_ime_cursor_rect` so DPI-multiplying backends (X11/Win32) update physical coordinates.
        ed.window_mut().push_event(NativeEvent::ScaleChanged(2.0));
        ed.tick(0.016).expect("dpi scale change tick");
        assert!((ed.scale - 2.0).abs() < 1e-6);
        assert_eq!(
            ed.last_ime_rect,
            Some(morf_os::LogicalRect::new(144.0, 8.0, 4.0, 32.0))
        );
        assert_eq!(ed.ime_rect_updates, 4);
        // Subsequent tick at the same DPI is deduplicated again.
        ed.driver.mark_dirty();
        ed.tick(0.016).expect("post-dpi unchanged tick");
        assert_eq!(ed.ime_rect_updates, 4);

        // Blur clears IME cursor rect once and deduplicates subsequent frames.
        ed.driver.ui_mut().blur();
        ed.driver.mark_dirty();
        ed.tick(0.016).expect("blur tick");
        assert_eq!(ed.last_ime_rect, None);
        assert_eq!(ed.ime_rect_updates, 5);
        ed.driver.mark_dirty();
        ed.tick(0.016).expect("still blurred tick");
        assert_eq!(ed.ime_rect_updates, 5);
        ed.close();

        // 2. 200% OS DPI (scale = 2.0, zoom = 1.0, eff_scale = 2.0): LogicalRect stays in logical
        //    window points (`1x` UI coords) because X11/Win32 multiply by OS DPI internally while
        //    Wayland/AppKit consume logical surface/view points directly.
        let caret_hidpi = Rc::new(RefCell::new(Some(Rect {
            x: 40.0,
            y: 4.0,
            w: 2.0,
            h: 16.0,
        })));
        let mut ed_hidpi = MorfEditor::open(
            ParentWindow::Headless,
            320,
            160,
            2.0,
            "ime-sync-hidpi",
            ImeView {
                caret: Rc::clone(&caret_hidpi),
            },
        )
        .expect("open 2x dpi");
        ed_hidpi.tick(0.016).expect("hidpi initial tick");
        ed_hidpi.driver.ui_mut().focus("field");
        ed_hidpi.driver.mark_dirty();
        ed_hidpi.tick(0.016).expect("hidpi focus tick");
        assert!((ed_hidpi.eff_scale - 2.0).abs() < 1e-4);
        assert_eq!(
            ed_hidpi.last_ime_rect,
            Some(morf_os::LogicalRect::new(40.0, 4.0, 2.0, 16.0))
        );
        assert_eq!(ed_hidpi.ime_rect_updates, 1);
        ed_hidpi.close();
    }

    #[test]
    fn poll_events_suspends_ui_probe_while_handle_event_stays_watched() {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        use moose_core::diagnostics::{
            HangProbe, ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
        };
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-poll-probe-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let sample_info = |id: &str| SessionInfo {
            plugin_id: id.to_owned(),
            plugin_name: id.to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        };

        // 1. A modal block inside `poll_events` past the probe threshold must report zero
        //    `ui.frame` hangs because `ui_probe` is suspended across OS event polling.
        let poll_id = "com.matari.test.poll_events_probe.modal_poll";
        let poll_guard = SessionGuard::begin_in(&dir, sample_info(poll_id));
        let poll_handle = poll_guard.handle();
        let mut poll_ed = open_ed(120, 80, 1.0, EmptyView);
        poll_ed.bind_diagnostics_session(poll_handle.clone());
        poll_ed.ui_probe = HangProbe::new_for_session("ui.frame", 400, &poll_handle);

        poll_ed
            .tick_with_poll(0.016, |_window, _events| {
                std::thread::sleep(Duration::from_millis(2000));
            })
            .expect("modal poll tick must succeed");
        drop(poll_ed);
        drop(poll_guard);

        let poll_hangs: Vec<_> = take_pending_crash_reports_in(&dir, poll_id)
            .into_iter()
            .filter(|p| p.report.kind == ReportKind::Hang)
            .collect();
        assert!(
            poll_hangs.is_empty(),
            "blocked poll_events must not emit a ui.frame hang report, got {poll_hangs:?}"
        );

        // 2. A block inside `handle_event` after `poll_events` returns MUST still report a
        //    `ui.frame` hang because suspension ends strictly before event dispatch.
        let handle_id = "com.matari.test.poll_events_probe.blocked_handle";
        let handle_guard = SessionGuard::begin_in(&dir, sample_info(handle_id));
        let handle_session = handle_guard.handle();
        let mut handle_ed = open_ed(120, 80, 1.0, EmptyView);
        handle_ed.bind_diagnostics_session(handle_session.clone());
        handle_ed.ui_probe = HangProbe::new_for_session("ui.frame", 400, &handle_session);

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        handle_ed.on_unsolicited_scale_changed(move |_scale, _size| {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(6));
            true
        });

        let watch_dir = dir.clone();
        let watcher = std::thread::spawn(move || {
            let _ = entered_rx.recv_timeout(Duration::from_secs(2));
            let deadline = Instant::now() + Duration::from_secs(6);
            let mut hangs = Vec::new();
            while Instant::now() < deadline {
                hangs.extend(
                    take_pending_crash_reports_in(&watch_dir, handle_id)
                        .into_iter()
                        .filter(|p| p.report.kind == ReportKind::Hang),
                );
                if !hangs.is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = release_tx.send(());
            hangs
        });

        handle_ed
            .tick_with_poll(0.016, |_window, events| {
                events.push(NativeEvent::ScaleChanged(2.0));
            })
            .expect("blocked handle_event tick must finish once released");
        let handle_hangs = watcher.join().expect("watcher thread panicked");
        drop(handle_ed);
        drop(handle_guard);

        assert!(
            !handle_hangs.is_empty(),
            "blocked handle_event must still emit a ui.frame hang report"
        );
        assert_eq!(handle_hangs[0].report.last_milestone, "hang:ui.frame");
    }

    #[test]
    fn benign_win32_detach_skips_software_render_and_display_info_overwrite() {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        use moose_core::diagnostics::{SessionGuard, SessionInfo};
        use std::sync::atomic::{AtomicU64, Ordering};

        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-benign-detach-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let sample_info = |id: &str| SessionInfo {
            plugin_id: id.to_owned(),
            plugin_name: id.to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        };
        let win32_handle = Some(RawSurfaceHandle::Win32 {
            hinstance: 1,
            hwnd: 2,
        });

        // 1. Benign recoverable per-frame fallback (`failure_reason == None`, `!gpu_force_cpu`):
        //    detaches the Win32 swapchain for GDI visibility and schedules reattach, WITHOUT
        //    overwriting display info to `"Software"` or recording `software_render`.
        let benign_id = "com.matari.test.benign_detach.transient";
        let benign_guard = SessionGuard::begin_in(&dir, sample_info(benign_id));
        let benign_handle = benign_guard.handle();
        benign_handle.record_display_info("BitBltDiscard", 60, 100);
        let mut benign_ed = open_ed(120, 80, 1.0, EmptyView);
        benign_ed.bind_diagnostics_session(benign_handle.clone());
        benign_ed.test_surface_handle = win32_handle;
        benign_ed.presentation.surface = GpuSurfaceState::Attached;
        benign_ed.presentation.policy = GpuPolicy::Auto;
        benign_ed.enter_cpu_fallback(FallbackCause::Encode(Fallback::Images), 1, "encode: Images");
        benign_ed
            .present_expose()
            .expect("benign expose fallback must succeed");

        assert!(!benign_ed.gpu_surface_attached());
        assert!(benign_ed.presentation.surface.needs_reattach());
        let benign_snap = benign_handle.snapshot();
        assert_eq!(
            benign_snap.swapchain_mode, "BitBltDiscard",
            "benign None detach must not overwrite display info to Software"
        );
        assert!(
            benign_snap
                .breadcrumbs
                .iter()
                .all(|b| b.milestone != "software_render:runtime.surface_detached"),
            "benign None detach must not record software_render breadcrumb: {:?}",
            benign_snap.breadcrumbs
        );
        assert!(
            benign_snap
                .breadcrumbs
                .iter()
                // Tests running beside this one can leave their own `gpu_failure` breadcrumbs here.
                .all(|b| b.milestone != "gpu_failure:gpu.surface_detached"),
            "benign None detach must not record gpu_failure breadcrumb: {:?}",
            benign_snap.breadcrumbs
        );
        drop(benign_ed);
        drop(benign_guard);

        // 2. Permanent CPU-forced detach (`failure_reason == None`, `gpu_force_cpu == true`):
        //    MUST still overwrite display info to `"Software"` and record `software_render`.
        let forced_id = "com.matari.test.benign_detach.force_cpu";
        let forced_guard = SessionGuard::begin_in(&dir, sample_info(forced_id));
        let forced_handle = forced_guard.handle();
        forced_handle.record_display_info("BitBltDiscard", 60, 100);
        let mut forced_ed = open_ed(120, 80, 1.0, EmptyView);
        forced_ed.bind_diagnostics_session(forced_handle.clone());
        forced_ed.test_surface_handle = win32_handle;
        forced_ed.presentation.surface = GpuSurfaceState::Attached;
        forced_ed.presentation.policy = GpuPolicy::ForcedCpu;
        forced_ed.detach_gpu_surface_for_cpu_fallback(None);

        assert!(!forced_ed.gpu_surface_attached());
        let forced_snap = forced_handle.snapshot();
        assert_eq!(
            forced_snap.swapchain_mode, "Software",
            "gpu_force_cpu detach must record Software display info"
        );
        assert!(
            forced_snap
                .breadcrumbs
                .iter()
                .any(|b| b.milestone == "software_render:runtime.surface_detached"),
            "gpu_force_cpu detach must record software_render breadcrumb: {:?}",
            forced_snap.breadcrumbs
        );
        drop(forced_ed);
        drop(forced_guard);

        // 3. Real GPU failure detach (`failure_reason == Some(reason)`):
        //    MUST record `gpu_failure`, overwrite display info to `"Software"`, and record
        //    `software_render` with the failure detail.
        let fail_id = "com.matari.test.benign_detach.failure";
        let fail_guard = SessionGuard::begin_in(&dir, sample_info(fail_id));
        let fail_handle = fail_guard.handle();
        fail_handle.record_display_info("FlipDiscard", 120, 100);
        let mut fail_ed = open_ed(120, 80, 1.0, EmptyView);
        fail_ed.bind_diagnostics_session(fail_handle.clone());
        fail_ed.test_surface_handle = win32_handle;
        fail_ed.presentation.surface = GpuSurfaceState::Attached;
        fail_ed.presentation.policy = GpuPolicy::Auto;
        fail_ed.detach_gpu_surface_for_cpu_fallback(Some("swapchain present failed"));

        assert!(!fail_ed.gpu_surface_attached());
        let fail_snap = fail_handle.snapshot();
        assert_eq!(
            fail_snap.swapchain_mode, "Software",
            "failure detach must record Software display info"
        );
        assert!(
            fail_snap
                .breadcrumbs
                .iter()
                .any(|b| b.milestone == "gpu_failure:gpu.surface_detached"
                    && b.detail.contains("swapchain present failed")),
            "failure detach must record gpu_failure breadcrumb: {:?}",
            fail_snap.breadcrumbs
        );
        assert!(
            fail_snap.breadcrumbs.iter().any(|b| b.milestone
                == "software_render:runtime.surface_detached"
                && b.detail.contains("swapchain present failed")),
            "failure detach must record software_render breadcrumb: {:?}",
            fail_snap.breadcrumbs
        );
        drop(fail_ed);
        drop(fail_guard);
    }

    #[test]
    fn zero_size_viewport_returns_early_without_detaching_gpu_surface() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0)
            }
        }

        let mut ed = open_ed(120, 80, 1.0, EmptyView);
        ed.test_surface_handle = Some(RawSurfaceHandle::Win32 {
            hinstance: 1,
            hwnd: 2,
        });
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.policy = GpuPolicy::Auto;
        ed.presentation.gpu_state = GpuState::Active;
        ed.phys_width = 0;
        ed.phys_height = 0;

        ed.present_expose()
            .expect("zero-size present_expose must return Ok(())");
        assert!(
            ed.gpu_surface_attached(),
            "zero-size present_expose must not detach a healthy swapchain"
        );
        assert!(
            ed.presentation.needs_full_gpu_frame(),
            "zero-size present_expose must schedule a full frame once non-zero"
        );

        ed.presentation.gpu_state = GpuState::Active;
        ed.driver.mark_dirty();
        let presented = ed
            .tick(0.016)
            .expect("zero-size tick must return Ok(false) without PresentFailed");
        assert!(!presented);
        assert!(
            ed.gpu_surface_attached(),
            "zero-size tick must not detach a healthy swapchain"
        );
        assert!(
            ed.presentation.needs_full_gpu_frame(),
            "zero-size tick must schedule a full frame once non-zero"
        );
        ed.close();
    }

    #[test]
    fn color_ramps_fallback_fingerprint_includes_push_layer_gradient_mask() {
        use morf::geometry::Point;
        use morf::geometry::vector::{ColorStop, Gradient, Paint};

        let make_scene = |end_rgba: [f32; 4]| {
            let mask = Paint::Gradient(Gradient::Linear {
                start: Point::new(0.0, 0.0),
                end: Point::new(100.0, 0.0),
                stops: vec![
                    ColorStop {
                        offset: 0.0,
                        rgba: [1.0, 1.0, 1.0, 1.0],
                    },
                    ColorStop {
                        offset: 1.0,
                        rgba: end_rgba,
                    },
                ]
                .into(),
            });
            morf::ResolvedScene {
                commands: vec![
                    morf::PaintCmd::PushLayer {
                        bounds: morf::Rect {
                            x: 0.0,
                            y: 0.0,
                            w: 100.0,
                            h: 100.0,
                        },
                        opacity: 1.0,
                        blend: morf::BlendMode::SrcOver,
                        mask: Some(mask),
                        effects: morf::EffectChain::default(),
                    },
                    morf::PaintCmd::PopLayer,
                ],
                node_count: 1,
                keyed: Vec::new(),
                groups: Vec::new(),
            }
        };

        let scene_a = make_scene([1.0, 1.0, 1.0, 0.0]);
        let scene_b = make_scene([0.2, 0.4, 0.6, 0.5]);
        assert_ne!(
            fallback_fingerprint(&scene_a, crate::gpu_encode::Fallback::ColorRamps),
            fallback_fingerprint(&scene_b, crate::gpu_encode::Fallback::ColorRamps),
            "PushLayer gradient mask stop changes must invalidate Fallback::ColorRamps fingerprint"
        );
    }

    #[test]
    fn stationary_modifier_keys_and_focus_loss_sync_driver_mods() {
        struct StationaryModsView {
            animate: bool,
            seen_mods: Vec<Mods>,
            clicks: u32,
        }
        impl View for StationaryModsView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                self.seen_mods.push(ui.mods());
                let _ = ui.hovered("knob");
                if ui.clicked("knob") {
                    self.clicks += 1;
                }
                block(200.0, 120.0).id("knob")
            }
            fn wants_frame(&self) -> bool {
                self.animate
            }
            fn hover_only_on_target_change(&self, _ui: &Ui) -> bool {
                true
            }
        }

        let mut ed = open_ed(
            200,
            120,
            1.0,
            StationaryModsView {
                animate: false,
                seen_mods: Vec::new(),
                clicks: 0,
            },
        );
        let _ = ed.tick(1.0 / 60.0).expect("init tick");

        // Hover at (60, 60) with no modifiers.
        ed.handle_event(NativeEvent::PointerMove(60.0, 60.0, NativeMods::default()))
            .expect("hover");
        let _ = ed.tick(1.0 / 60.0).expect("hover tick");
        assert_eq!(ed.driver().ui().mods(), Mods::default());

        let ctrl_native = NativeMods {
            ctrl: true,
            ..NativeMods::default()
        };
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };

        // 1. Pure modifier KeyDown (`NativeKey::Unknown(VK_CONTROL)`) without moving the mouse.
        ed.driver_mut().view_mut().seen_mods.clear();
        ed.handle_event(NativeEvent::KeyDown {
            key: NativeKey::Unknown(0x11),
            code: None,
            text: String::new(),
            mods: ctrl_native,
            repeat: false,
        })
        .expect("ctrl down");
        let _ = ed.tick(1.0 / 60.0).expect("ctrl down tick");
        assert_eq!(ed.driver().ui().mods(), ctrl);
        assert_eq!(
            ed.driver().view().seen_mods.last(),
            Some(&ctrl),
            "stationary pure-modifier KeyDown must reach the view without mouse motion"
        );
        assert_eq!(ed.driver().view().clicks, 0, "no spurious click");

        // 2. Pure modifier KeyUp without moving the mouse must clear Ctrl immediately.
        ed.driver_mut().view_mut().seen_mods.clear();
        ed.handle_event(NativeEvent::KeyUp {
            key: NativeKey::Unknown(0x11),
            code: None,
            mods: NativeMods::default(),
        })
        .expect("ctrl up");
        let _ = ed.tick(1.0 / 60.0).expect("ctrl up tick");
        assert_eq!(ed.driver().ui().mods(), Mods::default());
        assert_eq!(
            ed.driver().view().seen_mods.last(),
            Some(&Mods::default()),
            "stationary pure-modifier KeyUp must clear mods in the view without mouse motion"
        );

        // 3. Pure modifier KeyPassed (unclaimed modifier key path on X11/Win32/Wayland/macOS).
        ed.driver_mut().view_mut().seen_mods.clear();
        ed.handle_event(NativeEvent::KeyPassed {
            key: NativeKey::Unknown(0xFFE3),
            mods: ctrl_native,
            pressed: true,
            xkb: None,
        })
        .expect("ctrl passed down");
        let _ = ed.tick(1.0 / 60.0).expect("ctrl passed down tick");
        assert_eq!(ed.driver().ui().mods(), ctrl);
        assert_eq!(
            ed.driver().view().seen_mods.last(),
            Some(&ctrl),
            "stationary modifier KeyPassed(pressed=true) must deliver mods to view"
        );

        // 4. Focus loss while Ctrl is held must clear mods cleanly (never leave Ctrl stuck).
        ed.driver_mut().view_mut().seen_mods.clear();
        ed.handle_event(NativeEvent::FocusChanged(false))
            .expect("focus lost");
        let _ = ed.tick(1.0 / 60.0).expect("focus lost tick");
        assert_eq!(
            ed.driver().ui().mods(),
            Mods::default(),
            "FocusChanged(false) must clear driver ui.mods()"
        );
        assert_eq!(ed.input.mods, Mods::default());
        assert_eq!(
            ed.driver().view().seen_mods.last(),
            Some(&Mods::default()),
            "view must observe cleared mods after FocusChanged(false)"
        );

        // 5. Mid-drag stationary modifier toggle + external FocusChanged(false) preserves buttons
        //    and clears stuck modifiers cleanly.
        ed.handle_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            60.0,
            60.0,
            NativeMods::default(),
        ))
        .expect("drag down");
        let _ = ed.tick(1.0 / 60.0).expect("drag down tick");
        ed.handle_event(NativeEvent::KeyPassed {
            key: NativeKey::Unknown(0x11),
            mods: ctrl_native,
            pressed: true,
            xkb: None,
        })
        .expect("drag ctrl down");
        let _ = ed.tick(1.0 / 60.0).expect("drag ctrl tick");
        assert_eq!(ed.driver().ui().mods(), ctrl);
        assert!(!ed.input.buttons.is_empty());

        ed.handle_event(NativeEvent::FocusChanged(false))
            .expect("mid-drag focus lost");
        let _ = ed.tick(1.0 / 60.0).expect("mid-drag focus lost tick");
        assert!(
            !ed.input.buttons.is_empty(),
            "mid-drag FocusChanged(false) must still keep held pointer buttons"
        );
        assert_eq!(
            ed.driver().ui().mods(),
            Mods::default(),
            "mid-drag FocusChanged(false) must clear stuck modifiers in driver"
        );

        // Release drag, hold Ctrl again, then PointerLeave without focus/buttons must clear Ctrl.
        ed.handle_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            60.0,
            60.0,
            NativeMods::default(),
        ))
        .expect("drag up");
        let _ = ed.tick(1.0 / 60.0).expect("drag up tick");
        ed.handle_event(NativeEvent::KeyPassed {
            key: NativeKey::Unknown(0x11),
            mods: ctrl_native,
            pressed: true,
            xkb: None,
        })
        .expect("ctrl before leave");
        let _ = ed.tick(1.0 / 60.0).expect("ctrl before leave tick");
        assert_eq!(ed.driver().ui().mods(), ctrl);
        ed.handle_event(NativeEvent::PointerLeave)
            .expect("pointer leave");
        let _ = ed.tick(1.0 / 60.0).expect("pointer leave tick");
        assert_eq!(
            ed.driver().ui().mods(),
            Mods::default(),
            "PointerLeave without held buttons or keyboard focus must clear modifiers"
        );
        assert_eq!(ed.input.mods, Mods::default());

        ed.close();
    }

    #[test]
    fn cpu_fallback_detaches_win32_metal_and_wayland_surfaces_without_freezing_wayland() {
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0).fill(Color::from_rgb8(42, 130, 210))
            }
        }

        // Win32, Metal, and Wayland all detach on CPU fallback and schedule clean re-attach.
        for handle in [
            RawSurfaceHandle::Win32 {
                hinstance: 1,
                hwnd: 2,
            },
            RawSurfaceHandle::Metal { ns_view: 3 },
            RawSurfaceHandle::Wayland {
                display: 4,
                surface: 5,
            },
        ] {
            let mut ed = open_ed(120, 80, 1.0, SolidView);
            ed.allow_cpu_fallback = true;
            ed.test_surface_handle = Some(handle);
            ed.presentation.surface = GpuSurfaceState::Attached;
            ed.presentation.policy = GpuPolicy::Auto;
            ed.enter_cpu_fallback(FallbackCause::Encode(Fallback::Images), 1, "encode: Images");
            ed.present_expose()
                .expect("CPU fallback expose must detach and present");
            assert!(
                !ed.gpu_surface_attached(),
                "handle {handle:?} must detach before present_cpu"
            );
            assert!(
                ed.presentation.surface.needs_reattach(),
                "handle {handle:?} must mark gpu_surface_needs_reattach"
            );
            assert!(
                ed.pixmap().data().iter().any(|&b| b != 0),
                "handle {handle:?} must actually present CPU pixels instead of freezing"
            );
            ed.close();
        }

        // Xlib stays attached because X11 CPU blits do not conflict with an attached handle.
        let mut xlib_ed = open_ed(120, 80, 1.0, SolidView);
        xlib_ed.test_surface_handle = Some(RawSurfaceHandle::Xlib {
            display: 1,
            window: 2,
        });
        xlib_ed.presentation.surface = GpuSurfaceState::Attached;
        xlib_ed.detach_gpu_surface_for_cpu_fallback(None);
        assert!(xlib_ed.gpu_surface_attached());
        xlib_ed.close();
    }

    #[test]
    fn transient_initial_attach_covers_vulkan_and_d3d11_and_secondary_atlas_oom_steps_down() {
        // Vulkan transient attach codes
        for result in [-3, -1_000_000_000, -1_000_000_001, -1_000_001_004] {
            assert!(
                is_transient_initial_surface_attach_error(&FfiError::Vulkan {
                    call: "vkCreateSwapchainKHR",
                    result,
                }),
                "Vulkan result {result} must arm initial attach retry"
            );
        }
        // D3D11/DXGI transient attach HRESULTs
        for hr in [0x887A_0001u32, 0x887A_0005, 0x887A_0007] {
            assert!(
                is_transient_initial_surface_attach_error(&FfiError::D3d11 {
                    call: "CreateSwapChainForHwnd",
                    hresult: hr as i32,
                }),
                "D3D11 HRESULT 0x{hr:08X} must arm initial attach retry"
            );
        }

        // Startup atlas registration registers ONLY core atlases (`GLYPH_CURVES`, `COLOR_RAMP`),
        // deferring `IMAGES` (16 MiB) and `SHADER_DATA` (4 MiB) until first actual upload.
        let mut startup_seen: Vec<AtlasTextureId> = Vec::new();
        let initial_side = register_default_atlases_with(None, |desc| {
            startup_seen.push(desc.id);
            Ok(())
        })
        .expect("core startup atlases must register");
        assert_eq!(initial_side, crate::images::INITIAL_IMAGE_TEXTURE_SIDE);
        assert_eq!(
            startup_seen,
            vec![AtlasTextureId::GLYPH_CURVES, AtlasTextureId::COLOR_RAMP],
            "startup must defer IMAGES and SHADER_DATA atlases until first use"
        );

        // Lazy IMAGES registration starts at 2048 without storage and steps down to 1024 on OOM.
        let mut seen: Vec<(AtlasTextureId, u32, bool)> = Vec::new();
        let side = register_images_atlas_with(initial_side, false, |desc| {
            seen.push((desc.id, desc.width, desc.storage));
            if desc.width == 2048 {
                return Err(FfiError::OutOfMemory("images oom at 2048"));
            }
            Ok(())
        })
        .expect("lazy IMAGES OOM must step down to 1024");
        assert_eq!(side, crate::images::MIN_IMAGE_TEXTURE_SIDE);
        assert!(
            seen.iter().all(|(_, _, storage)| !storage),
            "lazy IMAGES atlas must not request storage/UAV usage before compute needs it"
        );
        assert_eq!(
            seen.iter().map(|(_, w, _)| *w).collect::<Vec<_>>(),
            vec![2048, 1024]
        );
    }

    #[test]
    fn lazy_image_atlas_starts_at_2048_and_grows_on_demand_for_large_images() {
        struct LargeImageView {
            img: morf::Image,
        }
        impl View for LargeImageView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                morf::prelude::image(self.img.clone())
                    .nine_slice([4.0; 4])
                    .size(120.0, 80.0)
            }
        }
        // 3000x32 nine-slice image exceeds the 2048 initial atlas but fits in 4096.
        let wide = morf::Image::from_rgba(3000, 32, vec![180u8; 3000 * 32 * 4]).expect("wide");
        let mut ed = open_ed(120, 80, 1.0, LargeImageView { img: wide });
        assert_eq!(
            ed.gpu_encoder().images().side(),
            crate::images::INITIAL_IMAGE_TEXTURE_SIDE,
            "editor must open with 2048 initial image atlas, not 8192"
        );
        if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
            // silent-skip-ok: no hardware GPU adapter on this host.
            ed.close();
            return;
        }
        ed.set_present_config(Some(PresentConfig::default()));
        assert!(ed.tick(1.0 / 60.0).expect("grow tick"));
        assert_eq!(
            ed.gpu_encoder().images().side(),
            4096,
            "overflowing 2048 atlas must grow lazily to 4096 and keep GPU rendering"
        );
        assert_eq!(ed.fallback_counts().encode[Fallback::Images.index()], 0);
        assert!(ed.last_gpu_receipt().is_some_and(|r| r.hardware_dispatched));
        ed.close();
    }

    #[test]
    fn handle_host_key_accepts_windows_altgr_characters_and_blocks_plain_ctrl() {
        let mut ed = open_ed(320, 96, 1.0, TextEditView::default());
        let r = ed
            .driver()
            .ui()
            .rect("preset_name")
            .expect("text_input rect");
        assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5));

        let altgr = moose_core::HostKeyModifiers {
            shift: false,
            ctrl: true,
            alt: true,
            command: false,
        };
        for ch in ['@', '€', '{', '['] {
            assert!(
                ed.handle_host_key(moose_core::HostKeyEvent {
                    character: Some(ch),
                    virtual_key: None,
                    modifiers: altgr,
                    pressed: true,
                }),
                "AltGr character {ch:?} must be claimed when a text field is focused"
            );
        }
        let _ = ed.tick(0.016).expect("altgr tick");
        assert_eq!(
            ed.driver().view().value.as_str(),
            "@€{[",
            "AltGr characters must be delivered to text input"
        );

        // Plain Ctrl+q (without Alt) must NOT type 'q' into the text field.
        let plain_ctrl = moose_core::HostKeyModifiers {
            shift: false,
            ctrl: true,
            alt: false,
            command: false,
        };
        let _ = ed.handle_host_key(moose_core::HostKeyEvent {
            character: Some('q'),
            virtual_key: None,
            modifiers: plain_ctrl,
            pressed: true,
        });
        let _ = ed.tick(0.016).expect("ctrl tick");
        assert_eq!(ed.driver().view().value.as_str(), "@€{[");
        ed.close();
    }

    #[test]
    fn handle_host_key_and_native_paste_support_vst3_kcommand_ascii_control_and_shift_insert() {
        let mut ed = open_ed(320, 96, 1.0, TextEditView::default());
        let r = ed
            .driver()
            .ui()
            .rect("preset_name")
            .expect("text_input rect");

        // Unfocused Shift+Insert must NOT be claimed (passes through to DAW).
        let shift_host = moose_core::HostKeyModifiers {
            shift: true,
            ..moose_core::HostKeyModifiers::default()
        };
        assert!(
            !ed.handle_host_key(moose_core::HostKeyEvent {
                character: None,
                virtual_key: Some(moose_core::HostVirtualKey::Insert),
                modifiers: shift_host,
                pressed: true,
            }),
            "unfocused Shift+Insert must stay unclaimed"
        );

        assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5));

        // 1. Ableton Live 10/11 Win VST3 sends Ctrl+V as `kCommandKey` (`command=true, ctrl=false`) + 0x16.
        let kcommand = moose_core::HostKeyModifiers {
            command: true,
            ..moose_core::HostKeyModifiers::default()
        };
        ed.window_mut().clipboard_set("LIVE-");
        assert!(
            ed.handle_host_key(moose_core::HostKeyEvent {
                character: Some('\u{0016}'),
                virtual_key: None,
                modifiers: kcommand,
                pressed: true,
            }),
            "VST3 kCommandKey + 0x16 must be claimed and decoded as Ctrl/Cmd+V"
        );
        assert!(ed.tick(0.016).expect("kcommand 0x16 paste tick"));
        assert_eq!(ed.driver().view().value.as_str(), "LIVE-");

        // 2. VST3 `kCommandKey` + printable `'v'` also pastes cleanly.
        ed.window_mut().clipboard_set("KEY-");
        assert!(ed.handle_host_key(moose_core::HostKeyEvent {
            character: Some('v'),
            virtual_key: None,
            modifiers: kcommand,
            pressed: true,
        }));
        assert!(ed.tick(0.016).expect("kcommand 'v' paste tick"));
        assert_eq!(ed.driver().view().value.as_str(), "LIVE-KEY-");

        // 3. VST3 `kCommandKey` + 0x03 (`Ctrl+C`) copies the focused field back to clipboard.
        ed.window_mut().clipboard_set("");
        assert!(ed.handle_host_key(moose_core::HostKeyEvent {
            character: Some('\u{0003}'),
            virtual_key: None,
            modifiers: kcommand,
            pressed: true,
        }));
        let _ = ed.tick(0.016).expect("kcommand 0x03 copy tick");
        assert_eq!(
            ed.window().clipboard_get().as_deref(),
            Some("LIVE-KEY-"),
            "VST3 kCommandKey + 0x03 must copy focused text"
        );

        // 4. Host-dispatched Shift+Insert pastes clipboard.
        ed.window_mut().clipboard_set("HOST-");
        assert!(ed.handle_host_key(moose_core::HostKeyEvent {
            character: None,
            virtual_key: Some(moose_core::HostVirtualKey::Insert),
            modifiers: shift_host,
            pressed: true,
        }));
        assert!(ed.tick(0.016).expect("host Shift+Insert paste tick"));
        assert_eq!(ed.driver().view().value.as_str(), "LIVE-KEY-HOST-");

        // 5. Native `KeyDown` Shift+Insert pastes clipboard too.
        ed.window_mut().clipboard_set("OK");
        let shift_native = NativeMods {
            shift: true,
            ..NativeMods::default()
        };
        key_down(&mut ed, NativeKey::Insert, "", shift_native);
        assert!(ed.tick(0.016).expect("native Shift+Insert paste tick"));
        assert_eq!(ed.driver().view().value.as_str(), "LIVE-KEY-HOST-OK");

        // 6. On non-macOS, VST3 `kCommandKey` folds into `Mods::ctrl` so `ctrl_only` shortcuts match.
        let mapped = host_key_mods(kcommand);
        if cfg!(target_os = "macos") {
            assert!(mapped.meta && !mapped.ctrl && mapped.command());
        } else {
            assert!(mapped.ctrl && !mapped.meta && mapped.command());
        }
        ed.close();
    }

    #[test]
    fn wayland_set_visible_detaches_on_hide_and_arms_reattach_on_show() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0)
            }
        }
        let mut ed = open_ed(120, 80, 1.0, EmptyView);
        ed.test_surface_handle = Some(RawSurfaceHandle::Wayland {
            display: 11,
            surface: 22,
        });
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.policy = GpuPolicy::Auto;

        ed.set_visible(false);
        assert!(
            !ed.gpu_surface_attached(),
            "hiding a Wayland window must detach its live GPU surface"
        );
        assert!(ed.presentation.surface.needs_reattach());

        ed.presentation.clear_reattach_schedule();
        ed.set_visible(true);
        assert!(
            ed.presentation.surface.needs_reattach(),
            "showing a Wayland window must arm GPU surface reattach"
        );
        assert!(ed.presentation.needs_full_gpu_frame());
        ed.close();
    }

    #[test]
    fn benign_reattach_only_counts_failed_attempts_and_initial_device_failure_arms_retry() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0)
            }
        }

        // 1. Repeated benign CPU-fallback detach/reattach cycles must NOT burn
        //    `gpu_reattach_attempts` or kill GPU rendering after 3 cycles.
        let mut ed = open_ed(120, 80, 1.0, EmptyView);
        ed.test_surface_handle = Some(RawSurfaceHandle::Win32 {
            hinstance: 1,
            hwnd: 2,
        });
        for _ in 0..6 {
            ed.presentation.surface = GpuSurfaceState::Attached;
            ed.detach_gpu_surface_for_cpu_fallback(None);
            assert!(!ed.gpu_surface_attached());
            assert!(ed.presentation.surface.needs_reattach());
            ed.presentation.on_surface_attached();
        }
        assert_eq!(ed.presentation.surface.failed_attempts(), 0);
        assert!(!ed.gpu_forced_cpu_mode());
        ed.close();

        // 2. When a hardware adapter exists but initial device creation transiently returns
        //    ParallelCpu (without user force-CPU or tripped sentinel), editor marks InitFailed
        //    and does NOT permanently force CPU mode.
        let hw_probe = AdapterProbeInfo {
            backend: "vulkan",
            has_hw_adapter: true,
            fingerprint: DriverFingerprint {
                backend: "vulkan".to_owned(),
                vendor_id: 0x10de,
                device_id: 0x2684,
                driver_version: "560.35-v2".to_owned(),
            },
        };
        let ed2 = MorfEditor::open_with_gpu_probe_for_test(
            120,
            80,
            1.0,
            false,
            hw_probe,
            || GpuPresenter::probe_with_filter(&FORCE_CPU_FILTER),
            EmptyView,
        )
        .expect("open transient init failure");
        assert_eq!(ed2.gpu_init_status(), GpuInitStatus::InitFailed);
        assert!(!ed2.gpu_forced_cpu_mode());
        ed2.close();
    }

    #[test]
    fn recoverable_oom_and_transient_submit_errors_preserve_or_reupload_dirty_resources() {
        use morf::geometry::Point;
        use morf::geometry::vector::{ColorStop, Gradient};

        struct ImageAndRampView {
            img: morf::Image,
        }
        impl View for ImageAndRampView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let ramp = Gradient::Linear {
                    start: Point::new(0.0, 0.0),
                    end: Point::new(48.0, 0.0),
                    stops: vec![
                        ColorStop {
                            offset: 0.0,
                            rgba: [1.0, 0.2, 0.1, 1.0],
                        },
                        ColorStop {
                            offset: 0.5,
                            rgba: [0.2, 0.9, 0.3, 1.0],
                        },
                        ColorStop {
                            offset: 1.0,
                            rgba: [0.1, 0.4, 1.0, 1.0],
                        },
                    ]
                    .into(),
                };
                col([
                    morf::prelude::image(self.img.clone()).size(48.0, 32.0),
                    block(48.0, 24.0).fill_gradient(ramp),
                ])
            }
        }

        let img = morf::Image::from_rgba(48, 32, vec![200u8; 48 * 32 * 4]).expect("img");
        let mut ed = open_ed(160, 80, 1.0, ImageAndRampView { img });
        if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
            // silent-skip-ok: requires hardware GPU backend to test surviving-device recovery.
            ed.close();
            return;
        }

        // 1. Synchronous SwapchainOutOfDate (RebuildSwapchain) resets encoder GPU caches so
        //    both synchronous and delayed async failures cleanly re-stage uploads on recovery.
        let epoch_0 = ed.atlas.epoch;
        assert!(!ed.draw_gpu_frame_with(1.0, |_, _, _, _| {
            Err(GpuSubmitError::Ffi(FfiError::Vulkan {
                call: "vkAcquireNextImageKHR",
                result: -1_000_001_004,
            }))
        }));
        assert!(ed.presentation.needs_full_gpu_frame());
        assert!(ed.atlas.epoch > epoch_0);
        assert!(
            ed.gpu_encoder.images().is_empty(),
            "RebuildSwapchain must reset encoder GPU caches so recovery re-uploads cleanly"
        );
        assert!(ed.encode_gpu(1.0, [160, 80], None).is_some());
        assert!(
            ed.gpu_encoder.images().pending_bytes() > 0,
            "recovery encode after RebuildSwapchain must re-stage image uploads"
        );
        assert!(
            !ed.gpu_encoder.ramp_atlas().dirty_rows().is_empty(),
            "recovery encode after RebuildSwapchain must re-stage color-ramp uploads"
        );

        // 2. Synchronous OutOfMemory resets GPU encoder caches on the surviving device so
        //    recovery re-uploads cleanly under memory pressure without losing images/ramps.
        ed.gpu.record_submit_success();
        let epoch_before = ed.atlas.epoch;
        let ok = ed.draw_gpu_frame_with(1.0, |_, _, _, _| {
            Err(GpuSubmitError::Ffi(FfiError::OutOfMemory(
                "command buffer out of memory",
            )))
        });
        assert!(!ok);
        assert!(matches!(
            ed.presentation.gpu_state,
            GpuState::CpuFallback {
                cause: FallbackCause::SubmitFailed,
                ..
            }
        ));
        assert!(ed.presentation.needs_full_gpu_frame());
        assert!(ed.atlas.epoch > epoch_before);
        assert!(
            ed.gpu_encoder.images().is_empty(),
            "ShrinkCachesAndRetry must reset encoder GPU caches so the next frame re-uploads"
        );

        // 3. Let a frame succeed so encoder dirty trackers are cleared (simulating async frame N
        //    returning Ok before completing with an error on the GPU).
        ed.gpu.record_submit_success();
        let ok = ed.draw_gpu_frame_with(1.0, |gpu, frame, recs, fx| {
            gpu.submit_frame_full(frame, recs, fx)
        });
        assert!(ok);
        assert!(!ed.gpu_encoder.images().is_empty());
        assert_eq!(ed.gpu_encoder.images().pending_bytes(), 0);
        assert!(ed.gpu_encoder.ramp_atlas().dirty_rows().is_empty());

        // 4. Frame N+1 surfaces a recoverable Transient error (e.g. Metal NotPermitted/Timeout)
        //    on the surviving device: encoder caches must reset so the recovery frame re-uploads
        //    glyphs/images/ramps instead of leaving them missing in VRAM.
        let epoch_mid = ed.atlas.epoch;
        let transient =
            GpuSubmitError::Ffi(FfiError::Backend("Metal command buffer transient error"));
        let action = ed.handle_gpu_submit_error(&transient, Instant::now());
        assert_eq!(action, GpuRecoveryAction::RetryAfterBackoff);
        assert!(!ed.gpu_forced_cpu_mode());
        assert!(matches!(
            ed.presentation.gpu_state,
            GpuState::CpuFallback {
                cause: FallbackCause::SubmitFailed,
                ..
            }
        ));
        assert!(ed.presentation.needs_full_gpu_frame());
        assert!(ed.atlas.epoch > epoch_mid);
        assert!(
            ed.gpu_encoder.images().is_empty(),
            "RetryAfterBackoff must reset encoder GPU caches for clean re-upload on resume"
        );

        // Re-encoding after recovery re-stages image and color-ramp uploads for the surviving device.
        assert!(ed.encode_gpu(1.0, [160, 80], None).is_some());
        assert!(
            ed.gpu_encoder.images().pending_bytes() > 0,
            "recovery encode after reset_gpu_resources must re-stage image uploads"
        );
        assert!(
            !ed.gpu_encoder.ramp_atlas().dirty_rows().is_empty(),
            "recovery encode after reset_gpu_resources must re-stage color-ramp uploads"
        );
        ed.close();
    }

    #[test]
    fn numeric_spinbutton_accepts_shifted_oem_text_and_rejects_non_numeric_or_ctrl() {
        #[derive(Default)]
        struct NumericSpinView {
            value: String,
        }
        impl View for NumericSpinView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if ui.focused("gain_db")
                    && let Some(t) = ui.take_text("gain_db")
                {
                    self.value.push_str(&t);
                }
                row([block(200.0, 32.0)
                    .control(morf::A11y::new("gain_db", "spinbutton"))
                    .id("gain_db")])
                .pad(8.0)
            }
        }

        let mut ed = open_ed(260, 72, 1.0, NumericSpinView::default());
        let r = ed.driver().ui().rect("gain_db").expect("spinbutton rect");
        assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5));
        assert!(ed.driver().ui().focus_is_numeric());

        let shift = NativeMods {
            shift: true,
            ..NativeMods::default()
        };
        let none = NativeMods::default();
        let ctrl = NativeMods {
            ctrl: true,
            ..NativeMods::default()
        };

        // 1. AZERTY Shift+; produces '.' while unshifted VK_OEM_PERIOD maps to ';'.
        key_down(&mut ed, NativeKey::Char(';'), ".", shift);
        // 2. US Shift+= produces '+' while unshifted VK_OEM_PLUS maps to '='.
        key_down(&mut ed, NativeKey::Char('='), "+", shift);
        // 3. Plain digit '5' and US '.' still deliver normally.
        key_down(&mut ed, NativeKey::Char('5'), "5", none);
        key_down(&mut ed, NativeKey::Char('.'), ".", none);
        let _ = ed.tick(1.0 / 60.0).expect("numeric text tick");
        assert_eq!(ed.driver().view().value.as_str(), ".+5.");

        // 4. Audio unit suffixes (2.5k, -inf, 12dB, 50ms, 440Hz, 100%) are admitted cleanly.
        for (ch, m) in [
            ('k', none),
            ('m', none),
            ('s', none),
            ('d', none),
            ('B', shift),
            ('i', none),
            ('n', none),
            ('f', none),
            ('H', shift),
            ('z', none),
            ('%', shift),
        ] {
            let s = ch.to_string();
            key_down(&mut ed, NativeKey::Char(ch.to_ascii_lowercase()), &s, m);
        }
        let _ = ed.tick(1.0 / 60.0).expect("numeric unit suffixes tick");
        assert_eq!(ed.driver().view().value.as_str(), ".+5.kmsdBinfHz%");

        // 5. Non-numeric letter 'a', Space, Ctrl chords, and Alt menu mnemonics (both empty-text
        // Win32 WM_SYSKEYDOWN and X11 text-bearing Alt+letter) must still be rejected.
        let alt = NativeMods { alt: true, ..none };
        key_down(&mut ed, NativeKey::Char('a'), "a", none);
        key_down(&mut ed, NativeKey::Space, " ", none);
        key_down(&mut ed, NativeKey::Char('.'), ".", ctrl);
        key_down(&mut ed, NativeKey::Char('s'), "s", ctrl);
        key_down(&mut ed, NativeKey::Char('f'), "", alt);
        key_down(&mut ed, NativeKey::Char('f'), "f", alt);
        key_down(&mut ed, NativeKey::Char('s'), "s", alt);
        key_down(&mut ed, NativeKey::Char('m'), "m", alt);
        let _ = ed.tick(1.0 / 60.0).expect("rejected keys tick");
        assert_eq!(
            ed.driver().view().value.as_str(),
            ".+5.kmsdBinfHz%",
            "non-unit char, Space, Ctrl chords, and Alt menu mnemonics must not enter a focused numeric spinbutton"
        );
        ed.close();
    }

    #[test]
    fn key_events_plumb_physical_key_and_repeat_from_native_window_into_ui() {
        #[derive(Default)]
        struct KeyEventView {
            seen: Vec<morf::KeyEvent>,
            held_during_down: bool,
            held_after_up: bool,
            phys_down_on_press: bool,
        }
        impl View for KeyEventView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if !ui.shortcut_events().is_empty() {
                    self.seen.extend_from_slice(ui.shortcut_events());
                    self.phys_down_on_press |= ui.physical_key_down(morf::PhysicalKey::KeyZ);
                    self.held_during_down = ui.physical_key_held(morf::PhysicalKey::KeyZ);
                }
                if !ui.keys_up_codes().is_empty() {
                    self.held_after_up = ui.physical_key_held(morf::PhysicalKey::KeyZ);
                }
                block(160.0, 80.0)
            }
            fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
                matches!(key, Key::Char('w'))
            }
        }

        let mut ed = open_ed(160, 80, 1.0, KeyEventView::default());
        let _ = ed.tick(1.0 / 60.0).expect("initial tick");

        // Simulate AZERTY pressing physical Z (which yields logical 'w'): first press, then repeat, then up.
        let _ = ed.handle_event(NativeEvent::KeyDown {
            key: NativeKey::Char('w'),
            code: Some(morf_os::PhysicalKey::KeyZ),
            text: "w".into(),
            mods: NativeMods::default(),
            repeat: false,
        });
        let _ = ed.tick(1.0 / 60.0).expect("initial keydown tick");
        assert!(ed.driver().view().phys_down_on_press);
        assert!(ed.driver().view().held_during_down);
        assert!(ed.driver().ui().physical_key_held(morf::PhysicalKey::KeyZ));

        let _ = ed.handle_event(NativeEvent::KeyDown {
            key: NativeKey::Char('w'),
            code: Some(morf_os::PhysicalKey::KeyZ),
            text: "w".into(),
            mods: NativeMods::default(),
            repeat: true,
        });
        let _ = ed.tick(1.0 / 60.0).expect("repeat keydown tick");

        let _ = ed.handle_event(NativeEvent::KeyUp {
            key: NativeKey::Char('w'),
            code: Some(morf_os::PhysicalKey::KeyZ),
            mods: NativeMods::default(),
        });
        let _ = ed.tick(1.0 / 60.0).expect("keyup tick");

        let view = ed.driver().view();
        assert_eq!(view.seen.len(), 2);
        assert_eq!(view.seen[0].key, Key::Char('w'));
        assert_eq!(view.seen[0].code, Some(morf::PhysicalKey::KeyZ));
        assert!(!view.seen[0].repeat);
        assert_eq!(view.seen[1].code, Some(morf::PhysicalKey::KeyZ));
        assert!(view.seen[1].repeat);
        assert!(!view.held_after_up);
        assert!(!ed.driver().ui().physical_key_held(morf::PhysicalKey::KeyZ));
        ed.close();
    }

    #[test]
    fn device_loss_rebuild_loop_retires_after_three_consecutive_losses_across_rebuilds() {
        struct SimpleView;
        impl View for SimpleView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0).fill(Color::oklch(0.6, 0.12, 220.0))
            }
        }
        let mut ed = open_ed(120, 80, 1.0, SimpleView);
        if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
            // silent-skip-ok: requires a live hardware GPU backend to exercise real rebuilds.
            ed.close();
            return;
        }
        let device_lost = GpuSubmitError::Ffi(FfiError::Vulkan {
            call: "vkQueueSubmit",
            result: -4,
        });
        let t0 = Instant::now();

        // Loss 1 -> bounded RebuildDevice, then backend rebuild succeeds (installing a fresh GpuRetryGate).
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t0),
            GpuRecoveryAction::RebuildDevice
        );
        assert!(!ed.gpu_forced_cpu_mode());
        assert_eq!(ed.gpu_backend(), GpuActiveBackend::ParallelCpu);
        assert!(
            ed.try_rebuild_gpu_backend(),
            "first DeviceLost rebuild must succeed on hardware host"
        );
        assert_ne!(ed.gpu_backend(), GpuActiveBackend::ParallelCpu);
        // A single frame after rebuild must NOT reset the consecutive loss counter.
        assert!(ed.draw_gpu_frame_with(1.0, |gpu, frame, recs, fx| {
            gpu.submit_frame_full(frame, recs, fx)
        }));
        assert_eq!(ed.presentation.device_loss.consecutive, 1);

        // Loss 2 -> bounded RebuildDevice, second rebuild also succeeds.
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t0 + Duration::from_secs(1)),
            GpuRecoveryAction::RebuildDevice
        );
        assert!(!ed.gpu_forced_cpu_mode());
        assert!(
            ed.try_rebuild_gpu_backend(),
            "second DeviceLost rebuild must succeed on hardware host"
        );
        assert_eq!(ed.presentation.device_loss.consecutive, 2);

        // Loss 3 -> MUST retire permanently instead of looping rebuilds forever.
        assert_eq!(
            ed.handle_gpu_submit_error(&device_lost, t0 + Duration::from_secs(2)),
            GpuRecoveryAction::RetireToCpuFallback
        );
        assert!(ed.gpu_forced_cpu_mode());
        assert!(ed.gpu.retry_gate().is_retired());
        assert!(
            !ed.try_rebuild_gpu_backend(),
            "retired editor must refuse further rebuilds"
        );
        ed.close();
    }

    #[test]
    fn back_and_forward_buttons_never_alias_primary_or_abort_lmb_drag() {
        assert_eq!(map_button(NativeButton::Primary), Some(Button::Primary));
        assert_eq!(map_button(NativeButton::Secondary), Some(Button::Secondary));
        assert_eq!(map_button(NativeButton::Middle), Some(Button::Middle));
        assert_eq!(map_button(NativeButton::Back), None);
        assert_eq!(map_button(NativeButton::Forward), None);

        struct DragView {
            clicks: usize,
        }
        impl View for DragView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if ui.clicked("pad") {
                    self.clicks += 1;
                }
                block(200.0, 200.0).focusable().id("pad")
            }
        }

        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            200,
            200,
            1.0,
            "BackForward",
            DragView { clicks: 0 },
        )
        .expect("open");
        let _ = ed.tick(1.0 / 60.0).expect("initial");
        let m = NativeMods::default();

        // Back / Forward clicks must never synthesize a Primary click.
        for side in [NativeButton::Back, NativeButton::Forward] {
            let _ = ed.handle_event(NativeEvent::PointerMove(50.0, 50.0, m));
            let _ = ed.handle_event(NativeEvent::PointerDown(side, 50.0, 50.0, m));
            let _ = ed.handle_event(NativeEvent::PointerUp(side, 50.0, 50.0, m));
            let _ = ed.tick(1.0 / 60.0).expect("tick side");
        }
        assert_eq!(
            ed.driver().view().clicks,
            0,
            "Back/Forward must never alias Primary clicks"
        );
        assert!(ed.input.buttons.is_empty());

        // Start a Primary LMB drag, then press & release Back/Forward mid-drag: LMB must stay held!
        let _ = ed.handle_event(NativeEvent::PointerMove(50.0, 50.0, m));
        let _ = ed.handle_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            50.0,
            50.0,
            m,
        ));
        let _ = ed.handle_event(NativeEvent::PointerMove(70.0, 50.0, m));
        let _ = ed.tick(1.0 / 60.0).expect("drag start");
        assert!(ed.input.buttons.primary);

        let _ = ed.handle_event(NativeEvent::PointerDown(NativeButton::Back, 70.0, 50.0, m));
        let _ = ed.handle_event(NativeEvent::PointerUp(NativeButton::Back, 70.0, 50.0, m));
        let _ = ed.handle_event(NativeEvent::PointerDown(
            NativeButton::Forward,
            70.0,
            50.0,
            m,
        ));
        let _ = ed.handle_event(NativeEvent::PointerUp(NativeButton::Forward, 70.0, 50.0, m));
        let _ = ed.tick(1.0 / 60.0).expect("mid-drag side buttons");
        assert!(
            ed.input.buttons.primary,
            "Back/Forward press/release mid-drag must not cancel Primary LMB drag"
        );

        // Completing LMB release finishes normally.
        let _ = ed.handle_event(NativeEvent::PointerUp(NativeButton::Primary, 70.0, 50.0, m));
        let _ = ed.tick(1.0 / 60.0).expect("drag end");
        assert!(!ed.input.buttons.primary);
        ed.close();
    }

    #[test]
    fn record_device_loss_unifies_budget_and_stable_frame_reset() {
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0).fill(Color::from_rgb8(42, 130, 210))
            }
        }
        let mut ed = open_ed(120, 80, 1.0, SolidView);
        let t0 = Instant::now();

        // Single loss -> bounded RebuildDevice; 59 stable frames do not reset, 60th does.
        assert_eq!(ed.record_device_loss(t0), GpuRecoveryAction::RebuildDevice);
        assert_eq!(ed.presentation.device_loss.consecutive, 1);
        assert!(!ed.gpu.retry_gate().is_retired());
        for _ in 0..(DEVICE_LOSS_STABLE_FRAMES - 1) {
            ed.presentation.device_loss.note_stable_frame();
        }
        assert_eq!(ed.presentation.device_loss.consecutive, 1);
        ed.presentation.device_loss.note_stable_frame();
        assert_eq!(ed.presentation.device_loss.consecutive, 0);
        assert_eq!(ed.presentation.device_loss.stable_frames, 0);

        // Intervening loss resets the stable-frame counter: 30 stable -> loss -> 59 stable must NOT clear.
        ed.gpu.record_submit_success();
        assert_eq!(ed.record_device_loss(t0), GpuRecoveryAction::RebuildDevice);
        for _ in 0..(DEVICE_LOSS_STABLE_FRAMES / 2) {
            ed.presentation.device_loss.note_stable_frame();
        }
        assert_eq!(
            ed.presentation.device_loss.stable_frames,
            DEVICE_LOSS_STABLE_FRAMES / 2
        );
        ed.gpu.record_submit_success();
        assert_eq!(
            ed.record_device_loss(t0 + Duration::from_secs(1)),
            GpuRecoveryAction::RebuildDevice
        );
        assert_eq!(ed.presentation.device_loss.consecutive, 2);
        assert_eq!(ed.presentation.device_loss.stable_frames, 0);
        for _ in 0..(DEVICE_LOSS_STABLE_FRAMES - 1) {
            ed.presentation.device_loss.note_stable_frame();
        }
        assert_eq!(ed.presentation.device_loss.consecutive, 2);
        ed.presentation.device_loss.note_stable_frame();
        assert_eq!(ed.presentation.device_loss.consecutive, 0);

        // 30-second stability window resets consecutive_device_losses on the next stable frame.
        ed.gpu.record_submit_success();
        assert_eq!(ed.record_device_loss(t0), GpuRecoveryAction::RebuildDevice);
        ed.presentation.device_loss.recovered_at = Some(Instant::now() - DEVICE_LOSS_STABLE_WINDOW);
        ed.presentation.device_loss.note_stable_frame();
        assert_eq!(ed.presentation.device_loss.consecutive, 0);

        // Three consecutive losses across fresh retry gates (simulating rebuilds) must retire.
        ed.gpu.record_submit_success();
        assert_eq!(ed.record_device_loss(t0), GpuRecoveryAction::RebuildDevice);
        ed.gpu.record_submit_success();
        assert_eq!(
            ed.record_device_loss(t0 + Duration::from_secs(1)),
            GpuRecoveryAction::RebuildDevice
        );
        ed.gpu.record_submit_success();
        assert_eq!(
            ed.record_device_loss(t0 + Duration::from_secs(2)),
            GpuRecoveryAction::RetireToCpuFallback
        );
        assert!(ed.gpu.retry_gate().is_retired());
        assert_eq!(
            ed.presentation.device_loss.consecutive,
            MAX_CONSECUTIVE_DEVICE_LOSS_REBUILDS
        );
        ed.close();
    }

    #[test]
    fn present_cpu_after_detach_detaches_gpu_surfaces_before_cpu_present() {
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 80.0).fill(Color::from_rgb8(42, 130, 210))
            }
        }
        for handle in [
            RawSurfaceHandle::Win32 {
                hinstance: 1,
                hwnd: 2,
            },
            RawSurfaceHandle::Metal { ns_view: 3 },
            RawSurfaceHandle::Wayland {
                display: 4,
                surface: 5,
            },
        ] {
            let mut ed = open_ed(120, 80, 1.0, SolidView);
            ed.allow_cpu_fallback = true;
            ed.test_surface_handle = Some(handle);
            ed.presentation.surface = GpuSurfaceState::Attached;
            ed.presentation.policy = GpuPolicy::Auto;
            ed.renderer = SoftwareRenderer::new(120, 80);
            ed.pixmap = Pixmap::new(120, 80);
            assert!(ed.gpu_surface_attached());
            assert!(ed.pixmap().data().iter().all(|&b| b == 0));
            ed.present_cpu_after_detach_inner(false, false)
                .expect("present_cpu_after_detach must detach and present CPU pixels");
            assert!(!ed.gpu_surface_attached());
            assert!(!ed.has_live_wayland_gpu_surface());
            assert!(ed.presentation.surface.needs_reattach());
            assert!(ed.pixmap().data().iter().any(|&b| b != 0));
            ed.close();
        }
    }

    #[test]
    fn gpu_static_shrink_promotes_empty_damage_until_shown_and_preserves_partial_tiles() {
        struct ToggleDotView {
            bridge: Bridge,
        }
        impl View for ToggleDotView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let fill = if self.bridge.get_param(0) > 0.5 {
                    Color::from_rgb8(220, 80, 60)
                } else {
                    Color::from_rgb8(40, 120, 210)
                };
                col([
                    block(24.0, 24.0).fill(fill),
                    block(80.0, 40.0).fill(Color::from_rgb8(28, 30, 36)),
                ])
            }
            fn changed(&mut self) -> bool {
                self.bridge.take_dirty()
            }
        }

        let make_receipt = |viewport, outcome| GpuSubmitReceipt {
            backend: GpuActiveBackend::Vulkan,
            hardware_dispatched: true,
            frame_index: 1,
            primitive_count: 1,
            style_count: 1,
            uploaded_bytes: 0,
            viewport,
            command_count: 1,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: u64::from(viewport[0]) * u64::from(viewport[1]),
            direct: true,
            gpu_ns: None,
            present_outcome: outcome,
        };

        let bridge = Bridge::new(1, 0);
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            400,
            300,
            1.0,
            "StaticShrink",
            ToggleDotView {
                bridge: bridge.clone(),
            },
        )
        .expect("open");
        ed.allow_cpu_fallback = true;
        ed.presentation.policy = GpuPolicy::Auto;
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.gpu_state = GpuState::Active;
        ed.set_present_config(Some(PresentConfig::default()));

        // Establish initial rendered scene at 400x300.
        assert!(ed.tick(1.0 / 60.0).expect("initial tick"));
        let mut seen = Vec::new();
        assert!(ed.draw_gpu_frame_with(1.0, |_gpu, frame, _rec, _fx| {
            seen.push((frame.viewport, frame.damage));
            Ok(make_receipt(
                frame.viewport,
                morf_hal_native::PresentOutcome::Shown,
            ))
        }));
        assert_eq!(ed.presentation.presented_phys_size, Some((400, 300)));
        assert_eq!(ed.window.headless_last_gpu_prepare_size(), Some((400, 300)));

        // Static shrink to 250x180: no pixels changed inside 250x180 (empty damage).
        ed.resize(250, 180, 1.0);
        let _ = ed.driver.advance(1.0 / 60.0);
        ed.renderer
            .prepare_scaled(ed.driver.ui().scene(), ed.eff_scale, 250, 180);
        assert!(
            ed.renderer.last_damage_rects().is_empty(),
            "static shrink must produce empty damage rects to exercise size-obligation promotion"
        );

        ed.presentation.gpu_state = GpuState::Active;

        // First attempt returns Busy -> must submit Full and NOT clear the size obligation.
        seen.clear();
        assert!(ed.draw_gpu_frame_with(1.0, |_gpu, frame, _rec, _fx| {
            seen.push((frame.viewport, frame.damage));
            Ok(make_receipt(
                frame.viewport,
                morf_hal_native::PresentOutcome::Busy,
            ))
        }));
        assert_eq!(
            seen.len(),
            1,
            "static shrink must submit even with empty damage"
        );
        assert_eq!(seen[0].0, [250, 180]);
        assert!(matches!(seen[0].1, FrameDamage::Full));
        assert_eq!(
            ed.presentation.presented_phys_size,
            Some((400, 300)),
            "Busy outcome must NOT mark shrunk size as presented"
        );

        // Retry with Shown -> promotes empty damage to Full again and satisfies the obligation.
        seen.clear();
        assert!(ed.draw_gpu_frame_with(1.0, |_gpu, frame, _rec, _fx| {
            seen.push((frame.viewport, frame.damage));
            Ok(make_receipt(
                frame.viewport,
                morf_hal_native::PresentOutcome::Shown,
            ))
        }));
        assert_eq!(seen.len(), 1);
        assert!(matches!(seen[0].1, FrameDamage::Full));
        assert_eq!(ed.presentation.presented_phys_size, Some((250, 180)));
        assert_eq!(ed.window.headless_last_gpu_prepare_size(), Some((250, 180)));

        // Subsequent shrink WITH partial tile damage must preserve FrameDamage::Tiles when target is kept.
        if ed.gpu.keeps_target([220, 160]) {
            ed.resize(220, 160, 1.0);
            bridge.set_param(0, 1.0);
            let _ = ed.driver.advance(1.0 / 60.0);
            ed.renderer
                .prepare_scaled(ed.driver.ui().scene(), ed.eff_scale, 220, 160);

            ed.presentation.gpu_state = GpuState::Active;
            seen.clear();
            assert!(ed.draw_gpu_frame_with(1.0, |_gpu, frame, _rec, _fx| {
                seen.push((frame.viewport, frame.damage));
                Ok(make_receipt(
                    frame.viewport,
                    morf_hal_native::PresentOutcome::Shown,
                ))
            }));
            assert_eq!(seen.len(), 1);
            assert!(
                matches!(seen[0].1, FrameDamage::Tiles { .. }),
                "shrink with existing partial damage must preserve tiled optimization, got {:?}",
                seen[0].1
            );
            assert_eq!(ed.presentation.presented_phys_size, Some((220, 160)));
        }
        ed.close();
    }

    #[test]
    fn wait_loop_folds_resize_plus_expose_into_resize_pace() {
        struct FillView;
        impl View for FillView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(400.0, 300.0).fill(Color::from_rgb8(44, 52, 68))
            }
        }
        let mut ed = open_ed(400, 300, 1.0, FillView);
        let interval = ed.refresh_interval();
        assert_eq!(ed.presentation.presented_phys_size, Some((400, 300)));

        // Pump Resize + Expose together in one OS batch.
        ed.window.push_event(NativeEvent::Resize(260, 180));
        ed.window.push_event(NativeEvent::Expose);
        let needs_expose = ed.pump().expect("pump");
        assert!(needs_expose);
        assert!(ed.pace.owed);

        // Wait-loop expose handler must fold Expose into ResizePace instead of presenting stale scene.
        let resize_pending = ed
            .handle_wait_expose(needs_expose)
            .expect("handle_wait_expose");
        assert!(resize_pending);
        assert!(ed.pace.deferred_expose);
        assert_eq!(
            ed.presentation.presented_phys_size,
            Some((400, 300)),
            "wait loop must not immediately present stale scene at new size before layout"
        );

        // Next paced tick lays out & presents the new size and clears deferred_expose.
        assert!(ed.tick(interval).expect("paced resize tick"));
        assert!(!ed.pace.deferred_expose);
        assert!(!ed.pace.owed);
        assert_eq!(ed.presentation.presented_phys_size, Some((260, 180)));
        assert_eq!((ed.pixmap().width(), ed.pixmap().height()), (260, 180));
        ed.close();
    }

    #[test]
    fn run_with_hooks_applies_geometry_before_first_tick() {
        let seen_sizes = Arc::new(Mutex::new(Vec::<(u32, u32)>::new()));
        struct SizeSpy {
            seen: Arc<Mutex<Vec<(u32, u32)>>>,
        }
        impl View for SizeSpy {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                let (w, h) = ui.viewport().host_logical;
                self.seen
                    .lock()
                    .unwrap()
                    .push((w.round() as u32, h.round() as u32));
                block(w, h).fill(Color::from_rgb8(24, 28, 34))
            }
        }
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            200,
            1.0,
            "PreTick",
            SizeSpy {
                seen: Arc::clone(&seen_sizes),
            },
        )
        .expect("open");
        let stop = AtomicBool::new(false);
        let mut pending = Some((500u32, 340u32));
        ed.run_with_hooks(
            &stop,
            &mut pending,
            |ed, pending_sz| {
                if let Some((w, h)) = pending_sz.take() {
                    ed.resize(w, h, ed.scale());
                }
            },
            |_ed, _ctx, _dt, _fds| {
                stop.store(true, Ordering::Release);
                false
            },
            |_, _| None,
        )
        .expect("run_with_hooks");
        let sizes = seen_sizes.lock().unwrap().clone();
        assert_eq!(
            sizes.first().copied(),
            Some((500, 340)),
            "first tick inside run_with_hooks must see pre-tick mailbox geometry, not stale initial size: {sizes:?}"
        );
        ed.close();
    }

    #[test]
    fn cpu_present_deferred_keeps_presented_phys_size_pending_until_present_succeeds() {
        struct StaticBox;
        impl View for StaticBox {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(80.0, 40.0)
            }
        }
        let mut ed = open_ed(400, 300, 1.0, StaticBox);
        assert_eq!(ed.presentation.presented_phys_size, Some((400, 300)));
        assert!(!ed.resize_or_size_pending());

        // Simulate Wayland SHM backpressure (all slots busy) during a static shrink.
        ed.window_mut().set_headless_cpu_present_deferred(true);
        ed.resize(300, 200, 1.0);
        assert!(
            ed.tick(1.0 / 30.0).expect("deferred shrink tick"),
            "shrink tick executes CPU present path"
        );
        assert_eq!(
            ed.presentation.presented_phys_size,
            Some((400, 300)),
            "deferred CPU present must NOT record the unpresented shrink dimensions"
        );
        assert!(
            ed.resize_or_size_pending(),
            "size presentation obligation must remain pending while CPU present was deferred"
        );

        // Once backpressure clears and an expose arrives, the size obligation completes.
        ed.window_mut().set_headless_cpu_present_deferred(false);
        ed.window_mut().push_event(NativeEvent::Expose);
        assert!(
            ed.tick(1.0 / 30.0).expect("recovery expose tick"),
            "expose after backpressure clears must present the pending size"
        );
        assert_eq!(ed.presentation.presented_phys_size, Some((300, 200)));
        assert!(!ed.resize_or_size_pending());
        ed.close();
    }

    #[test]
    fn autonomous_wake_delay_uses_unseen_backoff_instead_of_refresh_rate() {
        struct AnimView;
        impl View for AnimView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                ui.request_frame();
                block(80.0, 40.0)
            }
        }
        let refresh = Duration::from_millis(16);

        // 1. Persistently hidden / occluded window with active animation sleeps for the
        //    remaining 100 ms backoff instead of spinning at 16 ms refresh rate.
        let mut anim_ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            200,
            1.0,
            "HiddenBackoff",
            AnimView,
        )
        .expect("open anim");
        anim_ed.tick(1.0 / 60.0).expect("initial anim tick");
        let now = Instant::now();
        anim_ed.presentation.retry = PresentRetry::UnseenBackoff {
            until: now + UNSEEN_RETRY,
        };
        assert_eq!(
            anim_ed.autonomous_wake_delay(now, refresh),
            Some(UNSEEN_RETRY),
            "hidden/occluded unseen_retry must sleep for full backoff instead of refresh rate"
        );
        assert_eq!(
            anim_ed.autonomous_wake_delay(now + Duration::from_millis(30), refresh),
            Some(Duration::from_millis(70)),
            "backoff delay must track remaining time until unseen_retry deadline"
        );
        assert_eq!(
            anim_ed.autonomous_wake_delay(now + UNSEEN_RETRY, refresh),
            Some(refresh),
            "once unseen_retry deadline is reached, wake immediately at refresh cadence"
        );
        anim_ed.close();

        // 2. Idle static editor returns None (0 Hz sleep), and immediate busy_retry or
        //    resize_owed returns refresh_delay.
        struct StaticBox;
        impl View for StaticBox {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(80.0, 40.0)
            }
        }
        let mut static_ed = open_ed(320, 200, 1.0, StaticBox);
        let now = Instant::now();
        assert_eq!(
            static_ed.autonomous_wake_delay(now, refresh),
            None,
            "idle editor must return None for 0 Hz sleep"
        );
        static_ed.presentation.retry = PresentRetry::BusyImmediate { streak: 1 };
        assert_eq!(
            static_ed.autonomous_wake_delay(now, refresh),
            Some(refresh),
            "immediate busy_retry must wake at refresh cadence"
        );
        static_ed.presentation.retry = PresentRetry::None;
        static_ed.pace.owed = true;
        assert_eq!(
            static_ed.autonomous_wake_delay(now, refresh),
            Some(refresh),
            "deferred resize_owed must wake at refresh cadence"
        );
        static_ed.close();
    }

    #[test]
    fn failed_clipboard_write_reaches_next_view_frame() {
        struct ReceiptView {
            read: bool,
            result: Option<bool>,
        }
        impl View for ReceiptView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if self.read {
                    self.result = ui.take_clipboard_write_result();
                }
                block(80.0, 40.0)
            }
        }
        let mut ed = open_ed(
            160,
            90,
            1.0,
            ReceiptView {
                read: true,
                result: None,
            },
        );
        ed.write_clipboard("request", |_, _| false);
        assert!(ed.tick(0.016).unwrap());
        assert_eq!(ed.driver.view().result, Some(false));
        ed.driver.view_mut().read = false;
        ed.write_clipboard("ignored", |_, _| true);
        assert!(ed.tick(0.016).unwrap());
        assert_eq!(ed.driver.ui_mut().take_clipboard_write_result(), None);
        ed.driver.view_mut().read = true;
        ed.driver.mark_dirty();
        assert!(ed.tick(0.016).unwrap());
        assert_eq!(ed.driver.view().result, None);
    }

    #[test]
    fn covered_startup_then_dirty_expose_retires_first_visible_deadline() {
        struct Static;
        impl View for Static {
            fn build(&mut self, _: &mut Ui) -> morf::El {
                block(80.0, 40.0).fill(Color::from_rgba8(20, 80, 180, 255))
            }
        }
        let mut ed =
            MorfEditor::open(ParentWindow::Headless, 80, 40, 1.0, "Static", Static).unwrap();
        let mut vis = morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 0x2000,
            view_w: 80,
            view_h: 40,
            layer_w: 80,
            layer_h: 40,
            drawable_w: 80,
            drawable_h: 40,
        };
        ed.window.set_headless_visibility_snapshot(Some(vis));
        ed.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
        ed.apply_gpu_present_retry(true, PresentOutcome::Hidden);
        assert!(ed.first_visible_pending());
        assert_eq!(
            ed.startup_blocker(&ed.current_surface_visibility()),
            Some("covered")
        );
        vis.occlusion_bits = 0x2002;
        ed.window.set_headless_visibility_snapshot(Some(vis));
        ed.presentation.presented_phys_size = Some((80, 40));
        ed.window.push_event(NativeEvent::Expose);
        ed.driver.mark_dirty();
        assert!(ed.tick(0.016).unwrap());
        assert!(!ed.first_visible_pending());
        assert!(
            ed.window
                .headless_pixels()
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[2] > 100)
        );
        assert!(!ed.tick(0.016).unwrap());
        let refresh = Duration::from_millis(16);
        let now = Instant::now();
        assert_eq!(ed.autonomous_wake_delay(now, refresh), None);
        // A static scene with size credit still needs confirmation.
        ed.first_frame_present_ok_reported = false;
        ed.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
        ed.first_visible_recheck = Some(now);
        ed.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
        let deadline = ed.first_visible_recheck.expect("confirmation deadline");
        assert!(deadline >= now + UNSEEN_RETRY);
        assert_eq!(
            ed.autonomous_wake_delay(deadline - UNSEEN_RETRY, refresh),
            Some(UNSEEN_RETRY)
        );
        vis.has_window = false;
        ed.window.set_headless_visibility_snapshot(Some(vis));
        assert_eq!(
            ed.startup_blocker(&ed.current_surface_visibility()),
            Some("detached")
        );
        // Rendering retry (`UNSEEN_RETRY`) is suppressed while detached; only the bounded one-shot
        // wall-clock attach timeout deadline remains scheduled until reported or first-visible.
        let detached_wake = ed
            .autonomous_wake_delay(now, refresh)
            .expect("one-shot wall-clock attach timeout wake must be scheduled while detached");
        assert!(
            detached_wake > UNSEEN_RETRY && detached_wake <= WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT,
            "detached wake must reflect the one-shot 5s attach timeout, not UNSEEN_RETRY: {detached_wake:?}"
        );
        ed.wall_clock_visibility_timeout_reported = true;
        assert_eq!(ed.autonomous_wake_delay(now, refresh), None);
        ed.wall_clock_visibility_timeout_reported = false;
        vis.has_window = true;
        vis.view_w = 1;
        ed.window.set_headless_visibility_snapshot(Some(vis));
        assert_eq!(
            ed.startup_blocker(&ed.current_surface_visibility()),
            Some("placeholder")
        );
        ed.mark_visible_frame_shown(true, 1);
        assert_eq!(ed.autonomous_wake_delay(now, refresh), None);
    }

    #[test]
    fn diagnostics_v2_first_frame_milestones_and_ui_never_visible() {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        use moose_core::diagnostics::{
            Milestone, ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
        };
        use std::sync::atomic::{AtomicU64, Ordering};

        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(160.0, 90.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-diag-v2-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let sample_info = |id: &str| SessionInfo {
            plugin_id: id.to_owned(),
            plugin_name: id.to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        };

        // 1. Hidden / Busy GPU frames record FirstFrameSubmitted ONLY (never FirstFramePresentOk
        //    or mark_first_frame_shown); a subsequent Shown frame records FirstFramePresentOk.
        let id_milestones = "com.matari.test.diag_v2.milestones";
        let guard_m = SessionGuard::begin_in(&dir, sample_info(id_milestones));
        let handle_m = guard_m.handle();
        let mut ed_m =
            MorfEditor::open(ParentWindow::Headless, 320, 200, 1.0, "M", SolidView).expect("open");
        ed_m.bind_diagnostics_session(handle_m.clone());

        ed_m.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
        ed_m.record_frame_present_milestones(true, Some(PresentOutcome::Busy));
        assert!(ed_m.first_frame_submitted_reported);
        assert!(!ed_m.first_frame_present_ok_reported);
        assert_eq!(ed_m.shown_frames, 0);
        assert_eq!(ed_m.hidden_frames, 1);
        assert_eq!(ed_m.busy_frames, 1);
        assert_eq!(ed_m.window.headless_first_frame_shown(), Some(false));
        assert_eq!(
            handle_m.snapshot().last_milestone,
            Milestone::FirstFrameSubmitted.as_str()
        );

        ed_m.record_frame_present_milestones(true, Some(PresentOutcome::Shown));
        assert!(ed_m.first_frame_present_ok_reported);
        assert_eq!(ed_m.shown_frames, 1);
        assert_eq!(ed_m.window.headless_first_frame_shown(), Some(true));
        assert_eq!(
            handle_m.snapshot().last_milestone,
            Milestone::FirstFramePresentOk.as_str()
        );
        // Once shown_frames > 0, ui.never_visible MUST NEVER fire even after >= 5s.
        ed_m.maybe_report_ui_never_visible(ed_m.opened_at + Duration::from_secs(10));
        assert!(!ed_m.never_visible_reported);
        assert!(
            take_pending_crash_reports_in(&dir, id_milestones)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiNeverVisible),
            "ui.never_visible must not fire once shown_frames > 0"
        );
        ed_m.close();

        // A failed child shares diagnostics but must leave the main report slot available.
        let id_nv = "com.matari.test.diag_v2.never_visible";
        let guard_nv = SessionGuard::begin_in(&dir, sample_info(id_nv));
        let handle_nv = guard_nv.handle();
        let nv_health_sink = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ed_nv =
            MorfEditor::open(ParentWindow::Headless, 400, 240, 2.0, "NV", SolidView).expect("open");
        ed_nv.bind_diagnostics_session(handle_nv.clone());
        ed_nv.set_ui_health_test_sink(std::rc::Rc::clone(&nv_health_sink));
        let mut child =
            MorfEditor::open(ParentWindow::Headless, 120, 80, 1.0, "Child", SolidView).unwrap();
        child.window_role = WindowRole::Child;
        child.bind_diagnostics_session(handle_nv.clone());
        child.set_ui_health_test_sink(std::rc::Rc::clone(&nv_health_sink));
        child.maybe_report_ui_never_visible(child.opened_at + UI_NEVER_VISIBLE_THRESHOLD);
        assert!(child.never_visible_reported);
        assert!(handle_nv.snapshot().ui_never_visible.is_none());
        child.close();

        // A covered opening must not consume the report even after the wall-clock threshold.
        let mut visibility = morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 0,
            view_w: 400,
            view_h: 240,
            layer_w: 400,
            layer_h: 240,
            drawable_w: 800,
            drawable_h: 480,
        };
        ed_nv
            .window
            .set_headless_visibility_snapshot(Some(visibility));
        ed_nv.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
        ed_nv.record_frame_present_milestones(true, Some(PresentOutcome::Busy));
        ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(4));
        assert!(!ed_nv.never_visible_reported);

        ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(5));
        assert!(!ed_nv.never_visible_reported);
        assert_eq!(ed_nv.eligible_elapsed, Duration::ZERO);
        visibility.occlusion_bits = 0x2002;
        ed_nv
            .window
            .set_headless_visibility_snapshot(Some(visibility));
        ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(6));
        assert!(!ed_nv.never_visible_reported);
        ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(11));
        assert!(ed_nv.never_visible_reported);
        assert_eq!(ed_nv.eligible_elapsed, UI_NEVER_VISIBLE_THRESHOLD);
        // Second call must be a no-op (emitted once per editor open).
        ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(12));
        ed_nv.close();

        let incidents = take_pending_crash_reports_in(&dir, id_nv);
        assert!(incidents.iter().any(|r| {
            r.report.kind == ReportKind::Error
                && r.report.breadcrumbs.iter().any(|b| {
                    b.milestone.contains("ui.child_never_visible")
                        && b.detail.contains("role=child")
                })
        }));
        let reports: Vec<_> = incidents
            .into_iter()
            .filter(|r| r.report.kind == ReportKind::UiNeverVisible)
            .collect();
        assert_eq!(reports.len(), 1, "ui.never_visible must fire exactly once");
        let nv = reports[0]
            .report
            .ui_never_visible
            .as_ref()
            .expect("ui_never_visible payload populated");
        assert_eq!(nv.shown_frames, 0);
        assert_eq!(nv.hidden_frames, 1);
        assert_eq!(nv.busy_frames, 1);
        assert!(nv.has_window);
        assert_eq!(nv.occlusion_bits, 0x2002);
        assert_eq!((nv.view_w, nv.view_h), (400, 240));
        assert_eq!((nv.drawable_w, nv.drawable_h), (800, 480));
        assert_eq!(nv.open_ms, 11_000);
        assert!(nv.reason.contains("last_blocker=covered"));
        assert!(
            nv.reason
                .contains("role=main drawable_busy eligible_ms=5000 submitted=0 occluded_probes=0 last=gpu:busy"),
            "{}",
            nv.reason
        );
    }

    #[test]
    fn async_gpu_error_latch_forces_idle_recovery_and_preserves_backend_and_occlusion_accuracy() {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        use moose_core::diagnostics::{Milestone, SessionGuard, SessionInfo};

        struct StaticSolidView;
        impl View for StaticSolidView {
            fn build(&mut self, _ui: &mut morf::Ui) -> morf::El {
                morf::dsl::block(320.0, 200.0)
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "morf-m01-m08-m09-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::create_dir_all(&dir);
        let id = "com.matari.test.m01_m08_m09";
        let _guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: id.to_owned(),
                plugin_name: "Test".to_owned(),
                plugin_version: "0.0.1".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Standalone,
                host_name: "TestHost".to_owned(),
            },
        );
        let handle = _guard.handle();

        // M01: Idle editor with latched async GPU error forces recovery wake & redraw on next tick.
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            200,
            1.0,
            "M01",
            StaticSolidView,
        )
        .expect("open");
        ed.bind_diagnostics_session(handle.clone());
        assert!(ed.tick(0.0).expect("initial tick"));
        assert!(!ed.tick(0.016).expect("settled idle tick"));
        let refresh = Duration::from_millis(16);
        let now = Instant::now();
        assert_eq!(ed.autonomous_wake_delay(now, refresh), None);

        // Even if unseen_retry backoff is active, an async GPU error demands immediate wake.
        ed.presentation.retry = PresentRetry::UnseenBackoff {
            until: now + Duration::from_millis(250),
        };
        ed.async_gpu_error_pending.store(true, Ordering::Release);
        assert_eq!(ed.autonomous_wake_delay(now, refresh), Some(refresh));
        assert!(ed.redraw_owed());
        // Next tick consumes the latch and forces a recovery redraw despite idle View::advance.
        assert!(
            ed.tick(0.016).expect("recovery tick"),
            "M01: latched async GPU error must force an idle editor redraw/recovery"
        );
        assert!(!ed.async_gpu_error_pending.load(Ordering::Acquire));

        // M08: Occluded first-frame probe (`occlusion_bits == 0`) with `PresentOutcome::Shown`
        // must NOT increment `shown_frames` or emit `FirstFramePresentOk`.
        let mut ed_occ = MorfEditor::open(
            ParentWindow::Headless,
            320,
            200,
            1.0,
            "M08",
            StaticSolidView,
        )
        .expect("open");
        ed_occ.bind_diagnostics_session(handle.clone());
        ed_occ
            .window
            .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
                view_hidden: false,
                has_window: true,
                occlusion_bits: 0,
                view_w: 320,
                view_h: 200,
                layer_w: 320,
                layer_h: 200,
                drawable_w: 320,
                drawable_h: 200,
            }));
        ed_occ.record_frame_present_milestones(true, Some(PresentOutcome::Shown));
        assert_eq!(
            ed_occ.shown_frames, 0,
            "M08: occluded probe must not increment shown_frames"
        );
        assert!(!ed_occ.first_frame_present_ok_reported);

        // Once the window becomes visible (`VISIBLE_BIT = 1 << 1`), `Shown` marks first frame OK.
        ed_occ
            .window
            .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
                view_hidden: false,
                has_window: true,
                occlusion_bits: 1 << 1,
                view_w: 320,
                view_h: 200,
                layer_w: 320,
                layer_h: 200,
                drawable_w: 320,
                drawable_h: 200,
            }));
        ed_occ.record_frame_present_milestones(true, Some(PresentOutcome::Shown));
        assert_eq!(ed_occ.shown_frames, 1);
        assert!(ed_occ.first_frame_present_ok_reported);
        assert_eq!(
            handle.snapshot().last_milestone,
            Milestone::FirstFramePresentOk.as_str()
        );
        ed_occ.close();
        ed.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_backdrop_device_lost_schedules_rebuild_and_retires_when_budget_exhausted() {
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(160.0, 100.0).fill(Color::from_rgb8(24, 30, 40))
            }
        }
        let mut ed = open_ed(160, 100, 1.0, SolidView);
        let device_lost = FfiError::D3d11 {
            call: "IDXGIFactory2::CreateSwapChainForHwnd",
            hresult: 0x887A_0005u32 as i32,
        };
        let t0 = Instant::now();

        // First DeviceLost during a live backdrop change must detach the surface, retire the lost
        // native device (if any) to ParallelCpu, and set `gpu_surface_needs_reattach` so the next
        // tick enters the GPU rebuild/reattach branch instead of getting stuck on CPU forever.
        ed.presentation.surface = GpuSurfaceState::Attached;
        assert_eq!(
            ed.handle_backdrop_surface_error(&device_lost, t0),
            GpuRecoveryAction::RebuildDevice
        );
        assert!(!ed.gpu_surface_attached());
        assert!(
            ed.presentation.surface.needs_reattach(),
            "W2: RebuildDevice must schedule reattach so next tick rebuilds GPU instead of sticking on CPU"
        );
        assert!(!ed.gpu_forced_cpu_mode());
        assert_eq!(ed.gpu.capabilities().backend, GpuActiveBackend::ParallelCpu);

        // Second DeviceLost still schedules bounded rebuild; third exhausts budget and retires to CPU.
        ed.presentation.surface = GpuSurfaceState::Attached;
        assert_eq!(
            ed.handle_backdrop_surface_error(&device_lost, t0 + Duration::from_secs(1)),
            GpuRecoveryAction::RebuildDevice
        );
        assert!(ed.presentation.surface.needs_reattach());
        assert!(!ed.gpu_forced_cpu_mode());

        ed.presentation.surface = GpuSurfaceState::Attached;
        assert_eq!(
            ed.handle_backdrop_surface_error(&device_lost, t0 + Duration::from_secs(2)),
            GpuRecoveryAction::RetireToCpuFallback
        );
        assert!(!ed.gpu_surface_attached());
        assert!(!ed.presentation.surface.needs_reattach());
        assert!(
            ed.gpu_forced_cpu_mode(),
            "W2: exhausted DeviceLost budget during live backdrop change must retire to CPU cleanly"
        );
        ed.close();
    }

    #[test]
    fn diag_session_bound_during_view_build_events_and_restores_outer_session() {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        use moose_core::diagnostics::{
            SessionGuard, SessionInfo, current_session, with_active_session,
        };
        use std::sync::atomic::AtomicU64;

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-diag-view-bind-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let sample_info = |id: &str| SessionInfo {
            plugin_id: id.to_owned(),
            plugin_name: id.to_owned(),
            plugin_version: "1.0.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        };

        let id_a = "com.matari.test.view_bind.a";
        let id_b = "com.matari.test.view_bind.b";
        let id_c = "com.matari.test.view_bind.c";

        let guard_a = SessionGuard::begin_in(&dir, sample_info(id_a));
        let session_a = guard_a.handle();
        let guard_c = SessionGuard::begin_in(&dir, sample_info(id_c));
        let session_c = guard_c.handle();
        // Create session B last so PROCESS_ACTIVE_SESSION points at B.
        let guard_b = SessionGuard::begin_in(&dir, sample_info(id_b));
        let session_b = guard_b.handle();
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned())
        );

        struct SessionSpyView {
            dirty: Rc<std::cell::Cell<bool>>,
            build_ids: Rc<RefCell<Vec<Option<String>>>>,
            cancel_ids: Rc<RefCell<Vec<Option<String>>>>,
            key_ids: Rc<RefCell<Vec<Option<String>>>>,
            close_ids: Rc<RefCell<Vec<Option<String>>>>,
        }

        impl View for SessionSpyView {
            fn changed(&mut self) -> bool {
                self.dirty.replace(false)
            }

            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                self.build_ids
                    .borrow_mut()
                    .push(current_session().map(|s| s.plugin_identity().0));
                morf::El::empty()
            }

            fn cancel(&mut self, _ui: &mut Ui) {
                self.cancel_ids
                    .borrow_mut()
                    .push(current_session().map(|s| s.plugin_identity().0));
            }

            fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
                if *key == Key::Space {
                    self.key_ids
                        .borrow_mut()
                        .push(current_session().map(|s| s.plugin_identity().0));
                    return true;
                }
                false
            }

            fn on_close_requested(&mut self) -> bool {
                self.close_ids
                    .borrow_mut()
                    .push(current_session().map(|s| s.plugin_identity().0));
                false
            }
        }

        let dirty = Rc::new(std::cell::Cell::new(true));
        let build_ids = Rc::new(RefCell::new(Vec::new()));
        let cancel_ids = Rc::new(RefCell::new(Vec::new()));
        let key_ids = Rc::new(RefCell::new(Vec::new()));
        let close_ids = Rc::new(RefCell::new(Vec::new()));
        let ctor_id = Rc::new(RefCell::new(None));

        let win =
            NativeWindow::open(ParentWindow::Headless, 200, 120, "DiagViewBind").expect("win");
        let mut ed = with_active_session(&session_a, || {
            let dirty = Rc::clone(&dirty);
            let build_ids = Rc::clone(&build_ids);
            let cancel_ids = Rc::clone(&cancel_ids);
            let key_ids = Rc::clone(&key_ids);
            let close_ids = Rc::clone(&close_ids);
            let ctor_id = Rc::clone(&ctor_id);
            MorfEditor::from_window_with_compute(
                win,
                200,
                120,
                1.0,
                Backdrop::Opaque,
                GpuComputeHandle::new_unavailable(),
                move |_| {
                    *ctor_id.borrow_mut() = current_session().map(|s| s.plugin_identity().0);
                    SessionSpyView {
                        dirty,
                        build_ids,
                        cancel_ids,
                        key_ids,
                        close_ids,
                    }
                },
            )
            .expect("open editor under session A")
        });
        assert_eq!(ctor_id.borrow().as_deref(), Some(id_a));
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned()),
            "session B must remain process-active outside editor ticks"
        );

        // 1. Tick with no TLS session (process-active is B): View::build must see A, then restore B.
        assert!(ed.tick(1.0 / 60.0).expect("tick 1"));
        assert_eq!(
            build_ids.borrow().last().and_then(Option::as_deref),
            Some(id_a),
            "View::build must observe bound session A while B is process-active"
        );
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned()),
            "tick() must restore process-active session B on return"
        );

        // 2. Tick while outer TLS explicitly holds session B: View::build must still see A,
        //    and outer TLS session B must be restored on return.
        dirty.set(true);
        with_active_session(&session_b, || {
            assert!(ed.tick(1.0 / 60.0).expect("tick 2 under outer B"));
            assert_eq!(
                current_session().map(|s| s.plugin_identity().0),
                Some(id_b.to_owned()),
                "nested tick() must restore outer TLS session B immediately on return"
            );
        });
        assert_eq!(
            build_ids.borrow().last().and_then(Option::as_deref),
            Some(id_a)
        );

        // 3. Direct event / host-key dispatch must also see session A and restore session B.
        with_active_session(&session_b, || {
            let _ = ed
                .handle_event(NativeEvent::FocusChanged(false))
                .expect("focus");
            let _ = ed.handle_event(NativeEvent::CloseRequested).expect("close");
            let claimed = ed.handle_host_key(moose_core::HostKeyEvent {
                pressed: true,
                character: Some(' '),
                virtual_key: Some(moose_core::HostVirtualKey::Space),
                modifiers: moose_core::HostKeyModifiers::default(),
            });
            assert!(claimed);
            assert_eq!(
                current_session().map(|s| s.plugin_identity().0),
                Some(id_b.to_owned())
            );
        });
        assert_eq!(
            cancel_ids.borrow().last().and_then(Option::as_deref),
            Some(id_a)
        );
        assert_eq!(
            close_ids.borrow().last().and_then(Option::as_deref),
            Some(id_a)
        );
        assert_eq!(
            key_ids.borrow().last().and_then(Option::as_deref),
            Some(id_a)
        );

        // 4. Explicit rebinding updates subsequent View::build and Drop::cancel to session C.
        ed.bind_diagnostics_session(session_c);
        dirty.set(true);
        assert!(ed.tick(1.0 / 60.0).expect("tick 3 after rebind"));
        assert_eq!(
            build_ids.borrow().last().and_then(Option::as_deref),
            Some(id_c)
        );
        ed.close();
        assert_eq!(
            cancel_ids.borrow().last().and_then(Option::as_deref),
            Some(id_c),
            "Drop::cancel must observe rebound session C"
        );
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned())
        );
    }

    #[test]
    fn m1_translucent_compute_target_damage_from_none_promotes_to_full_on_metal_and_d3d11() {
        let base_damage = FrameDamage::None;
        let with_compute = union_compute_target_damage(&base_damage, [42u64], |id| {
            (id == 42).then_some([16, 24, 128, 64])
        });
        assert!(
            matches!(with_compute, FrameDamage::Tiles { len: 1, .. }),
            "compute target union upgrades None -> Tiles first"
        );
        for backend in [GpuActiveBackend::Metal, GpuActiveBackend::D3d11] {
            for backdrop in [Backdrop::Translucent, Backdrop::Frosted] {
                assert_eq!(
                    promote_translucent_gpu_damage(&with_compute, backdrop, backend),
                    FrameDamage::Full,
                    "M-1: translucent {backdrop:?} compute frame on {backend:?} must promote to Full"
                );
                assert_eq!(
                    promote_translucent_gpu_damage(&FrameDamage::None, backdrop, backend),
                    FrameDamage::None,
                    "empty non-compute frame stays None"
                );
            }
            assert_eq!(
                promote_translucent_gpu_damage(&with_compute, Backdrop::Opaque, backend),
                with_compute,
                "opaque {backend:?} preserves partial compute tiles"
            );
        }
        assert_eq!(
            promote_translucent_gpu_damage(
                &with_compute,
                Backdrop::Translucent,
                GpuActiveBackend::Vulkan
            ),
            with_compute,
            "Vulkan preserves partial tiles on translucent surfaces"
        );
    }

    #[test]
    fn l4a05_glyph_fallback_fingerprint_walks_nested_draw_text() {
        use morf::geometry::vector::{Draw, DrawText};
        use morf::geometry::{Point, Rect as GeoRect};

        let make_scene = |label: &str| {
            let mut scene = morf::ResolvedScene::default();
            scene.commands.push(morf::PaintCmd::Draws {
                draws: std::sync::Arc::from([Draw::Clip {
                    rect: GeoRect::new(0.0, 0.0, 200.0, 80.0),
                    ops: vec![Draw::Text(Box::new(DrawText::new(
                        Point::new(8.0, 16.0),
                        label,
                        14.0,
                        [1.0, 1.0, 1.0, 1.0],
                    )))],
                }]),
                offset: [0.0, 0.0],
            });
            scene
        };
        let fp_a = fallback_fingerprint(&make_scene("Alpha"), Fallback::GlyphCurves);
        let fp_b = fallback_fingerprint(&make_scene("Beta"), Fallback::GlyphCurves);
        assert_ne!(
            fp_a, fp_b,
            "L4A-05: nested Draw::Text inside Draw::Clip must affect GlyphCurves fingerprint"
        );
    }

    #[test]
    fn l4a06_explicit_cpu_stays_locked_while_retired_gpu_reaches_retry_gate() {
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(100.0, 60.0).fill(Color::from_rgb8(40, 80, 120))
            }
        }
        let mut ed = open_ed(100, 60, 1.0, SolidView);
        ed.allow_cpu_fallback = true;
        ed.presentation.policy = GpuPolicy::Auto;
        // Exhaust retry gate and retire to CPU via runtime failure.
        let now = Instant::now();
        for _ in 0..=ed.gpu.retry_gate().max_attempts() {
            let _ = ed.gpu.record_submit_failure(GpuErrorClass::DeviceLost, now);
        }
        ed.retire_gpu_to_cpu(None);
        assert_eq!(ed.presentation.policy, GpuPolicy::RetiredToCpu);
        assert!(ed.gpu_forced_cpu_mode());
        // Same driver fingerprint while retired stays on CPU.
        assert!(
            !ed.should_try_gpu(),
            "retired GPU must not retry while fingerprint is unchanged"
        );
        // Simulate a driver fingerprint change: RetiredToCpu must be recoverable via retry gate.
        let new_fp = DriverFingerprint {
            backend: "test-rebound".into(),
            vendor_id: 0x9999,
            device_id: 0x1234,
            driver_version: "2.0.0".into(),
        };
        let decision = ed.evaluate_gpu_retry_after_fallback(now, &new_fp);
        assert!(
            matches!(decision, HardwareRetryDecision::RetryHardware { .. }),
            "changed driver fingerprint must re-enable retired GPU"
        );
        assert_eq!(ed.presentation.policy, GpuPolicy::Auto);

        // Explicit ForcedCpu must NEVER recover even on driver fingerprint change.
        ed.presentation.policy = GpuPolicy::ForcedCpu;
        assert!(!ed.should_try_gpu());
        let _ = ed.evaluate_gpu_retry_after_fallback(now, &new_fp);
        assert_eq!(
            ed.presentation.policy,
            GpuPolicy::ForcedCpu,
            "explicit ForcedCpu must never transition back to Auto"
        );
        ed.close();
    }

    #[test]
    fn l4a12_ordinary_cpu_frame_rasterizes_once_per_tick() {
        struct CountingView(u32);
        impl View for CountingView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                self.0 += 1;
                block(120.0, 80.0).fill(Color::from_rgb8(
                    (self.0.wrapping_mul(37) & 0xff) as u8,
                    90,
                    140,
                ))
            }
            fn changed(&mut self) -> bool {
                true
            }
        }
        let mut ed = open_ed(120, 80, 1.0, CountingView(0));
        ed.presentation.policy = GpuPolicy::ForcedCpu;
        ed.cpu_rasterize_count = 0;
        assert!(ed.tick(1.0 / 60.0).expect("cpu tick 1"));
        assert_eq!(
            ed.cpu_rasterize_count, 1,
            "L4A-12: ordinary CPU frame must rasterize once, not twice"
        );
        assert!(ed.tick(1.0 / 60.0).expect("cpu tick 2"));
        assert_eq!(
            ed.cpu_rasterize_count, 2,
            "second ordinary CPU frame must rasterize once more"
        );
        ed.close();
    }

    #[test]
    fn ordered_cancel_barrier_prevents_revived_capture_and_preserves_unrelated_keys() {
        #[derive(Default)]
        struct CancelView {
            clicks: usize,
            cancels: usize,
            typed: String,
        }
        impl View for CancelView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if ui.clicked("btn") {
                    self.clicks += 1;
                }
                if let Some(t) = ui.take_text("field") {
                    self.typed.push_str(&t);
                }
                col([
                    block(120.0, 50.0).id("btn"),
                    block(120.0, 50.0)
                        .control(morf::A11y::new("field", "textbox"))
                        .id("field"),
                ])
                .gap(4.0)
            }
            fn cancel(&mut self, _ui: &mut Ui) {
                self.cancels += 1;
            }
            fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
                matches!(key, Key::Char('x' | 'y'))
            }
        }

        let mut ed = open_ed(200, 140, 1.0, CancelView::default());
        let btn = ed.driver().ui().rect("btn").expect("btn rect");
        let (bx, by) = (btn.x + btn.w * 0.5, btn.y + btn.h * 0.5);
        let m0 = NativeMods::default();

        // 1. Down + Cancel in one native drain: zero revived capture, balanced Begin/End, zero clicks.
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
        ed.window_mut().push_event(NativeEvent::PointerCancel);
        assert!(ed.tick(1.0 / 60.0).expect("down+cancel tick"));
        let edits = ed.drain_frame_edits();
        assert_eq!(
            edits,
            vec![
                (morf::Id::of("btn"), Edit::Begin),
                (morf::Id::of("btn"), Edit::End)
            ],
            "Down + Cancel must balance Begin and End with zero ghost edit"
        );
        assert!(
            !ed.driver().ui().active("btn")
                && !ed.driver().ui().active("field")
                && ed.driver().ui().last_buttons().is_empty(),
            "Down + Cancel must not revive capture or leave held buttons"
        );
        assert!(ed.input.buttons.is_empty());
        assert_eq!(ed.driver().view().clicks, 0);
        assert_eq!(ed.driver().view().cancels, 1);

        // 2. Down + Move + Cancel + Up in one native drain: zero revived capture, zero click, balanced edits.
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(bx + 15.0, by, m0));
        ed.window_mut().push_event(NativeEvent::PointerCancel);
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
        assert!(ed.tick(1.0 / 60.0).expect("down+move+cancel+up tick"));
        let edits = ed.drain_frame_edits();
        assert_eq!(
            edits,
            vec![
                (morf::Id::of("btn"), Edit::Begin),
                (morf::Id::of("btn"), Edit::End)
            ],
            "Down + Move + Cancel + Up must emit one balanced Begin/End pair without duplicate End"
        );
        assert!(!ed.driver().ui().active("btn") && !ed.driver().ui().active("field"));
        assert!(ed.driver().ui().last_buttons().is_empty() && ed.input.buttons.is_empty());
        assert_eq!(ed.driver().view().clicks, 0);
        assert_eq!(ed.driver().view().cancels, 2);

        // 3. Down + Up + Resign (FocusChanged(false)) in one native drain: click runs before resign,
        //    then resign clears focus/capture cleanly so focus is never revived after resign.
        let field = ed.driver().ui().rect("field").expect("field rect");
        let (fx, fy) = (field.x + field.w * 0.5, field.y + field.h * 0.5);
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, fx, fy, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, fx, fy, m0));
        ed.window_mut().push_event(NativeEvent::FocusChanged(false));
        assert!(ed.tick(1.0 / 60.0).expect("down+up+resign tick"));
        let edits = ed.drain_frame_edits();
        assert_eq!(
            edits,
            vec![
                (morf::Id::of("field"), Edit::Begin),
                (morf::Id::of("field"), Edit::End),
            ]
        );
        assert!(
            ed.driver().ui().focused_id().is_none()
                && !ed.driver().ui().active("field")
                && !ed.driver().ui().active("btn"),
            "Down + Up + Resign must clear focus and capture after Up"
        );
        assert!(ed.driver().ui().last_buttons().is_empty() && ed.input.buttons.is_empty());

        // 4. Unrelated queued keyboard events before and after Cancel are NOT discarded.
        ed.driver.ui_mut().focus("field");
        let _ = ed.tick(1.0 / 60.0).expect("focus tick");
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('x'),
            code: None,
            text: "x".into(),
            mods: m0,
            repeat: false,
        });
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
        ed.window_mut().push_event(NativeEvent::PointerCancel);
        assert!(ed.tick(1.0 / 60.0).expect("key+down+cancel tick"));
        assert_eq!(
            ed.driver().view().typed,
            "x",
            "keyboard input before PointerCancel must execute in order and not be discarded"
        );
        ed.close();
    }

    #[test]
    fn coalesced_out_and_back_drag_never_clicks_while_small_jitter_still_clicks() {
        #[derive(Default)]
        struct ClickView {
            clicks: usize,
        }
        impl View for ClickView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if ui.clicked("pad") {
                    self.clicks += 1;
                }
                block(200.0, 120.0).id("pad")
            }
        }
        let mut ed = open_ed(200, 120, 1.0, ClickView::default());
        let m0 = NativeMods::default();

        // 1. High-rate out-and-back drag (10,10) -> (50,10) -> (10,10) coalesced into one tick/drain.
        ed.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(30.0, 10.0, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(50.0, 10.0, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(25.0, 10.0, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(10.0, 10.0, m0));
        ed.window_mut().push_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        assert!(ed.tick(1.0 / 60.0).expect("out-and-back drag tick"));
        assert_eq!(
            ed.driver().view().clicks,
            0,
            "out-and-back >4px drag coalesced in one drain must NOT trigger clicked()"
        );

        // 2. Small jitter <= 4px (10,10) -> (12,11) -> (10,10) still clicks normally.
        ed.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(12.0, 11.0, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(10.0, 10.0, m0));
        ed.window_mut().push_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        assert!(ed.tick(1.0 / 60.0).expect("jitter click tick"));
        assert_eq!(
            ed.driver().view().clicks,
            1,
            "small <=4px jitter must still trigger clicked()"
        );

        // 3. Multi-button re-anchor (R9b): hold Secondary at (0,10), press Primary at (100,10),
        //    coalesce moves (90,10) -> (100,10), release Primary at (100,10). Even though
        //    dist((90,10),(0,10)) < dist((100,10),(0,10)), re-anchoring on Primary press preserves
        //    the 10px excursion from (100,10) so Primary does NOT click.
        ed.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Secondary,
            0.0,
            10.0,
            m0,
        ));
        ed.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            100.0,
            10.0,
            m0,
        ));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(90.0, 10.0, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(100.0, 10.0, m0));
        ed.window_mut().push_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            100.0,
            10.0,
            m0,
        ));
        ed.window_mut().push_event(NativeEvent::PointerUp(
            NativeButton::Secondary,
            100.0,
            10.0,
            m0,
        ));
        assert!(ed.tick(1.0 / 60.0).expect("multi-button drag tick"));
        assert_eq!(
            ed.driver().view().clicks,
            1,
            "re-anchored primary out-and-back drag while secondary is held must NOT click"
        );

        // 4. Reverse multi-button order (R9b): press Primary at (10,10), then Secondary at (13,10),
        //    coalesce moves (15,10) -> (10,10), release Primary at (10,10). Even though Secondary's
        //    anchor (13,10) is closer to (15,10) than to (10,10), per-button anchoring preserves
        //    Primary's 5px excursion (15,10) so Primary does NOT click.
        ed.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        ed.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Secondary,
            13.0,
            10.0,
            m0,
        ));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(15.0, 10.0, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(10.0, 10.0, m0));
        ed.window_mut().push_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        ed.window_mut().push_event(NativeEvent::PointerUp(
            NativeButton::Secondary,
            10.0,
            10.0,
            m0,
        ));
        assert!(ed.tick(1.0 / 60.0).expect("reverse multi-button drag tick"));
        assert_eq!(
            ed.driver().view().clicks,
            1,
            "primary 5px out-and-back drag with secondary pressed mid-drag must NOT click"
        );
        ed.close();
    }

    #[test]
    fn async_clipboard_single_token_separates_paste_from_read_and_drops_stale_target() {
        #[derive(Default)]
        struct AsyncPasteView {
            request_read_once: bool,
            request_on_ctrl_v: bool,
            focus_b_on_enter: bool,
            ctrl_v_keys_seen: usize,
            same_frame_dual_delivery: usize,
            pastes: Vec<String>,
            clip_reads: Vec<Option<String>>,
            clipboard_ins: Vec<String>,
        }
        impl View for AsyncPasteView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                let p = ui.take_paste();
                let c = ui.clipboard_in();
                let resp = ui.take_clipboard_response();
                if p.is_some() && (c.is_some() || resp.is_some()) {
                    self.same_frame_dual_delivery += 1;
                }
                if let Some(p) = p {
                    self.pastes.push(p);
                }
                if let Some(c) = c {
                    self.clipboard_ins.push(c);
                }
                if let Some(resp) = resp {
                    self.clip_reads.push(resp);
                }
                if ui
                    .keys()
                    .iter()
                    .any(|k| k.key == Key::Char('v') && k.mods.command())
                {
                    self.ctrl_v_keys_seen += 1;
                    if self.request_on_ctrl_v {
                        // Mimics `morf-kit-entry` requesting clipboard when sync paste wasn't ready.
                        ui.request_clipboard();
                    }
                }
                if self.focus_b_on_enter && ui.keys().iter().any(|k| k.key == Key::Enter) {
                    ui.focus("field_b");
                }
                if std::mem::take(&mut self.request_read_once) {
                    ui.request_clipboard();
                }
                col([
                    block(120.0, 40.0)
                        .control(morf::A11y::new("field_a", "textbox"))
                        .id("field_a"),
                    block(120.0, 40.0)
                        .control(morf::A11y::new("field_b", "textbox"))
                        .id("field_b"),
                ])
                .gap(4.0)
            }
        }

        let mut ed = open_ed(200, 120, 1.0, AsyncPasteView::default());
        let m0 = NativeMods::default();
        let cmd = NativeMods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..NativeMods::default()
        };

        // (a) Async PasteShortcut suppresses synchronous Ctrl+V on focused text fields (so
        //     `morf-kit-entry` does not latch stuck `pending_paste`), emits `paste` ONCE, and does
        //     NOT populate `clipboard` or `clipboard_ready`.
        ed.driver.ui_mut().focus("field_a");
        ed.driver.view_mut().request_on_ctrl_v = true;
        let _ = ed.tick(1.0 / 60.0).expect("focus field_a");
        let (tx1, rx1) = std::sync::mpsc::channel();
        ed.window_mut().set_headless_pending_clipboard(Some(rx1));
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('v'),
            code: None,
            text: "v".into(),
            mods: cmd,
            repeat: false,
        });
        let _ = ed.tick(1.0 / 60.0).expect("ctrl+v pending tick");
        assert_eq!(
            ed.driver().view().ctrl_v_keys_seen,
            0,
            "synchronous Ctrl+V must be suppressed while async paste is in flight on a text field"
        );
        tx1.send(Some("REMOTE_PASTE".into())).expect("send paste");
        assert!(ed.tick(1.0 / 60.0).expect("paste delivery tick"));
        assert_eq!(ed.driver().view().pastes, vec!["REMOTE_PASTE"]);
        assert!(
            ed.driver().view().clip_reads.is_empty() && ed.driver().view().clipboard_ins.is_empty(),
            "async PasteShortcut must NOT duplicate into clipboard or clipboard_ready"
        );

        // (b) Async ClipboardRead emits `clipboard` ONCE and does NOT populate `paste`.
        let (tx2, rx2) = std::sync::mpsc::channel();
        ed.window_mut().set_headless_pending_clipboard(Some(rx2));
        ed.driver.view_mut().request_read_once = true;
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("request clipboard tick");
        tx2.send(Some("CLIP_ONLY".into())).expect("send clip");
        assert!(ed.tick(1.0 / 60.0).expect("clip delivery tick"));
        assert_eq!(
            ed.driver().view().clip_reads,
            vec![Some("CLIP_ONLY".into())]
        );
        assert_eq!(
            ed.driver().view().pastes,
            vec!["REMOTE_PASTE"],
            "async ClipboardRead must NOT populate paste"
        );

        // (c) Overlapping ClipboardRead followed by PasteShortcut in the SAME focus epoch:
        //     neither swallows the other, and each delivers on its own separate Input/frame.
        let (tx_read, rx_read) = std::sync::mpsc::channel();
        let (tx_paste, rx_paste) = std::sync::mpsc::channel();
        ed.window_mut()
            .set_headless_pending_clipboard(Some(rx_read));
        ed.window_mut()
            .set_headless_pending_clipboard(Some(rx_paste));
        ed.driver.view_mut().request_read_once = true;
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("start overlapping read");
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('v'),
            code: None,
            text: "v".into(),
            mods: cmd,
            repeat: false,
        });
        let _ = ed.tick(1.0 / 60.0).expect("start overlapping paste");
        tx_read
            .send(Some("OVERLAP_READ".into()))
            .expect("send overlap read");
        tx_paste
            .send(Some("OVERLAP_PASTE".into()))
            .expect("send overlap paste");
        assert!(ed.tick(1.0 / 60.0).expect("deliver overlapping jobs"));
        assert_eq!(
            ed.driver().view().pastes,
            vec!["REMOTE_PASTE", "OVERLAP_PASTE"],
            "pending ClipboardRead must NOT swallow a subsequent PasteShortcut"
        );
        assert_eq!(
            ed.driver().view().clip_reads,
            vec![Some("CLIP_ONLY".into()), Some("OVERLAP_READ".into())],
            "overlapping ClipboardRead must still deliver its own response"
        );
        assert_eq!(
            ed.driver().view().same_frame_dual_delivery,
            0,
            "a single Input/frame must NEVER carry both paste and clipboard"
        );

        // (d) Queued Tab + async paste completing in the SAME tick drops the stale reply
        //     so field_b NEVER receives field_a's paste (R10-B).
        let (tx_tab, rx_tab) = std::sync::mpsc::channel();
        ed.window_mut().set_headless_pending_clipboard(Some(rx_tab));
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('v'),
            code: None,
            text: "v".into(),
            mods: cmd,
            repeat: false,
        });
        let _ = ed.tick(1.0 / 60.0).expect("start paste before queued Tab");
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Tab,
            code: None,
            text: String::new(),
            mods: m0,
            repeat: false,
        });
        tx_tab
            .send(Some("STALE_TAB_PASTE".into()))
            .expect("send stale tab paste");
        let _ = ed.tick(1.0 / 60.0).expect("same-tick Tab + paste reply");
        let _ = ed.tick(1.0 / 60.0).expect("follow-up tick after Tab");
        assert_eq!(
            ed.driver().ui().focused_id(),
            Some(morf::Id::of("field_b")),
            "Tab must advance focus to field_b"
        );
        assert_eq!(
            ed.driver().view().pastes,
            vec!["REMOTE_PASTE", "OVERLAP_PASTE"],
            "same-tick queued Tab must drop stale async paste before delivery to field_b"
        );

        // (e) Queued view-driven focus shift (Enter -> ui.focus("field_b")) + async paste
        //     completing in the SAME tick also defers delivery past advance() and drops stale text.
        ed.driver.ui_mut().focus("field_a");
        ed.driver.view_mut().focus_b_on_enter = true;
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("refocus field_a");
        let (tx_enter, rx_enter) = std::sync::mpsc::channel();
        ed.window_mut()
            .set_headless_pending_clipboard(Some(rx_enter));
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('v'),
            code: None,
            text: "v".into(),
            mods: cmd,
            repeat: false,
        });
        let _ = ed
            .tick(1.0 / 60.0)
            .expect("start paste before queued Enter");
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Enter,
            code: None,
            text: String::new(),
            mods: m0,
            repeat: false,
        });
        tx_enter
            .send(Some("STALE_ENTER_PASTE".into()))
            .expect("send stale enter paste");
        let _ = ed.tick(1.0 / 60.0).expect("same-tick Enter + paste reply");
        let _ = ed.tick(1.0 / 60.0).expect("follow-up tick after Enter");
        assert_eq!(
            ed.driver().ui().focused_id(),
            Some(morf::Id::of("field_b")),
            "view-driven Enter must move focus to field_b"
        );
        assert_eq!(
            ed.driver().view().pastes,
            vec!["REMOTE_PASTE", "OVERLAP_PASTE"],
            "queued view-driven focus change must invalidate ready async paste before delivery"
        );

        // (f) Programmatic focus change before async completion also drops the stale reply.
        ed.driver.ui_mut().focus("field_a");
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("refocus field_a 2");
        let (tx3, rx3) = std::sync::mpsc::channel();
        ed.window_mut().set_headless_pending_clipboard(Some(rx3));
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('v'),
            code: None,
            text: "v".into(),
            mods: cmd,
            repeat: false,
        });
        let _ = ed.tick(1.0 / 60.0).expect("ctrl+v pending 3");
        ed.driver.ui_mut().focus("field_b");
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("focus switch tick");
        tx3.send(Some("STALE_TEXT".into())).expect("send stale");
        let _ = ed.tick(1.0 / 60.0).expect("post-stale tick");
        assert_eq!(
            ed.driver().view().pastes,
            vec!["REMOTE_PASTE", "OVERLAP_PASTE"],
            "stale async paste after programmatic focus transfer must be dropped"
        );
        ed.close();
    }

    #[test]
    fn rejected_focus_request_retries_once_on_attach_or_expose_and_stays_bounded() {
        let mut ed = open_ed(240, 100, 1.0, TextEditView::default());
        let m0 = NativeMods::default();

        // 1. Transient rejection during initial attach -> succeeds on Expose without an extra click.
        ed.window_mut()
            .set_headless_focus_request_result(Some(false));
        ed.driver.ui_mut().focus("preset_name");
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("initial focus attempt");
        assert!(!ed.keyboard_focused && ed.focus_requested);
        assert_eq!(ed.window().headless_focus_request_count(), 1);

        // Ordinary tick without attach/expose must NOT busy-loop or re-request focus.
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("idle tick");
        assert_eq!(
            ed.window().headless_focus_request_count(),
            1,
            "rejected focus request must not retry on ordinary ticks"
        );

        // Window becomes active/exposed -> single bounded retry succeeds without another click.
        ed.window_mut().set_headless_focus_request_result(None);
        ed.window_mut().push_event(NativeEvent::Expose);
        let _ = ed.tick(1.0 / 60.0).expect("expose retry tick");
        assert!(
            ed.keyboard_focused && !ed.focus_requested,
            "positive Expose edge must retry focus once and acquire keyboard focus"
        );
        assert_eq!(ed.window().headless_focus_request_count(), 2);

        // 2. Repeated automatic non-user edges remain strictly capped at 1 retry per logical focus epoch.
        ed.release_focus_to_parent();
        ed.driver.ui_mut().blur();
        let _ = ed.tick(1.0 / 60.0).expect("blur tick");
        ed.window_mut()
            .set_headless_focus_request_result(Some(false));
        let count_before = ed.window().headless_focus_request_count();
        ed.driver.ui_mut().focus("preset_name");
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("initial attempt epoch 2");
        assert_eq!(ed.window().headless_focus_request_count(), count_before + 1);

        for _ in 0..5 {
            ed.window_mut().push_event(NativeEvent::Expose);
            let _ = ed.tick(1.0 / 60.0).expect("repeated expose");
            ed.set_visible(true);
        }
        assert_eq!(
            ed.window().headless_focus_request_count(),
            count_before + 2,
            "automatic non-user focus retries must be strictly capped at 1 per logical focus epoch"
        );

        // 3. Explicit fresh user PointerDown performs at most 1 deliberate request per click and
        //    never re-arms automatic Expose/visibility retries within the same logical focus epoch.
        let r = ed
            .driver()
            .ui()
            .rect("preset_name")
            .expect("preset_name rect");
        let (px, py) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, px, py, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, m0));
        let _ = ed.tick(1.0 / 60.0).expect("explicit click focus request");
        assert_eq!(
            ed.window().headless_focus_request_count(),
            count_before + 3,
            "an explicit user click may re-request focus at most once"
        );
        for _ in 0..3 {
            ed.window_mut().push_event(NativeEvent::Expose);
            let _ = ed.tick(1.0 / 60.0).expect("post-click expose");
            ed.set_visible(true);
        }
        assert_eq!(
            ed.window().headless_focus_request_count(),
            count_before + 3,
            "an explicit user click must NOT re-arm automatic retries in the same focus epoch"
        );
        ed.close();
    }

    static NEXT_UI_HEALTH_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct IdleTestView;
    impl View for IdleTestView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(160.0, 80.0)
        }
    }

    #[test]
    fn ui_health_e2e_dead_click_with_negative_controls_and_zero_pii_leak() {
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
            sanitize_ui_health_stage, sanitize_ui_health_token, take_pending_crash_reports_in,
        };

        let _lock = DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!(
            "morf_ui_health_dead_click_{}_{}",
            std::process::id(),
            NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        #[derive(Default)]
        struct ButtonsView {
            toggled: bool,
        }
        impl View for ButtonsView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if ui.clicked("working_toggle_btn") {
                    self.toggled = !self.toggled;
                }
                let good_bg = if self.toggled {
                    Color::from_rgb8(50, 200, 80)
                } else {
                    Color::from_rgb8(80, 80, 80)
                };
                morf::col![
                    block(120.0, 32.0)
                        .id("secret_dead_btn_pii")
                        .cursor(morf::prelude::Cursor::Pointer)
                        .fill(Color::from_rgb8(100, 100, 100)),
                    block(120.0, 32.0)
                        .id("working_toggle_btn")
                        .cursor(morf::prelude::Cursor::Pointer)
                        .fill(good_bg),
                    block(120.0, 32.0)
                        .id("disabled_btn")
                        .cursor(morf::prelude::Cursor::Pointer)
                        .disabled()
                        .fill(Color::from_rgb8(50, 50, 50)),
                ]
            }
        }

        let plugin_id = "com.matari.test.ui_health.dead_click";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "UiHealthDeadClick".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Clap,
                host_name: "TestHost".to_owned(),
            },
        );

        let mut ed = open_ed(240, 140, 1.0, ButtonsView::default());
        ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_clock_ms(Some(0));
        let _ = ed.tick(0.0).expect("initial build");

        let m0 = NativeMods::default();
        let center = |ed: &MorfEditor<ButtonsView>, id: &str| {
            let r = ed.driver().ui().rect(id).expect("button rect");
            (r.x + r.w * 0.5, r.y + r.h * 0.5)
        };
        let (dx, dy) = center(&ed, "secret_dead_btn_pii");
        let (gx, gy) = center(&ed, "working_toggle_btn");
        let (dis_x, dis_y) = center(&ed, "disabled_btn");

        // Negative control 1: working button clicks produce scene diffs -> zero DeadClick reports.
        let mut t = 100u64;
        for _ in 0..4 {
            ed.set_ui_health_clock_ms(Some(t));
            ed.window_mut()
                .push_event(NativeEvent::PointerDown(NativeButton::Primary, gx, gy, m0));
            ed.window_mut()
                .push_event(NativeEvent::PointerUp(NativeButton::Primary, gx, gy, m0));
            let _ = ed.tick(1.0 / 60.0).expect("working click");
            t += 600;
            ed.set_ui_health_clock_ms(Some(t));
            let _ = ed.tick(0.6).expect("working settle");
            t += 100;
        }

        // Negative control 2: disabled button clicks -> zero DeadClick reports.
        for _ in 0..4 {
            ed.set_ui_health_clock_ms(Some(t));
            ed.window_mut().push_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                dis_x,
                dis_y,
                m0,
            ));
            ed.window_mut().push_event(NativeEvent::PointerUp(
                NativeButton::Primary,
                dis_x,
                dis_y,
                m0,
            ));
            let _ = ed.tick(1.0 / 60.0).expect("disabled click");
            t += 300;
            ed.set_ui_health_clock_ms(Some(t));
            let _ = ed.tick(1.0 / 60.0).expect("disabled settle");
            t += 100;
        }

        // Negative control 3: drags (> 4 px) on dead button -> zero DeadClick reports.
        for _ in 0..4 {
            ed.set_ui_health_clock_ms(Some(t));
            ed.window_mut()
                .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
            ed.window_mut()
                .push_event(NativeEvent::PointerMove(dx + 12.0, dy, m0));
            ed.window_mut()
                .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
            let _ = ed.tick(1.0 / 60.0).expect("drag on dead btn");
            t += 300;
            ed.set_ui_health_clock_ms(Some(t));
            let _ = ed.tick(1.0 / 60.0).expect("drag settle");
            t += 100;
        }

        assert!(
            take_pending_crash_reports_in(&dir, plugin_id)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiHealth),
            "negative controls must emit zero ui_health reports"
        );

        // Positive case: 3 clean primary click pairs on dead button within 8s -> emits DeadClick.
        // Space ticks by 0.6s on settle so ui.clock_s() treats them as separate single clicks
        // (not a rapid double-click sequence).
        for _ in 0..3 {
            ed.set_ui_health_clock_ms(Some(t));
            ed.window_mut()
                .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
            ed.window_mut()
                .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
            let _ = ed.tick(1.0 / 60.0).expect("dead click");
            t += 600;
            ed.set_ui_health_clock_ms(Some(t));
            let _ = ed.tick(0.6).expect("dead click settle");
            t += 100;
        }

        let reports = take_pending_crash_reports_in(&dir, plugin_id);
        let ui_health_reports: Vec<_> = reports
            .iter()
            .filter(|r| r.report.kind == ReportKind::UiHealth)
            .collect();
        assert_eq!(
            ui_health_reports.len(),
            1,
            "3 unmatched clean clicks on dead button must emit exactly 1 UiHealth report"
        );
        let pending = ui_health_reports[0];
        let rec = pending
            .report
            .ui_health
            .as_ref()
            .expect("ui_health payload present");
        assert_eq!(rec.detector, UiHealthDetector::DeadClick);
        assert_eq!(rec.stage, "ui.health.dead_click");
        assert_eq!(rec.reason, "unmatched_primary_click");
        assert_eq!(rec.evidence_class, "input_action_gap");
        assert_eq!(rec.window_role, UiWindowRole::Main);
        assert_eq!(rec.route, UiSurfaceRoute::Embedded);
        assert_eq!(sanitize_ui_health_stage(&rec.stage), rec.stage);
        assert_eq!(sanitize_ui_health_token(&rec.reason), rec.reason);
        assert_eq!(
            sanitize_ui_health_token(&rec.evidence_class),
            rec.evidence_class
        );
        assert!(rec.primary_downs >= 3);
        assert!(rec.primary_hits >= 3);
        assert!(rec.action_acks >= 4);
        let raw_json = pending.report.to_json();
        assert!(!raw_json.contains("secret_dead_btn_pii"));
        assert!(!raw_json.contains("working_toggle_btn"));

        // Negative control 4 (S1): a fresh unbound editor opened while another SessionGuard is
        // alive in-process must NEVER inherit PROCESS_ACTIVE_SESSION or emit ui_health records.
        let mut unbound = open_ed(200, 100, 1.0, IdleTestView);
        unbound.write_clipboard("secret_unbound_clip", |_, _| false);
        assert!(
            take_pending_crash_reports_in(&dir, plugin_id)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiHealth),
            "fresh unbound MorfEditor must never emit via PROCESS_ACTIVE_SESSION fallback"
        );

        ed.close();
        unbound.close();
        drop(guard);
    }

    #[test]
    fn ui_health_e2e_clipboard_write_and_async_read_failures() {
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
            take_pending_crash_reports_in,
        };

        let _lock = DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!(
            "morf_ui_health_clipboard_{}_{}",
            std::process::id(),
            NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        #[derive(Default)]
        struct ClipView {
            copy_once: bool,
            read_once: bool,
        }
        impl View for ClipView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if std::mem::take(&mut self.copy_once) {
                    ui.set_clipboard("super_secret_clipboard_payload_1234");
                }
                if std::mem::take(&mut self.read_once) {
                    ui.request_clipboard();
                }
                let _ = ui.take_clipboard_response();
                block(160.0, 80.0).id("clip_root").focusable()
            }
        }

        let plugin_id = "com.matari.test.ui_health.clipboard";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "UiHealthClipboard".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Vst3,
                host_name: "TestHost".to_owned(),
            },
        );

        let mut ed = open_ed(160, 80, 1.0, ClipView::default());
        ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_clock_ms(Some(0));
        let _ = ed.tick(0.0).expect("initial build");

        // 1. Real clipboard_set() == false emits immediately with zero payload leakage.
        ed.window_mut()
            .set_headless_clipboard_set_result(Some(false));
        ed.driver.view_mut().copy_once = true;
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("copy failure tick");

        let reports = take_pending_crash_reports_in(&dir, plugin_id);
        let write_rep = reports
            .iter()
            .find(|r| {
                r.report.kind == ReportKind::UiHealth
                    && r.report.ui_health.as_ref().is_some_and(|u| {
                        u.detector == UiHealthDetector::ClipboardOrDialogSilentFailure
                            && u.reason == "clipboard_write_failed"
                    })
            })
            .expect("clipboard_set() == false must emit ClipboardOrDialogSilentFailure");
        let rec = write_rep.report.ui_health.as_ref().expect("ui_health");
        assert_eq!(rec.stage, "ui.health.clipboard");
        assert_eq!(rec.evidence_class, "os_clipboard_result");
        assert!(
            !write_rep
                .report
                .to_json()
                .contains("super_secret_clipboard_payload_1234")
        );

        // 2. Normal empty async clipboard (Ready(None)) & superseded focus must NOT emit.
        for i in 0..3u64 {
            ed.set_ui_health_clock_ms(Some(1_000 + i * 200));
            let (tx, rx) = std::sync::mpsc::channel();
            ed.window_mut().set_headless_pending_clipboard(Some(rx));
            ed.driver.view_mut().read_once = true;
            ed.driver.mark_dirty();
            let _ = ed.tick(1.0 / 60.0).expect("request empty clipboard");
            tx.send(None).expect("send normal empty clipboard");
            let _ = ed.tick(1.0 / 60.0).expect("deliver empty clipboard");
        }
        // Superseded focus before disconnect must NOT emit.
        for i in 0..3u64 {
            ed.set_ui_health_clock_ms(Some(3_000 + i * 200));
            let (tx, rx) = std::sync::mpsc::channel();
            ed.window_mut().set_headless_pending_clipboard(Some(rx));
            ed.driver.view_mut().read_once = true;
            ed.driver.mark_dirty();
            let _ = ed.tick(1.0 / 60.0).expect("request before focus change");
            ed.window_mut().push_event(NativeEvent::FocusChanged(false));
            let _ = ed.tick(1.0 / 60.0).expect("focus change invalidates job");
            drop(tx);
            let _ = ed.tick(1.0 / 60.0).expect("post-invalidate tick");
        }
        assert!(
            take_pending_crash_reports_in(&dir, plugin_id)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiHealth),
            "normal empty clipboard and superseded focus must emit zero reports"
        );

        // 3. Two non-empty-error async clipboard read failures (disconnect + timeout) within 30s -> emit.
        ed.set_ui_health_clock_ms(Some(5_000));
        let (tx_err, rx_err) = std::sync::mpsc::channel();
        ed.window_mut().set_headless_pending_clipboard(Some(rx_err));
        ed.driver.view_mut().read_once = true;
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("async read 1");
        drop(tx_err); // worker disconnected without response
        let _ = ed.tick(1.0 / 60.0).expect("poll disconnect 1");

        ed.set_ui_health_clock_ms(Some(6_000));
        let (_tx_hang, rx_hang) = std::sync::mpsc::channel();
        ed.window_mut()
            .set_headless_pending_clipboard(Some(rx_hang));
        ed.driver.view_mut().read_once = true;
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("async read 2");
        ed.set_ui_health_clock_ms(Some(8_500)); // > 2000ms timeout
        let _ = ed.tick(1.0 / 60.0).expect("poll timeout 2");

        let read_reports = take_pending_crash_reports_in(&dir, plugin_id);
        let read_rep = read_reports
            .iter()
            .find(|r| {
                r.report.kind == ReportKind::UiHealth
                    && r.report.ui_health.as_ref().is_some_and(|u| {
                        u.detector == UiHealthDetector::ClipboardOrDialogSilentFailure
                            && u.reason == "clipboard_read_failed"
                    })
            })
            .expect("2 async clipboard read failures/timeouts in 30s must emit");
        assert_eq!(
            read_rep.report.ui_health.as_ref().expect("ui_health").stage,
            "ui.health.clipboard"
        );

        ed.close();
        drop(guard);
    }

    #[test]
    fn ui_health_e2e_focus_request_rejected_loop_and_child_window_identity() {
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
            take_pending_crash_reports_in,
        };

        let _lock = DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!(
            "morf_ui_health_focus_{}_{}",
            std::process::id(),
            NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let plugin_id = "com.matari.test.ui_health.focus";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "UiHealthFocus".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Au,
                host_name: "TestHost".to_owned(),
            },
        );

        let mut ed = open_ed(240, 100, 1.0, TextEditView::default());
        ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_clock_ms(Some(0));
        let _ = ed.tick(0.0).expect("initial build");

        let r = ed
            .driver()
            .ui()
            .rect("preset_name")
            .expect("preset_name rect");
        let (px, py) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let m0 = NativeMods::default();

        // Negative control: single rejection that succeeds on retry emits ZERO reports.
        ed.window_mut()
            .set_headless_focus_request_result(Some(false));
        ed.set_ui_health_clock_ms(Some(100));
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, px, py, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, m0));
        let _ = ed.tick(1.0 / 60.0).expect("click 1 rejected");
        ed.window_mut()
            .set_headless_focus_request_result(Some(true));
        ed.window_mut().push_event(NativeEvent::Expose);
        let _ = ed.tick(1.0 / 60.0).expect("retry succeeded");
        assert!(
            take_pending_crash_reports_in(&dir, plugin_id)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiHealth),
            "single rejection followed by retry success must emit zero reports"
        );

        // Positive case: 2 rejected explicit user focus clicks within 5s with zero accepted edits -> emit.
        ed.release_focus_to_parent();
        ed.window_mut()
            .set_headless_focus_request_result(Some(false));
        ed.set_ui_health_clock_ms(Some(1_000));
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, px, py, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, m0));
        let _ = ed.tick(1.0 / 60.0).expect("user focus click 1");

        ed.set_ui_health_clock_ms(Some(1_800));
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, px, py, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, m0));
        let _ = ed.tick(1.0 / 60.0).expect("user focus click 2");

        let reports = take_pending_crash_reports_in(&dir, plugin_id);
        let focus_rep = reports
            .iter()
            .find(|r| {
                r.report.kind == ReportKind::UiHealth
                    && r.report.ui_health.as_ref().is_some_and(|u| {
                        u.detector == UiHealthDetector::FocusRequestRejectedLoop
                            && u.reason == "focus_request_rejected"
                    })
            })
            .expect("2 rejected user focus clicks on text field within 5s must emit");
        let rec = focus_rep.report.ui_health.as_ref().expect("ui_health");
        assert_eq!(rec.stage, "ui.health.focus");
        assert_eq!(rec.evidence_class, "native_responder_gap");
        assert!(!focus_rep.report.to_json().contains("preset_name"));

        // Verify child window manager stamps explicit FloatingWindowRole (NOT title sniffing),
        // NativeChild route, and ordinal.
        let mut mgr = crate::PluginWindowManager::new(morf_os::WindowCaps {
            windows: true,
            ..morf_os::WindowCaps::default()
        });
        mgr.bind_diagnostics_session(guard.handle());
        // Localized German title + explicit FloatingWindowRole::Settings -> UiWindowRole::Settings.
        let req_settings = morf_os::WindowRequest {
            title: "Einstellungen".to_owned(),
            size: (320, 240),
            min_size: (200, 160),
            resizable: true,
            backdrop: Backdrop::Opaque,
            placement: morf_os::Placement::Centered,
            focus: true,
        };
        let opened_settings = mgr
            .open_with_view_role(
                ed.window(),
                req_settings,
                morf_os::FloatingWindowRole::Settings,
                UserIntent::from_input(1, 1),
                IdleTestView,
            )
            .expect("open child settings window");
        assert_eq!(opened_settings.id.get(), 1);
        let child_ctx = mgr
            .child_ui_health_context(opened_settings.id)
            .expect("child ui_health context");
        assert_eq!(child_ctx.window_role, UiWindowRole::Settings);
        assert_eq!(child_ctx.route, UiSurfaceRoute::NativeChild);
        assert_eq!(child_ctx.window_ordinal, 1);
        assert!(child_ctx.surface_epoch >= 1);

        // English "Audio Settings" title without explicit role -> defaults to Popup (no sniffing!).
        let req_default = morf_os::WindowRequest {
            title: "Audio Settings".to_owned(),
            size: (320, 240),
            min_size: (200, 160),
            resizable: true,
            backdrop: Backdrop::Opaque,
            placement: morf_os::Placement::Centered,
            focus: true,
        };
        let opened_default = mgr
            .open_with_view(
                ed.window(),
                req_default,
                UserIntent::from_input(2, 2),
                IdleTestView,
            )
            .expect("open default popup child");
        let default_ctx = mgr
            .child_ui_health_context(opened_default.id)
            .expect("default popup context");
        assert_eq!(default_ctx.window_role, UiWindowRole::Popup);
        assert_eq!(default_ctx.window_ordinal, 2);

        // Explicit Inspector role maps cleanly to UiWindowRole::Popup.
        let req_inspector = morf_os::WindowRequest {
            title: "Inspector".to_owned(),
            size: (320, 240),
            min_size: (200, 160),
            resizable: true,
            backdrop: Backdrop::Opaque,
            placement: morf_os::Placement::Centered,
            focus: true,
        };
        let opened_inspector = mgr
            .open_with_view_role(
                ed.window(),
                req_inspector,
                morf_os::FloatingWindowRole::Inspector,
                UserIntent::from_input(3, 3),
                IdleTestView,
            )
            .expect("open inspector child");
        assert_eq!(
            mgr.child_ui_health_context(opened_inspector.id)
                .expect("inspector context")
                .window_role,
            UiWindowRole::Popup
        );
        mgr.close_all();

        ed.close();
        drop(guard);
    }

    #[test]
    fn ui_health_e2e_tiny_viewport_and_frame_stall() {
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
            take_pending_crash_reports_in,
        };

        let _lock = DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!(
            "morf_ui_health_vp_stall_{}_{}",
            std::process::id(),
            NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let plugin_id = "com.matari.test.ui_health.vp_stall";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "UiHealthVpStall".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Standalone,
                host_name: "TestHost".to_owned(),
            },
        );

        let mut ed = open_ed(800, 500, 1.0, IdleTestView);
        ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Standalone, 0);
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_clock_ms(Some(0));
        let _ = ed.tick(0.0).expect("initial build");

        // Tiny viewport while explicitly hidden must NOT emit.
        let tiny_vis = morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 0x2,
            view_w: 1,
            view_h: 500,
            layer_w: 1,
            layer_h: 500,
            drawable_w: 1,
            drawable_h: 500,
        };
        ed.window_mut()
            .set_headless_visibility_snapshot(Some(tiny_vis));
        ed.set_visible(false);
        for ts in [1_000u64, 2_500, 4_500] {
            ed.set_ui_health_clock_ms(Some(ts));
            let _ = ed.tick(1.0 / 60.0).expect("hidden tick");
        }
        assert!(
            take_pending_crash_reports_in(&dir, plugin_id)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiHealth),
            "explicitly hidden tiny viewport must emit zero reports"
        );

        // Visible eligible tiny viewport across >= 3 snapshots spanning >= 3_000 ms -> emits!
        ed.set_visible(true);
        for ts in [10_000u64, 11_500, 13_200] {
            ed.set_ui_health_clock_ms(Some(ts));
            let _ = ed.tick(1.0 / 60.0).expect("visible tiny tick");
        }
        let vp_reports = take_pending_crash_reports_in(&dir, plugin_id);
        let vp_rep = vp_reports
            .iter()
            .find(|r| {
                r.report.kind == ReportKind::UiHealth
                    && r.report.ui_health.as_ref().is_some_and(|u| {
                        u.detector == UiHealthDetector::StuckZeroOrTinyViewport
                            && u.reason == "tiny_viewport_while_visible"
                    })
            })
            .expect("visible tiny viewport across 3 snapshots / 3s must emit");
        let vp_rec = vp_rep.report.ui_health.as_ref().expect("ui_health");
        assert_eq!(vp_rec.expected_size, [800, 500]);
        assert_eq!(vp_rec.actual_size, [1, 500]);
        assert_eq!(vp_rec.route, UiSurfaceRoute::Standalone);
        assert!(vp_rec.surface_epoch >= 2);

        // Restore normal viewport and test MainThreadFrameStall on active interaction tick.
        ed.window_mut().set_headless_visibility_snapshot(None);
        ed.set_ui_health_clock_ms(Some(20_000));
        ed.set_ui_health_frame_ms_override(Some(2_400));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(20.0, 20.0, NativeMods::default()));
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("stalled active tick");

        let stall_reports = take_pending_crash_reports_in(&dir, plugin_id);
        let stall_rep = stall_reports
            .iter()
            .find(|r| {
                r.report.kind == ReportKind::UiHealth
                    && r.report.ui_health.as_ref().is_some_and(|u| {
                        u.detector == UiHealthDetector::MainThreadFrameStall
                            && u.reason == "frame_budget_exceeded"
                    })
            })
            .expect("2400ms active frame must emit MainThreadFrameStall");
        let stall_rec = stall_rep.report.ui_health.as_ref().expect("ui_health");
        assert_eq!(stall_rec.stage, "ui.health.frame_stall");
        assert_eq!(stall_rec.evidence_class, "frame_timing_histogram");
        assert_eq!(stall_rec.stall_bins[9], 1);

        ed.close();
        drop(guard);
    }

    #[test]
    fn ui_health_jester_regressions_session_rebind_two_editor_isolation_and_dead_click_edge_cases()
    {
        use moose_core::diagnostics::{
            SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
        };

        let _lock = DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!(
            "morf_ui_health_jester_d1_{}_{}",
            std::process::id(),
            NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let make_session = |id: &str| {
            SessionGuard::begin_in(
                &dir,
                SessionInfo {
                    plugin_id: id.to_owned(),
                    plugin_name: id.to_owned(),
                    plugin_version: "0.1.0".to_owned(),
                    git_sha: "0000000".to_owned(),
                    format: moose_core::HostFormat::Clap,
                    host_name: "TestHost".to_owned(),
                },
            )
        };
        let id_a = "com.matari.test.ui_health.jester.a";
        let id_b = "com.matari.test.ui_health.jester.b";
        let guard_a = make_session(id_a);
        let guard_b = make_session(id_b);

        // Animated meter + dead button + already-selected tab + double-click target.
        struct AnimatedMeterDeadClickView {
            frame: u32,
        }
        impl View for AnimatedMeterDeadClickView {
            fn wants_frame(&self) -> bool {
                true
            }
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                self.frame = self.frame.wrapping_add(1);
                let meter_w = 10.0 + ((self.frame % 40) as f32) * 2.0;
                morf::col![
                    block(120.0, 28.0)
                        .id("dead_beside_meter")
                        .cursor(morf::prelude::Cursor::Pointer)
                        .fill(Color::from_rgb8(90, 90, 90)),
                    block(120.0, 28.0)
                        .id("selected_tab_btn")
                        .control(morf::A11y::new("General", morf::A11yRole::Tab).value("selected"))
                        .fill(Color::from_rgb8(70, 120, 200)),
                    // Continuously mutating unrelated named animated control (NOT even A11yRole::Meter)
                    // elsewhere in the tree — must NOT mask a dead click on `dead_beside_meter`!
                    block(meter_w, 16.0)
                        .id("unrelated_animated_named_badge")
                        .fill(Color::from_rgb8(40, 220, 80)),
                ]
            }
        }

        // Editor B mutates URL / action scope every build to prove D1.1 two-editor isolation.
        struct NoisyEditorBView {
            trigger: bool,
        }
        impl View for NoisyEditorBView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                if std::mem::take(&mut self.trigger) {
                    crate::kit::open_url("https://example.com");
                    crate::ui_health::record_editor_action_ack();
                }
                block(120.0, 40.0).id("ed_b_btn")
            }
        }

        let sink_a = Rc::new(RefCell::new(Vec::new()));
        let mut ed_a = open_ed(240, 120, 1.0, AnimatedMeterDeadClickView { frame: 0 });
        ed_a.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed_a.bind_diagnostics_session(guard_a.handle());
        ed_a.set_ui_health_test_sink(Rc::clone(&sink_a));
        ed_a.set_ui_health_clock_ms(Some(0));
        let _ = ed_a.tick(0.0).expect("init ed_a");

        let sink_b = Rc::new(RefCell::new(Vec::new()));
        let mut ed_b = open_ed(160, 80, 1.0, NoisyEditorBView { trigger: false });
        ed_b.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed_b.bind_diagnostics_session(guard_b.handle());
        ed_b.set_ui_health_test_sink(Rc::clone(&sink_b));
        ed_b.set_ui_health_clock_ms(Some(0));
        let _ = ed_b.tick(0.0).expect("init ed_b");

        let m0 = NativeMods::default();
        let rect_center = |r: morf::Rect| (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let (dx, dy) = rect_center(
            ed_a.driver()
                .ui()
                .rect("dead_beside_meter")
                .expect("dead rect"),
        );
        let (tx, ty) = rect_center(
            ed_a.driver()
                .ui()
                .rect("selected_tab_btn")
                .expect("tab rect"),
        );

        // D1.2 negative control: repeated clicks on already-selected tab emit ZERO DeadClick.
        let mut t = 100u64;
        for _ in 0..4 {
            ed_a.set_ui_health_clock_ms(Some(t));
            ed_a.window_mut().push_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                tx,
                ty,
                m0,
            ));
            ed_a.window_mut()
                .push_event(NativeEvent::PointerUp(NativeButton::Primary, tx, ty, m0));
            let _ = ed_a.tick(1.0 / 60.0).expect("tab click");
            t += 300;
            ed_a.set_ui_health_clock_ms(Some(t));
            let _ = ed_a.tick(1.0 / 60.0).expect("tab settle");
            t += 300;
        }
        // D1.2 negative control: double-click sequences at 350 ms (inside 500 ms window, before
        // 550 ms settle) on dead button are excluded cleanly without premature click-1 settlement.
        for _ in 0..4 {
            ed_a.set_ui_health_clock_ms(Some(t));
            ed_a.window_mut().push_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                dx,
                dy,
                m0,
            ));
            ed_a.window_mut()
                .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
            let _ = ed_a.tick(1.0 / 60.0).expect("dbl 1");
            t += 350;
            ed_a.set_ui_health_clock_ms(Some(t));
            ed_a.window_mut().push_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                dx,
                dy,
                m0,
            ));
            ed_a.window_mut()
                .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
            let _ = ed_a.tick(1.0 / 60.0).expect("dbl 2");
            t += 700;
            ed_a.set_ui_health_clock_ms(Some(t));
            let _ = ed_a.tick(0.6).expect("dbl settle");
            t += 700;
        }
        assert!(
            sink_a.borrow().is_empty(),
            "already-selected tab clicks and 350 ms double-clicks must emit zero DeadClick"
        );

        // S1.1: accumulate 2 dead clicks under session A, rebind to session B, then 1 more click
        // must NOT fire into session B (state reset on rebind!).
        for _ in 0..2 {
            ed_a.set_ui_health_clock_ms(Some(t));
            ed_a.window_mut().push_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                dx,
                dy,
                m0,
            ));
            ed_a.window_mut()
                .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
            let _ = ed_a.tick(0.6).expect("pre-rebind click");
            t += 600;
            ed_a.set_ui_health_clock_ms(Some(t));
            let _ = ed_a.tick(0.6).expect("pre-rebind settle");
            t += 600;
        }
        ed_a.bind_diagnostics_session(guard_b.handle());
        ed_a.set_ui_health_clock_ms(Some(t));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
        let _ = ed_a.tick(0.6).expect("post-rebind click 1");
        t += 600;
        ed_a.set_ui_health_clock_ms(Some(t));
        let _ = ed_a.tick(0.6).expect("post-rebind settle 1");
        assert!(
            sink_a.borrow().is_empty() && sink_b.borrow().is_empty(),
            "session rebind must reset prior dead-click history"
        );

        // D1.1 + D1.2 positive: rebind back to A; while Editor B fires URL/param/window acks
        // AND Editor A's unrelated animated named badge mutates every frame, 3 clean clicks on
        // dead_beside_meter MUST still emit DeadClick to session A!
        ed_a.bind_diagnostics_session(guard_a.handle());
        t += 600;
        for _ in 0..3 {
            ed_a.set_ui_health_clock_ms(Some(t));
            ed_a.window_mut().push_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                dx,
                dy,
                m0,
            ));
            ed_a.window_mut()
                .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
            let _ = ed_a.tick(0.6).expect("dead click beside meter");
            // Editor B performs actions between Editor A's click and settlement!
            ed_b.driver.view_mut().trigger = true;
            ed_b.driver.mark_dirty();
            let _ = ed_b.tick(1.0 / 60.0).expect("editor B action");
            t += 600;
            ed_a.set_ui_health_clock_ms(Some(t));
            let _ = ed_a.tick(0.6).expect("dead click settle beside meter");
            t += 600;
        }
        assert!(
            sink_a
                .borrow()
                .iter()
                .any(|u| u.detector == UiHealthDetector::DeadClick),
            "Editor A must still detect DeadClick beside animating meter despite Editor B activity"
        );

        ed_a.close();
        ed_b.close();
        drop(guard_b);
        drop(guard_a);
    }

    #[test]
    fn ui_health_jester_regressions_focus_unfocused_click_unconsumed_edit_and_late_clipboard() {
        use moose_core::diagnostics::{
            SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
        };

        let _lock = DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!(
            "morf_ui_health_jester_d2_d3_{}_{}",
            std::process::id(),
            NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let plugin_id = "com.matari.test.ui_health.jester.d2d3";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "JesterD2D3".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Vst3,
                host_name: "TestHost".to_owned(),
            },
        );

        // Text field that ignores typed keys when `consume_edits == false`, and collects pastes.
        #[derive(Default)]
        struct TextBoxView {
            consume_edits: bool,
            pastes: Vec<String>,
        }
        impl View for TextBoxView {
            fn claims_key(&self, _key: &morf::Key, _mods: morf::Mods) -> bool {
                // Intentionally claims keys BEFORE logical focus lands (tests D2 pre-focus click!).
                true
            }
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if self.consume_edits {
                    let _ = ui.take_text("search_box");
                }
                if let Some(p) = ui.take_paste() {
                    self.pastes.push(p);
                }
                block(160.0, 32.0)
                    .id("search_box")
                    .control(morf::A11y::new("Search", morf::A11yRole::TextBox))
                    .fill(Color::from_rgb8(40, 40, 40))
            }
        }

        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut ed = open_ed(200, 80, 1.0, TextBoxView::default());
        ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_test_sink(Rc::clone(&sink));
        ed.window_mut()
            .set_headless_focus_request_result(Some(false));
        ed.set_ui_health_clock_ms(Some(0));
        let _ = ed.tick(0.0).expect("initial build (unfocused)");
        assert_eq!(ed.driver().ui().focused_id(), None);

        let r = ed.driver().ui().rect("search_box").expect("box rect");
        let (bx, by) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let m0 = NativeMods::default();

        // D2: Click #1 on UNFOCUSED text field while view claims keys -> rejection #1 must be
        // attributed AFTER logical focus lands on `search_box`!
        ed.set_ui_health_clock_ms(Some(100));
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
        let _ = ed
            .tick(1.0 / 60.0)
            .expect("click 1 on unfocused text field");
        assert!(ed.driver().ui().focus_is_text());

        // D2: Push a KeyDown that the broken widget IGNORES (never calls take_text) -> must NOT
        // falsely acknowledge an accepted edit!
        ed.set_ui_health_clock_ms(Some(300));
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('a'),
            code: None,
            text: "a".into(),
            mods: m0,
            repeat: false,
        });
        let _ = ed.tick(1.0 / 60.0).expect("unconsumed key tick");

        // D2: Click #2 within 5s -> MUST emit FocusRequestRejectedLoop!
        ed.set_ui_health_clock_ms(Some(800));
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
        let _ = ed.tick(1.0 / 60.0).expect("click 2 on text field");
        assert!(
            sink.borrow()
                .iter()
                .any(|u| u.detector == UiHealthDetector::FocusRequestRejectedLoop),
            "unfocused click #1 + unconsumed key + click #2 must emit FocusRequestRejectedLoop"
        );

        // D3: Non-destructive 2s timeout observation — a slow paste past 2_000 ms reports timeout
        // once, stays armed, and STILL delivers when the OS clipboard responds late!
        let cmd = NativeMods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..NativeMods::default()
        };
        let (tx_late, rx_late) = std::sync::mpsc::channel();
        ed.window_mut()
            .set_headless_pending_clipboard_result(Some(rx_late));
        ed.set_ui_health_clock_ms(Some(10_000));
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('v'),
            code: None,
            text: "v".into(),
            mods: cmd,
            repeat: false,
        });
        let _ = ed.tick(1.0 / 60.0).expect("start slow paste");
        ed.set_ui_health_clock_ms(Some(12_500)); // >= 2_000 ms diagnostic timeout
        let _ = ed
            .tick(1.0 / 60.0)
            .expect("observe timeout non-destructively");
        // Now the slow OS clipboard completes late -> MUST still deliver!
        tx_late
            .send(morf_os::ClipboardReadResult::Ready(Some(
                "LATE_PASTE_OK".into(),
            )))
            .expect("send late paste");
        ed.set_ui_health_clock_ms(Some(12_600));
        let _ = ed.tick(1.0 / 60.0).expect("deliver late paste");
        assert_eq!(
            ed.driver().view().pastes,
            vec!["LATE_PASTE_OK"],
            "diagnostic 2s timeout observation must NOT discard a late-succeeding paste"
        );

        // D3: Typed native ClipboardReadResult::Failed emits after 2 failures within 30s
        // (1 from timeout above + 1 typed Failed right now -> emits!).
        let (tx_fail, rx_fail) = std::sync::mpsc::channel();
        ed.window_mut()
            .set_headless_pending_clipboard_result(Some(rx_fail));
        ed.set_ui_health_clock_ms(Some(13_000));
        ed.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Char('v'),
            code: None,
            text: "v".into(),
            mods: cmd,
            repeat: false,
        });
        let _ = ed.tick(1.0 / 60.0).expect("start failing paste");
        tx_fail
            .send(morf_os::ClipboardReadResult::Failed)
            .expect("send typed failure");
        let _ = ed.tick(1.0 / 60.0).expect("poll typed failure");
        assert!(
            sink.borrow().iter().any(|u| {
                u.detector == UiHealthDetector::ClipboardOrDialogSilentFailure
                    && u.reason == "clipboard_read_failed"
            }),
            "timeout + typed ClipboardReadResult::Failed within 30s must emit"
        );

        // D3: Bound stale_clipboard_jobs to <= MAX_STALE_CLIPBOARD_JOBS (4).
        let mut kept_senders = Vec::new();
        for i in 0..10 {
            let (tx, rx) = std::sync::mpsc::channel::<morf_os::ClipboardReadResult>();
            kept_senders.push(tx);
            ed.push_stale_clipboard_job(morf_os::ClipboardJob::from_result_receiver(rx));
            assert!(
                ed.stale_clipboard_jobs.len() <= MAX_STALE_CLIPBOARD_JOBS,
                "stale_clipboard_jobs exceeded cap on push {i}"
            );
        }
        assert_eq!(ed.stale_clipboard_jobs.len(), MAX_STALE_CLIPBOARD_JOBS);

        ed.close();
        drop(kept_senders);
        drop(guard);
    }

    #[test]
    fn ui_health_jester_regressions_hidpi_viewport_passive_anim_modal_wait_and_cancel_builds() {
        use moose_core::diagnostics::{
            SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
        };

        let _lock = DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!(
            "morf_ui_health_jester_d4_d5_d6_{}_{}",
            std::process::id(),
            NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let plugin_id = "com.matari.test.ui_health.jester.d456";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "JesterD456".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Standalone,
                host_name: "TestHost".to_owned(),
            },
        );

        // D4: 2x HiDPI tiny viewport — expected 400x300 pt, resized to physical 4x4 px = logical 2x2 pt!
        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut ed_hidpi = open_ed(400, 300, 2.0, IdleTestView);
        ed_hidpi.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Standalone, 0);
        ed_hidpi.bind_diagnostics_session(guard.handle());
        ed_hidpi.set_ui_health_test_sink(Rc::clone(&sink));
        ed_hidpi.set_ui_health_clock_ms(Some(0));
        let _ = ed_hidpi.tick(0.0).expect("init 2x hidpi");
        // Shrink native window to physical 4x4 px at 2x scale (= logical 2x2 pt).
        ed_hidpi.window_mut().resize(4, 4);
        let vis = ed_hidpi
            .window()
            .surface_visibility_snapshot()
            .expect("headless snapshot");
        assert_eq!(
            (vis.view_w, vis.view_h),
            (2, 2),
            "4x4 px at 2x = 2x2 logical pt"
        );
        assert_eq!((vis.drawable_w, vis.drawable_h), (4, 4));
        for ts in [1_000u64, 2_600, 4_200] {
            ed_hidpi.set_ui_health_clock_ms(Some(ts));
            let _ = ed_hidpi.tick(1.0 / 60.0).expect("hidpi tiny tick");
        }
        {
            let vp_reports = sink.borrow();
            let vp_rec = vp_reports
                .iter()
                .find(|u| u.detector == UiHealthDetector::StuckZeroOrTinyViewport)
                .expect(
                    "physical 4x4 px at 2x scale (= logical 2x2 pt) must emit StuckZeroOrTinyViewport",
                );
            assert_eq!(vp_rec.expected_size, [400, 300]);
            assert_eq!(vp_rec.actual_size, [2, 2]);
        }
        sink.borrow_mut().clear();
        ed_hidpi.close();

        // D4 negative control: attached window with expected_size < 64x64 must NOT emit.
        let mut small_ed = open_ed(32, 32, 1.0, IdleTestView);
        small_ed.bind_diagnostics_session(guard.handle());
        small_ed.set_ui_health_test_sink(Rc::clone(&sink));
        small_ed.window_mut().resize(1, 1);
        for ts in [1_000u64, 2_600, 4_200] {
            small_ed.set_ui_health_clock_ms(Some(ts));
            let _ = small_ed.tick(1.0 / 60.0).expect("small expected tick");
        }
        assert!(
            sink.borrow().is_empty(),
            "expected_size < 64x64 must NOT bypass 64x64 floor even when attached"
        );
        small_ed.close();

        // D5: Passive animation (no user input) and modal-suspended active tick must NOT emit.
        struct PassiveAndModalView {
            enter_modal: bool,
        }
        impl View for PassiveAndModalView {
            fn wants_frame(&self) -> bool {
                true
            }
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                if std::mem::take(&mut self.enter_modal) {
                    let _modal_guard = crate::suspend_ui_health_modal_wait();
                }
                block(200.0, 120.0).id("passive_root")
            }
        }
        let mut ed_stall = open_ed(200, 120, 1.0, PassiveAndModalView { enter_modal: false });
        ed_stall.bind_diagnostics_session(guard.handle());
        ed_stall.set_ui_health_test_sink(Rc::clone(&sink));
        ed_stall.set_ui_health_clock_ms(Some(0));
        let _ = ed_stall.tick(0.0).expect("init stall ed");

        // Passive animation only (no user input) + 2_500 ms frame -> ZERO stall emission!
        ed_stall.set_ui_health_clock_ms(Some(1_000));
        ed_stall.set_ui_health_frame_ms_override(Some(2_500));
        let _ = ed_stall.tick(1.0 / 60.0).expect("passive anim slow tick");

        // Active user input WITH blocking modal wait guard + 2_500 ms frame -> ZERO stall emission!
        ed_stall.set_ui_health_clock_ms(Some(2_000));
        ed_stall.set_ui_health_frame_ms_override(Some(2_500));
        ed_stall.driver.view_mut().enter_modal = true;
        ed_stall.window_mut().push_event(NativeEvent::PointerMove(
            20.0,
            20.0,
            NativeMods::default(),
        ));
        let _ = ed_stall
            .tick(1.0 / 60.0)
            .expect("modal suspended active tick");

        assert!(
            sink.borrow().is_empty(),
            "passive animation and modal-suspended ticks must emit zero MainThreadFrameStall"
        );
        ed_stall.close();

        // D6.1: Geometry-lane-only frames (full_build == false) do NOT count toward cancel watch,
        // while a static surviving capture requests a genuine 2nd full build once >= 250 ms elapses.
        let mut mon = crate::ui_health::UiHealthMonitor::new(
            crate::ui_health::UiHealthContext::default(),
            [400, 300],
        );
        mon.on_cancel_or_buttons_clear(1_000);
        // 1 genuine full build.
        assert!(
            mon.on_cancel_watch_step(1_016, true, true, true, true)
                .is_none()
        );
        // 5 geometry-lane-only frames (`built == false`) spanning > 250 ms must NOT emit!
        for step in 1..=5u64 {
            assert!(
                mon.on_cancel_watch_step(1_016 + step * 100, true, false, true, true)
                    .is_none(),
                "geometry-lane-only frame must not count as a genuine full build"
            );
        }
        assert!(
            mon.needs_followup_full_build(1_600, true, true),
            "static surviving capture must schedule a genuine 2nd full build"
        );
        let rec = mon
            .on_cancel_watch_step(1_600, true, true, true, true)
            .expect("2nd genuine full build >= 250ms after cancel must emit");
        assert_eq!(rec.detector, UiHealthDetector::TouchOrPointerCancelStuck);

        drop(guard);
    }

    #[test]
    fn ui_health_round2_regressions_wake_deadlines_field_b_focus_eviction_and_drag_modal_suspend() {
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
            take_pending_crash_reports_in,
        };

        let _lock = DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!(
            "morf_ui_health_r2_{}_{}",
            std::process::id(),
            NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let plugin_id = "com.matari.test.ui_health.round2";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "UiHealthR2".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Clap,
                host_name: "TestHost".to_owned(),
            },
        );
        let refresh = Duration::from_millis(16);
        let m0 = NativeMods::default();

        // 1. S1: Unbound PluginEditor opened while another SessionGuard is alive in-process
        // (`PROCESS_ACTIVE_SESSION` active) MUST NOT inherit `PROCESS_ACTIVE_SESSION` for ui_health_v1!
        {
            use moose_core::Editor as _;
            let mut plugin_ed = crate::plugin::PluginEditor::new(
                "UnboundPluginS1",
                (200, 120),
                (100, 80),
                |_ctx| IdleTestView,
            );
            let win = NativeWindow::open(ParentWindow::Headless, 200, 120, "UnboundPluginS1")
                .expect("headless win");
            let ctx = moose_core::editor::for_test_params(Arc::new(
                moose_params::DynamicParams::<0>::new(),
            ));
            plugin_ed.open_embedded_window(Ok(win), ctx);
            // Trigger an immediate clipboard write failure on the unbound editor's underlying MorfEditor.
            let ran = plugin_ed.with_active_embedded_editor_for_test(|ed| {
                ed.write_clipboard("secret_unbound_plugin_clip", |_, _| false);
            });
            assert!(ran.is_some(), "embedded editor should be active");
            plugin_ed.close();
            assert!(
                take_pending_crash_reports_in(&dir, plugin_id)
                    .into_iter()
                    .all(|r| r.report.kind != ReportKind::UiHealth),
                "unbound PluginEditor must NEVER promote PROCESS_ACTIVE_SESSION into ui_health_v1"
            );

            // S1 non-sticky explicit ownership: reusing an explicitly bound `PluginWindowManager`
            // with an implicit `EditorWindows` slot MUST clear stale explicit ownership on both
            // existing and newly opened popups so neither emits `ui_health_v1` to either session!
            let plugin_id_a = "com.matari.test.ui_health.round3.s1_mgr_a";
            let guard_a = SessionGuard::begin_in(
                &dir,
                SessionInfo {
                    plugin_id: plugin_id_a.to_owned(),
                    plugin_name: "MgrExplicitA".to_owned(),
                    plugin_version: "0.1.0".to_owned(),
                    git_sha: "0000000".to_owned(),
                    format: moose_core::HostFormat::Clap,
                    host_name: "TestHost".to_owned(),
                },
            );
            let owner = NativeWindow::open(ParentWindow::Headless, 200, 120, "OwnerS1")
                .expect("owner headless");
            let full_caps = morf_os::WindowCaps {
                windows: true,
                ..morf_os::WindowCaps::default()
            };
            let mut mgr = crate::plugin::PluginWindowManager::new(full_caps);
            mgr.bind_diagnostics_session(guard_a.handle());
            let mut owner_ed = open_ed(200, 120, 1.0, IdleTestView);
            owner_ed
                .handle_event(NativeEvent::PointerDown(
                    NativeButton::Primary,
                    10.0,
                    10.0,
                    m0,
                ))
                .expect("intent down");
            let intent_a = owner_ed.take_user_intent().expect("intent A");
            let req = morf_os::WindowRequest {
                title: "ExistingChild".to_owned(),
                size: (180, 100),
                min_size: (100, 80),
                resizable: true,
                backdrop: morf_os::Backdrop::Opaque,
                placement: morf_os::Placement::Centered,
                focus: false,
            };
            let existing_id = mgr
                .open_with_view_role(
                    &owner,
                    req.clone(),
                    morf_os::FloatingWindowRole::Settings,
                    intent_a,
                    IdleTestView,
                )
                .expect("open explicit child")
                .id;
            // Create a fresh implicit `EditorWindows` while `guard_b` (`PROCESS_ACTIVE_SESSION`)
            // is active (no explicit TLS scope), and flush a new popup into the reused `mgr`.
            let plugin_id_b = "com.matari.test.ui_health.round3.s1_implicit_b";
            let guard_b = SessionGuard::begin_in(
                &dir,
                SessionInfo {
                    plugin_id: plugin_id_b.to_owned(),
                    plugin_name: "ImplicitB".to_owned(),
                    plugin_version: "0.1.0".to_owned(),
                    git_sha: "0000000".to_owned(),
                    format: moose_core::HostFormat::Clap,
                    host_name: "TestHost".to_owned(),
                },
            );
            let implicit_wins = crate::plugin::EditorWindows::headless(full_caps);
            owner_ed
                .handle_event(NativeEvent::PointerDown(
                    NativeButton::Primary,
                    10.0,
                    10.0,
                    m0,
                ))
                .expect("intent down 2");
            let intent_b = owner_ed.take_user_intent().expect("intent B");
            let open_reply = implicit_wins.queue_open_with_role(
                req,
                morf_os::FloatingWindowRole::Popup,
                intent_b,
                IdleTestView,
            );
            assert!(implicit_wins.flush_into(&mut mgr, &owner));
            let new_id = open_reply
                .take()
                .expect("reply ready")
                .expect("open implicit child")
                .id;
            // Both the pre-existing child and the newly opened child MUST have cleared explicit
            // `ui_health_session` -> clipboard write failure emits ZERO reports to A or B!
            assert!(
                mgr.with_child_editor_for_test(existing_id, |ed| {
                    ed.write_clipboard("secret_reused_existing", |_, _| false);
                })
                .is_some()
            );
            assert!(
                mgr.with_child_editor_for_test(new_id, |ed| {
                    ed.write_clipboard("secret_reused_new", |_, _| false);
                })
                .is_some()
            );
            mgr.close_all();
            owner_ed.close();
            assert!(
                take_pending_crash_reports_in(&dir, plugin_id_a)
                    .into_iter()
                    .all(|r| r.report.kind != ReportKind::UiHealth),
                "reusing explicit manager with implicit slot must clear stale explicit ownership on session A"
            );
            assert!(
                take_pending_crash_reports_in(&dir, plugin_id_b)
                    .into_iter()
                    .all(|r| r.report.kind != ReportKind::UiHealth),
                "reusing explicit manager with implicit slot must NOT promote implicit session B into ui_health_v1"
            );
            drop(guard_b);
            drop(guard_a);
        }

        // 2. D1 + D6.1: Completely static MorfEditor schedules real wake deadlines through
        // `autonomous_wake_delay` -> `wants_frame` -> `tick`, settles DeadClick and CancelStuck
        // with zero unrelated user input, and returns to 0 Hz sleep (`None`) once settled.
        struct StaticDeadAndCancelView;
        impl View for StaticDeadAndCancelView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(120.0, 32.0)
                    .id("static_dead_btn")
                    .cursor(morf::prelude::Cursor::Pointer)
                    .fill(Color::from_rgb8(110, 110, 110))
            }
        }
        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut ed_static = open_ed(240, 120, 1.0, StaticDeadAndCancelView);
        ed_static.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed_static.bind_diagnostics_session(guard.handle());
        ed_static.set_ui_health_test_sink(Rc::clone(&sink));
        ed_static.set_ui_health_clock_ms(Some(0));
        let _ = ed_static.tick(0.0).expect("init static");
        assert_eq!(
            ed_static.autonomous_wake_delay(Instant::now(), refresh),
            None,
            "idle static editor must sleep at 0 Hz"
        );
        let r_dead = ed_static
            .driver()
            .ui()
            .rect("static_dead_btn")
            .expect("dead rect");
        let (dx, dy) = (r_dead.x + r_dead.w * 0.5, r_dead.y + r_dead.h * 0.5);
        let mut t = 1_000u64;
        for _ in 0..3 {
            ed_static.set_ui_health_clock_ms(Some(t));
            ed_static.window_mut().push_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                dx,
                dy,
                m0,
            ));
            ed_static.window_mut().push_event(NativeEvent::PointerUp(
                NativeButton::Primary,
                dx,
                dy,
                m0,
            ));
            let _ = ed_static.tick(1.0 / 60.0).expect("static click build 1");
            // Editor MUST schedule a real autonomous wake for the 550 ms settle deadline!
            let wake = ed_static
                .autonomous_wake_delay(Instant::now(), refresh)
                .expect("static editor with pending DeadClick must schedule autonomous wake");
            assert_eq!(
                wake,
                Duration::from_millis(crate::ui_health::DEAD_CLICK_ACK_MIN_MS)
            );
            // Advance clock by the scheduled wake delay with ZERO extra user input.
            t += wake.as_millis() as u64;
            ed_static.set_ui_health_clock_ms(Some(t));
            assert!(
                ed_static.wants_frame(),
                "static editor must want a follow-up full build once wake deadline arrives"
            );
            let _ = ed_static
                .tick(1.0 / 60.0)
                .expect("autonomous follow-up full build 2");
            assert_eq!(
                ed_static.autonomous_wake_delay(Instant::now(), refresh),
                None,
                "after settling, static editor returns to 0 Hz sleep"
            );
            t += 700;
        }
        assert!(
            sink.borrow()
                .iter()
                .any(|u| u.detector == UiHealthDetector::DeadClick),
            "static editor wake path must settle and emit DeadClick without unrelated input"
        );
        sink.borrow_mut().clear();

        // D6.1 real editor wake path: press to acquire pointer capture, then inject an
        // authoritative PointerCancel / buttons-clear watch while pointer capture survives on a
        // static editor -> editor schedules 250 ms autonomous wake -> follow-up full build emits!
        t += 1_000;
        ed_static.set_ui_health_clock_ms(Some(t));
        ed_static.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            dx,
            dy,
            m0,
        ));
        let _ = ed_static.tick(1.0 / 60.0).expect("acquire capture");
        assert!(ed_static.driver().ui().has_pointer_capture());
        // Simulate a buggy cancel path where native buttons clear & cancel watch arms while UI
        // pointer capture remains stuck after build #1.
        ed_static.input.buttons = Default::default();
        ed_static.ui_health.on_cancel_or_buttons_clear(t);
        ed_static.driver.mark_dirty();
        let _ = ed_static.tick(1.0 / 60.0).expect("cancel build 1");
        let cancel_wake = ed_static
            .autonomous_wake_delay(Instant::now(), refresh)
            .expect("static editor with surviving capture must schedule 250 ms wake");
        assert_eq!(
            cancel_wake,
            Duration::from_millis(crate::ui_health::CANCEL_STUCK_MIN_MS)
        );
        t += cancel_wake.as_millis() as u64;
        ed_static.set_ui_health_clock_ms(Some(t));
        assert!(ed_static.wants_frame());
        let _ = ed_static
            .tick(1.0 / 60.0)
            .expect("autonomous cancel follow-up build 2");
        assert!(
            sink.borrow()
                .iter()
                .any(|u| u.detector == UiHealthDetector::TouchOrPointerCancelStuck),
            "static editor wake path must settle and emit TouchOrPointerCancelStuck"
        );
        sink.borrow_mut().clear();
        ed_static.close();

        // 3. D2: (a) Clicking Field B while Field A was focused attributes rejection to Field B
        // (never prematurely to Field A), and (b) ignored Backspace + focused-field cosmetic
        // repaint/geometry/IME-rect change + generic non-paste clipboard response must NOT reset
        // the rejection loop!
        struct TwoFieldsUnrelatedView {
            unrelated_dirty: bool,
            unrelated_counter: u8,
            request_non_paste_clipboard: bool,
            observed_non_paste_clipboard: Option<String>,
        }
        impl View for TwoFieldsUnrelatedView {
            fn claims_key(&self, _key: &morf::Key, _mods: morf::Mods) -> bool {
                true
            }
            fn changed(&mut self) -> bool {
                std::mem::take(&mut self.unrelated_dirty)
            }
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                self.unrelated_counter = self.unrelated_counter.wrapping_add(1);
                if std::mem::take(&mut self.request_non_paste_clipboard) {
                    ui.request_clipboard();
                }
                if let Some(Some(clip)) = ui.take_clipboard_response() {
                    self.observed_non_paste_clipboard = Some(clip);
                }
                // Mutate Field B's OWN fill color, geometry, and IME rect on every build to prove
                // cosmetic/layout/IME-rect changes on the focused field during an ignored Backspace
                // never falsely count as an accepted text edit!
                let field_b_w = 140.0 + f32::from(self.unrelated_counter % 5) * 4.0;
                let field_b_h = 28.0 + f32::from(self.unrelated_counter % 3) * 2.0;
                ui.set_ime_local_rect(
                    "field_b_secret",
                    morf::Rect::new(f32::from(self.unrelated_counter) * 2.0, 2.0, 2.0, 18.0),
                );
                morf::col![
                    block(140.0, 28.0)
                        .id("field_a_secret")
                        .focusable()
                        .control(morf::A11y::new("Field A", morf::A11yRole::TextBox))
                        .fill(Color::from_rgb8(40, 40, 40)),
                    block(field_b_w, field_b_h)
                        .id("field_b_secret")
                        .focusable()
                        .control(morf::A11y::new("Field B", morf::A11yRole::TextBox))
                        .fill(Color::from_rgb8(50 + self.unrelated_counter, 50, 50)),
                    block(80.0, 20.0)
                        .id("unrelated_status_pill")
                        .fill(Color::from_rgb8(self.unrelated_counter, 80, 120)),
                ]
            }
        }
        let mut ed_f = open_ed(
            200,
            120,
            1.0,
            TwoFieldsUnrelatedView {
                unrelated_dirty: false,
                unrelated_counter: 0,
                request_non_paste_clipboard: false,
                observed_non_paste_clipboard: None,
            },
        );
        ed_f.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed_f.bind_diagnostics_session(guard.handle());
        ed_f.set_ui_health_test_sink(Rc::clone(&sink));
        ed_f.window_mut()
            .set_headless_focus_request_result(Some(false));
        ed_f.set_ui_health_clock_ms(Some(0));
        let _ = ed_f.tick(0.0).expect("init two fields");
        let ra = ed_f.driver().ui().rect("field_a_secret").expect("rect a");
        let rb = ed_f.driver().ui().rect("field_b_secret").expect("rect b");
        let (ax, ay) = (ra.x + ra.w * 0.5, ra.y + ra.h * 0.5);
        let (bx, by) = (rb.x + rb.w * 0.5, rb.y + rb.h * 0.5);

        // Click 1 on Field A -> rejection #1 on Field A (no emit).
        ed_f.set_ui_health_clock_ms(Some(100));
        ed_f.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, ax, ay, m0));
        ed_f.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, ax, ay, m0));
        let _ = ed_f.tick(1.0 / 60.0).expect("click field A");
        assert_eq!(
            ed_f.driver().ui().focused_id(),
            Some(morf::Id::of("field_a_secret"))
        );

        // Click 1 on Field B while Field A was focused -> MUST attribute to Field B (count 1),
        // NOT prematurely to Field A (which would have falsely emitted count 2)!
        ed_f.set_ui_health_clock_ms(Some(400));
        ed_f.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
        ed_f.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
        let _ = ed_f.tick(1.0 / 60.0).expect("click field B #1");
        assert_eq!(
            ed_f.driver().ui().focused_id(),
            Some(morf::Id::of("field_b_secret"))
        );
        assert!(
            sink.borrow().is_empty(),
            "clicking Field B while Field A was focused must attribute to B, not emit on A"
        );

        // Send an ignored Backspace key + cosmetic repaint/geometry/IME-rect mutation on Field B
        // itself + a generic non-paste clipboard read response -> MUST NOT reset Field B's
        // rejection streak!
        let (clip_tx, clip_rx) = std::sync::mpsc::channel();
        clip_tx
            .send(morf_os::ClipboardReadResult::Ready(Some(
                "non_paste_clipboard_read".into(),
            )))
            .expect("send non-paste clip");
        ed_f.window_mut()
            .set_headless_pending_clipboard_result(Some(clip_rx));
        ed_f.set_ui_health_clock_ms(Some(600));
        ed_f.driver.view_mut().unrelated_dirty = true;
        ed_f.driver.view_mut().request_non_paste_clipboard = true;
        ed_f.window_mut().push_event(NativeEvent::KeyDown {
            key: NativeKey::Backspace,
            code: None,
            text: String::new(),
            mods: m0,
            repeat: false,
        });
        let _ = ed_f
            .tick(1.0 / 60.0)
            .expect("ignored backspace + focused field repaint + non-paste clip request");
        ed_f.set_ui_health_clock_ms(Some(650));
        let _ = ed_f
            .tick(1.0 / 60.0)
            .expect("deliver non-paste clipboard response");
        assert_eq!(
            ed_f.driver().view().observed_non_paste_clipboard.as_deref(),
            Some("non_paste_clipboard_read"),
            "non-paste clipboard response should be consumed without counting as an accepted edit"
        );

        // Click 2 on Field B -> rejection #2 on Field B -> MUST emit FocusRequestRejectedLoop!
        ed_f.set_ui_health_clock_ms(Some(900));
        ed_f.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
        ed_f.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
        let _ = ed_f.tick(1.0 / 60.0).expect("click field B #2");
        assert!(
            sink.borrow()
                .iter()
                .any(|u| u.detector == UiHealthDetector::FocusRequestRejectedLoop),
            "ignored key + unrelated view.changed() must NOT reset FocusRequestRejectedLoop on Field B"
        );
        sink.borrow_mut().clear();
        ed_f.close();

        // 4. D3: Evicting stale clipboard jobs backed by blocked worker threads returns immediately
        // without synchronously `.join()`ing on the UI thread.
        let mut ed_clip = open_ed(160, 80, 1.0, IdleTestView);
        let mut unblockers = Vec::new();
        let t_evict_start = Instant::now();
        for _ in 0..(MAX_STALE_CLIPBOARD_JOBS + 2) {
            let (unblock_tx, unblock_rx) = std::sync::mpsc::channel::<()>();
            let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
            let (res_tx, res_rx) = std::sync::mpsc::channel::<morf_os::ClipboardReadResult>();
            let worker = std::thread::spawn(move || {
                let _keep_tx = res_tx;
                let _ = started_tx.send(());
                let _ = unblock_rx.recv();
            });
            started_rx.recv().expect("clipboard worker started");
            ed_clip.push_stale_clipboard_job(
                morf_os::ClipboardJob::from_result_receiver_with_worker(res_rx, worker),
            );
            unblockers.push(unblock_tx);
        }
        assert!(
            t_evict_start.elapsed() < Duration::from_millis(500),
            "evicting stale ClipboardJobs must detach without blocking UI thread"
        );
        assert_eq!(ed_clip.stale_clipboard_jobs.len(), MAX_STALE_CLIPBOARD_JOBS);
        ed_clip.close();
        for tx in unblockers {
            let _ = tx.send(());
        }

        // 5. D5: Production `start_file_drag` path in `sync_frame_os` enters
        // `suspend_ui_health_modal_wait()` alongside `probe.suspend()` -> 2_500 ms frame during
        // outbound file drag emits ZERO `MainThreadFrameStall` reports.
        struct FileDragView {
            start_drag: bool,
        }
        impl View for FileDragView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                if std::mem::take(&mut self.start_drag) {
                    ui.drag_files(vec![std::path::PathBuf::from("/tmp/sample.wav")]);
                }
                block(160.0, 80.0).id("drag_root")
            }
        }
        let mut ed_drag = open_ed(160, 80, 1.0, FileDragView { start_drag: false });
        ed_drag.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
        ed_drag.bind_diagnostics_session(guard.handle());
        ed_drag.set_ui_health_test_sink(Rc::clone(&sink));
        ed_drag.set_ui_health_clock_ms(Some(0));
        let _ = ed_drag.tick(0.0).expect("init drag view");
        ed_drag.set_ui_health_clock_ms(Some(1_000));
        ed_drag.set_ui_health_frame_ms_override(Some(2_500));
        ed_drag.driver.view_mut().start_drag = true;
        ed_drag
            .window_mut()
            .push_event(NativeEvent::PointerMove(20.0, 20.0, m0));
        let _ = ed_drag.tick(1.0 / 60.0).expect("outbound file drag tick");
        assert!(
            sink.borrow().is_empty(),
            "production start_file_drag modal suspension must suppress false MainThreadFrameStall"
        );
        ed_drag.close();

        drop(guard);
    }

    #[test]
    fn wall_clock_attach_visibility_timeout_fires_once_for_detached_occluded_and_tiny_viewports() {
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, UiHealthDetector, take_pending_crash_reports_in,
        };
        use std::cell::RefCell;
        use std::rc::Rc;

        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        struct StaticView;
        impl View for StaticView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(320.0, 200.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-wall-clock-vis-timeout-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let cases = [
            (
                "com.matari.test.wall_clock.detached",
                morf_os::WindowVisibilitySnapshot {
                    view_hidden: false,
                    has_window: false,
                    occlusion_bits: 0,
                    view_w: 320,
                    view_h: 200,
                    layer_w: 320,
                    layer_h: 200,
                    drawable_w: 320,
                    drawable_h: 200,
                },
                "detached",
            ),
            (
                "com.matari.test.wall_clock.occluded",
                morf_os::WindowVisibilitySnapshot {
                    view_hidden: false,
                    has_window: true,
                    occlusion_bits: 0,
                    view_w: 320,
                    view_h: 200,
                    layer_w: 320,
                    layer_h: 200,
                    drawable_w: 320,
                    drawable_h: 200,
                },
                "occlusion_bits",
            ),
            (
                "com.matari.test.wall_clock.tiny",
                morf_os::WindowVisibilitySnapshot {
                    view_hidden: false,
                    has_window: true,
                    occlusion_bits: 0x2002,
                    view_w: 1,
                    view_h: 1,
                    layer_w: 1,
                    layer_h: 1,
                    drawable_w: 1,
                    drawable_h: 1,
                },
                "tiny_viewport",
            ),
        ];

        for (plugin_id, vis, expected_blocker) in cases {
            let guard = SessionGuard::begin_in(
                &dir,
                SessionInfo {
                    plugin_id: plugin_id.to_owned(),
                    plugin_name: "WallClockTest".to_owned(),
                    plugin_version: "0.1.0".to_owned(),
                    git_sha: "0000000".to_owned(),
                    format: moose_core::HostFormat::Au,
                    host_name: "AUHostingService".to_owned(),
                },
            );
            let sink = Rc::new(RefCell::new(Vec::new()));
            let mut ed = MorfEditor::open(ParentWindow::Headless, 320, 200, 1.0, "WC", StaticView)
                .expect("open");
            ed.bind_diagnostics_session(guard.handle());
            ed.set_ui_health_test_sink(Rc::clone(&sink));
            ed.window.set_headless_visibility_snapshot(Some(vis));

            // Before 5 s: nothing fires.
            ed.maybe_report_ui_never_visible(ed.opened_at + Duration::from_secs(4));
            assert!(!ed.wall_clock_visibility_timeout_reported);
            assert!(sink.borrow().is_empty());

            // At 5 s: wall-clock attach/visibility timeout fires even though eligible time is 0.
            ed.maybe_report_ui_never_visible(ed.opened_at + WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT);
            assert!(ed.wall_clock_visibility_timeout_reported);
            assert!(
                !ed.never_visible_reported,
                "wall-clock timeout must not consume eligible-time UiNeverVisible for {expected_blocker}"
            );
            assert_eq!(ed.eligible_elapsed, Duration::ZERO);

            // Second call at 6 s is rate-limited (fires once per open).
            ed.maybe_report_ui_never_visible(
                ed.opened_at + WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT + Duration::from_secs(1),
            );
            {
                let reports = sink.borrow();
                assert_eq!(
                    reports.len(),
                    1,
                    "wall-clock timeout must emit exactly once for {expected_blocker}"
                );
                let expected_detector = if expected_blocker == "tiny_viewport" {
                    UiHealthDetector::StuckZeroOrTinyViewport
                } else {
                    UiHealthDetector::SilentBlankOrMonochromeFrame
                };
                assert_eq!(reports[0].detector, expected_detector);
                assert_eq!(reports[0].reason, expected_blocker);
            }
            ed.close();
            drop(guard);

            let incidents = take_pending_crash_reports_in(&dir, plugin_id);
            assert!(
                incidents.iter().any(|r| {
                    r.report.kind == ReportKind::Error
                        && r.report.breadcrumbs.iter().any(|b| {
                            b.milestone.contains("ui.attach_visibility_timeout")
                                && b.detail.contains(&format!("blocker={expected_blocker}"))
                        })
                }),
                "diagnostics must record ui.attach_visibility_timeout for {expected_blocker}"
            );
        }
    }

    #[test]
    fn static_editor_tiny_viewport_schedules_bounded_wake_and_reports_stuck_tiny() {
        use moose_core::diagnostics::{SessionGuard, SessionInfo, UiHealthDetector};
        use std::cell::RefCell;
        use std::rc::Rc;

        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        struct StaticTinyView;
        impl View for StaticTinyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(400.0, 300.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-static-tiny-wake-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: "com.matari.test.static_tiny_wake".to_owned(),
                plugin_name: "StaticTinyWake".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Au,
                host_name: "TestHost".to_owned(),
            },
        );
        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            400,
            300,
            1.0,
            "Tiny",
            StaticTinyView,
        )
        .expect("open");
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_test_sink(Rc::clone(&sink));
        ed.set_ui_health_clock_ms(Some(0));
        let _ = ed.tick(0.0).expect("initial tick");

        // Shrink to 1x1 pt on a completely static/timerless editor.
        ed.window_mut().resize(1, 1);
        let mut clock_ms = 1_000u64;
        ed.set_ui_health_clock_ms(Some(clock_ms));
        let _ = ed.tick(1.0 / 60.0).expect("first tiny tick");

        // Drive exclusively via autonomous_wake_delay() to prove a static editor wakes itself.
        let mut emitted = false;
        for _ in 0..8 {
            let wake = ed.autonomous_wake_delay(Instant::now(), Duration::from_millis(16));
            let delay = wake.expect("tiny viewport must schedule a bounded wake on static editor");
            assert!(
                delay <= Duration::from_secs(1),
                "tiny viewport wake delay must be bounded to <= 1s, got {delay:?}"
            );
            clock_ms = clock_ms.saturating_add(delay.as_millis().max(1) as u64);
            ed.set_ui_health_clock_ms(Some(clock_ms));
            let _ = ed
                .tick(delay.as_secs_f64())
                .expect("scheduled tiny wake tick");
            if sink
                .borrow()
                .iter()
                .any(|r| r.detector == UiHealthDetector::StuckZeroOrTinyViewport)
            {
                emitted = true;
                break;
            }
        }
        assert!(
            emitted,
            "static editor stuck at 1x1 must emit StuckZeroOrTinyViewport via autonomous_wake_delay"
        );
        // Once reported, a static editor must settle back to 0 Hz idle.
        assert_eq!(
            ed.autonomous_wake_delay(Instant::now(), Duration::from_millis(16)),
            None,
            "static editor must return to 0 Hz idle after StuckZeroOrTinyViewport is emitted"
        );
        ed.close();
        drop(guard);
    }

    #[test]
    fn detached_static_editor_schedules_oneshot_attach_timeout_wake_and_settles_idle() {
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, UiHealthDetector, take_pending_crash_reports_in,
        };
        use std::cell::RefCell;
        use std::rc::Rc;

        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        struct StaticDetachedView;
        impl View for StaticDetachedView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(320.0, 200.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-detached-oneshot-wake-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let plugin_id = "com.matari.test.dj01.detached_oneshot_wake";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "DetachedWake".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Au,
                host_name: "AUHostingService".to_owned(),
            },
        );
        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            200,
            1.0,
            "DetachedWake",
            StaticDetachedView,
        )
        .expect("open");
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_test_sink(Rc::clone(&sink));
        ed.window
            .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
                view_hidden: false,
                has_window: false,
                occlusion_bits: 0,
                view_w: 320,
                view_h: 200,
                layer_w: 320,
                layer_h: 200,
                drawable_w: 320,
                drawable_h: 200,
            }));

        // Initial tick while detached must NOT mark first visible (DJ-03).
        let _ = ed.tick(0.0).expect("initial detached tick");
        assert!(
            !ed.has_shown_first_frame(),
            "detached CPU present must not earn FirstFramePresentOk"
        );
        assert!(sink.borrow().is_empty());

        // Static detached editor must still schedule a bounded one-shot <= 5s diagnostic wake.
        let refresh = Duration::from_millis(16);
        let wake = ed
            .autonomous_wake_delay(ed.opened_at, refresh)
            .expect("detached static editor must schedule one-shot wall-clock timeout wake");
        assert!(
            wake <= WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT,
            "detached wake must be <= 5s, got {wake:?}"
        );

        // Advance opened_at past 5s so the scheduled wake fires on the next tick().
        ed.opened_at =
            Instant::now() - WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT - Duration::from_secs(1);
        assert_eq!(
            ed.autonomous_wake_delay(Instant::now(), refresh),
            Some(Duration::ZERO),
            "expired wall-clock attach timeout must wake immediately"
        );
        let _ = ed.tick(0.016).expect("timeout wake tick");
        assert!(ed.wall_clock_visibility_timeout_reported);
        assert_eq!(sink.borrow().len(), 1);
        assert_eq!(
            sink.borrow()[0].detector,
            UiHealthDetector::SilentBlankOrMonochromeFrame
        );
        assert_eq!(sink.borrow()[0].reason, "detached");

        // Once reported, a detached static editor settles cleanly back to 0 Hz idle (`None`)
        // and does not emit a duplicate timeout on subsequent ticks.
        assert_eq!(
            ed.autonomous_wake_delay(Instant::now(), refresh),
            None,
            "detached static editor must return None (0 Hz) after one-shot timeout fires"
        );
        let _ = ed.tick(0.016).expect("post-timeout tick");
        assert_eq!(sink.borrow().len(), 1);

        ed.close();
        drop(guard);

        let incidents = take_pending_crash_reports_in(&dir, plugin_id);
        assert!(
            incidents.iter().any(|r| {
                r.report.kind == ReportKind::Error
                    && r.report.breadcrumbs.iter().any(|b| {
                        b.milestone.contains("ui.attach_visibility_timeout")
                            && b.detail.contains("blocker=detached")
                    })
            }),
            "diagnostics must record ui.attach_visibility_timeout on detached wake"
        );
    }

    #[test]
    fn m1_gpu_frame1_zero_cpu_raster_and_zero_cpu_buffers_until_fallback() {
        struct AccentView;
        impl View for AccentView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(480.0, 300.0).fill(Color::from_rgb8(42, 128, 210))
            }
        }

        // 480×300 @ 2.0× = 960×600 physical px (9.22 MiB LinearFramebuffer + 2.30 MiB Pixmap if allocated).
        let mut ed = MorfEditor::open(ParentWindow::Headless, 480, 300, 2.0, "M1", AccentView)
            .expect("open");
        assert_eq!(ed.physical_size(), (960, 600));
        assert_eq!(
            ed.pixmap.capacity_bytes(),
            0,
            "M1: newly opened editor must not eagerly allocate Pixmap bytes"
        );
        assert_eq!(
            ed.renderer.cpu_buffer_capacity_bytes(),
            0,
            "M1: newly opened editor must not eagerly allocate LinearFramebuffer bytes"
        );
        assert_eq!(ed.cpu_rasterize_count, 0);

        // Simulate a healthy GPU editor starting in `GpuState::NeedsFull` (Frame 1).
        ed.presentation.policy = GpuPolicy::Auto;
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.gpu_state = GpuState::NeedsFull;
        assert!(
            ed.will_draw_on_gpu(),
            "M1: healthy GPU editor in NeedsFull must route Frame 1 to GPU, not CPU"
        );

        // Advance layout + damage-only prepare, then submit Frame 1 on GPU.
        let _ = ed.driver.advance(1.0 / 60.0).expect("frame 1 advance");
        let (pw, ph) = ed.physical_size();
        ed.renderer
            .prepare_scaled(ed.driver.ui().scene(), ed.driver.ui_scale() as f32, pw, ph);
        let ok = ed.draw_gpu_frame_with(ed.driver.ui_scale() as f32, |_, frame, _, _| {
            Ok(GpuSubmitReceipt {
                backend: GpuActiveBackend::Vulkan,
                hardware_dispatched: true,
                frame_index: 1,
                primitive_count: frame.prims.len(),
                style_count: frame.styles.len(),
                uploaded_bytes: 128,
                viewport: frame.viewport,
                command_count: 3,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: u64::from(pw) * u64::from(ph),
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Shown,
            })
        });
        assert!(ok);
        assert_eq!(ed.presentation.gpu_state, GpuState::Active);
        assert_eq!(
            ed.cpu_rasterize_count, 0,
            "M1: Frame 1 GPU render must perform 0 CPU rasterizations"
        );
        assert_eq!(
            ed.pixmap.capacity_bytes(),
            0,
            "M1: Frame 1 GPU render must keep Pixmap at 0 bytes"
        );
        assert_eq!(
            ed.renderer.cpu_buffer_capacity_bytes(),
            0,
            "M1: Frame 1 GPU render must keep LinearFramebuffer at 0 bytes"
        );

        // Now force CPU fallback and verify lazy allocation + pixel-identical Frame 1 output.
        ed.allow_cpu_fallback = true;
        ed.presentation.policy = GpuPolicy::ForcedCpu;
        ed.presentation.surface = GpuSurfaceState::Detached { failed_attempts: 0 };
        ed.driver.mark_dirty();
        assert!(ed.tick(1.0 / 60.0).expect("cpu fallback tick"));
        assert_eq!(ed.cpu_rasterize_count, 1);
        assert_eq!((ed.pixmap.width(), ed.pixmap.height()), (960, 600));
        assert!(ed.pixmap.capacity_bytes() >= 960 * 600 * 4);
        assert!(ed.renderer.cpu_buffer_capacity_bytes() >= 960 * 600 * 16);

        let mut oracle_pm = Pixmap::new(960, 600);
        let mut oracle_ren = SoftwareRenderer::new(960, 600);
        oracle_ren.render_scene_scaled(
            ed.driver.ui().scene(),
            ed.driver.ui_scale() as f32,
            &mut oracle_pm,
        );
        assert_eq!(
            ed.pixmap.data(),
            oracle_pm.data(),
            "M1: CPU fallback Frame 1 must match fresh CPU oracle pixel-for-pixel"
        );

        // Transitioning cleanly back onto GPU must release stranded CPU buffers.
        ed.presentation.policy = GpuPolicy::Auto;
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.gpu_state = GpuState::NeedsFull;
        let recovered = ed.draw_gpu_frame_with(ed.driver.ui_scale() as f32, |_, frame, _, _| {
            Ok(GpuSubmitReceipt {
                backend: GpuActiveBackend::Vulkan,
                hardware_dispatched: true,
                frame_index: 2,
                primitive_count: frame.prims.len(),
                style_count: frame.styles.len(),
                uploaded_bytes: 128,
                viewport: frame.viewport,
                command_count: 3,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: u64::from(pw) * u64::from(ph),
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Shown,
            })
        });
        assert!(recovered);
        assert_eq!(
            ed.pixmap.capacity_bytes(),
            0,
            "M1: recovering cleanly onto GPU must release stranded Pixmap"
        );
        assert_eq!(
            ed.renderer.cpu_buffer_capacity_bytes(),
            0,
            "M1: recovering cleanly onto GPU must release stranded LinearFramebuffer"
        );
        ed.close();

        // Also exercise the live Vulkan offscreen Frame-1 path when a hardware adapter is present.
        let mut vk_ed = MorfEditor::open(ParentWindow::Headless, 320, 200, 2.0, "M1Vk", AccentView)
            .expect("open");
        if vk_ed.gpu_backend() == GpuActiveBackend::Vulkan {
            vk_ed.set_present_config(Some(PresentConfig::default()));
            assert!(vk_ed.tick(1.0 / 60.0).expect("live vulkan frame 1"));
            let receipt = vk_ed.last_gpu_receipt().expect("vulkan receipt");
            assert!(receipt.hardware_dispatched && receipt.confirms_gpu_recovery());
            assert_eq!(vk_ed.cpu_rasterize_count, 0);
            assert_eq!(vk_ed.pixmap.capacity_bytes(), 0);
            assert_eq!(vk_ed.renderer.cpu_buffer_capacity_bytes(), 0);
        }
        vk_ed.close();
    }

    #[test]
    fn p3_lazy_images_and_shader_data_atlas_registration() {
        fn stub_shader_cpu(_: &morf::ShaderInput<'_>, _: &[f32]) -> [f32; 4] {
            [0.2, 0.4, 0.8, 1.0]
        }
        static STUB_SHADER: morf::ShaderFill<()> = morf::ShaderFill::new(morf::ShaderDesc {
            name: "p3_lazy_data_test",
            id: 0x0000_0000_5033_DA7A,
            spirv: &[0x0723_0203],
            msl: "",
            hlsl: "",
            cpu: stub_shader_cpu,
            params: &[],
            reads_time: false,
            reads_pointer: false,
            extended: true,
            source_path: None,
        });

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Stage {
            VectorOnly,
            WithImage,
            WithShaderData,
        }
        struct LazyAtlasView {
            stage: Stage,
            img: morf::Image,
            data: morf::ShaderData,
        }
        impl View for LazyAtlasView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                match self.stage {
                    Stage::VectorOnly => block(160.0, 100.0).fill(Color::from_rgb8(40, 50, 70)),
                    Stage::WithImage => morf::prelude::image(self.img.clone()).size(64.0, 64.0),
                    Stage::WithShaderData => block(160.0, 100.0)
                        .shader(&STUB_SHADER, ())
                        .shader_data(self.data.clone()),
                }
            }
        }

        let img = morf::Image::from_rgba(32, 32, vec![200u8; 32 * 32 * 4]).expect("img");
        let data = morf::ShaderData::with_id(901, &[0.1, 0.2, 0.3, 0.4], [2, 2]);
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            160,
            100,
            1.0,
            "P3",
            LazyAtlasView {
                stage: Stage::VectorOnly,
                img,
                data,
            },
        )
        .expect("open");

        // (a) Newly opened vector-only editor must NOT eagerly register IMAGES or SHADER_DATA.
        assert!(!ed.atlas.images_registered);
        assert!(!ed.atlas.shader_data_registered);
        assert!(
            !ed.gpu.has_registered_atlas(AtlasTextureId::IMAGES),
            "P3: IMAGES (16 MiB) must not be eagerly registered at open"
        );
        assert!(
            !ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA),
            "P3: SHADER_DATA (4 MiB) must not be eagerly registered at open"
        );
        if ed.gpu_backend() != GpuActiveBackend::ParallelCpu {
            assert!(ed.gpu.has_registered_atlas(AtlasTextureId::GLYPH_CURVES));
            assert!(ed.gpu.has_registered_atlas(AtlasTextureId::COLOR_RAMP));
        }

        // Vector-only GPU frame keeps both IMAGES and SHADER_DATA unregistered (0 MiB).
        ed.presentation.policy = GpuPolicy::Auto;
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.gpu_state = GpuState::NeedsFull;
        let _ = ed.driver.advance(1.0 / 60.0).expect("vector advance");
        let ok_vec = ed.draw_gpu_frame_with(1.0, |_, frame, _, _| {
            assert!(
                frame
                    .atlas_uploads
                    .iter()
                    .all(|u| u.texture != AtlasTextureId::IMAGES
                        && u.texture != AtlasTextureId::SHADER_DATA)
            );
            Ok(GpuSubmitReceipt {
                backend: GpuActiveBackend::Vulkan,
                hardware_dispatched: true,
                frame_index: 1,
                primitive_count: frame.prims.len(),
                style_count: frame.styles.len(),
                uploaded_bytes: 64,
                viewport: frame.viewport,
                command_count: 2,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: 160 * 100,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Shown,
            })
        });
        assert!(ok_vec);
        assert!(!ed.atlas.images_registered);
        assert!(!ed.atlas.shader_data_registered);
        assert!(!ed.gpu.has_registered_atlas(AtlasTextureId::IMAGES));
        assert!(!ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA));

        // (b1) First image upload lazily registers IMAGES on demand while keeping SHADER_DATA unregistered.
        ed.driver.view_mut().stage = Stage::WithImage;
        ed.driver.mark_dirty();
        let _ = ed.driver.advance(1.0 / 60.0).expect("image advance");
        ed.presentation.mark_needs_full();
        let mut saw_image_upload = false;
        let ok_img = ed.draw_gpu_frame_with(1.0, |gpu, frame, _, _| {
            saw_image_upload = frame
                .atlas_uploads
                .iter()
                .any(|u| u.texture == AtlasTextureId::IMAGES);
            assert!(
                gpu.has_registered_atlas(AtlasTextureId::IMAGES),
                "P3: IMAGES must be registered before the first image upload reaches submit"
            );
            Ok(GpuSubmitReceipt {
                backend: GpuActiveBackend::Vulkan,
                hardware_dispatched: true,
                frame_index: 2,
                primitive_count: frame.prims.len(),
                style_count: frame.styles.len(),
                uploaded_bytes: 64,
                viewport: frame.viewport,
                command_count: 3,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 1,
                atlas_bytes: 32 * 32 * 4,
                copied_bytes: 0,
                damage_px: 160 * 100,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Shown,
            })
        });
        assert!(ok_img);
        assert!(saw_image_upload);
        assert!(ed.atlas.images_registered);
        assert!(ed.gpu.has_registered_atlas(AtlasTextureId::IMAGES));
        assert!(
            !ed.atlas.shader_data_registered
                && !ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA),
            "P3: SHADER_DATA must remain unregistered until custom shader data is uploaded"
        );

        // (b2) First shader data upload lazily registers SHADER_DATA on demand.
        ed.driver.view_mut().stage = Stage::WithShaderData;
        ed.driver.mark_dirty();
        let _ = ed.driver.advance(1.0 / 60.0).expect("shader data advance");
        ed.presentation.mark_needs_full();
        let mut saw_data_upload = false;
        let ok_data = ed.draw_gpu_frame_with(1.0, |gpu, frame, _, _| {
            saw_data_upload = frame
                .atlas_uploads
                .iter()
                .any(|u| u.texture == AtlasTextureId::SHADER_DATA);
            assert!(
                gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA),
                "P3: SHADER_DATA must be registered before the first shader data upload reaches submit"
            );
            Ok(GpuSubmitReceipt {
                backend: GpuActiveBackend::Vulkan,
                hardware_dispatched: true,
                frame_index: 3,
                primitive_count: frame.prims.len(),
                style_count: frame.styles.len(),
                uploaded_bytes: 64,
                viewport: frame.viewport,
                command_count: 3,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 1,
                atlas_bytes: 16,
                copied_bytes: 0,
                damage_px: 160 * 100,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Shown,
            })
        });
        assert!(ok_data);
        assert!(saw_data_upload);
        assert!(ed.atlas.shader_data_registered);
        assert!(ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA));
        ed.close();
    }

    #[test]
    fn p2_eight_covered_animated_cpu_editors_zero_raster_until_expose() {
        struct AnimColorView {
            frame: u32,
            running: bool,
        }
        impl View for AnimColorView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                if self.running {
                    self.frame += 1;
                }
                let r = ((self.frame.wrapping_mul(19) + 40) & 0xff) as u8;
                block(240.0, 160.0).fill(Color::from_rgb8(r, 96, 180))
            }
            fn changed(&mut self) -> bool {
                self.running
            }
        }

        let covered = morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 0,
            view_w: 240,
            view_h: 160,
            layer_w: 240,
            layer_h: 160,
            drawable_w: 240,
            drawable_h: 160,
        };
        let visible = morf_os::WindowVisibilitySnapshot {
            occlusion_bits: 1 << 1,
            ..covered
        };

        let mut editors: Vec<_> = (0..8)
            .map(|i| {
                let mut ed = MorfEditor::open(
                    ParentWindow::Headless,
                    240,
                    160,
                    1.0,
                    "P2Covered",
                    AnimColorView {
                        frame: i,
                        running: true,
                    },
                )
                .expect("open");
                ed.presentation.policy = GpuPolicy::ForcedCpu;
                ed.window.set_headless_visibility_snapshot(Some(covered));
                ed
            })
            .collect();

        // Run 20 animated ticks across all 8 covered CPU editors (160 ticks total).
        for _ in 0..20 {
            for ed in &mut editors {
                let presented = ed.tick(1.0 / 60.0).expect("covered tick");
                assert!(
                    !presented,
                    "P2: covered CPU editor must not present while occluded"
                );
            }
        }
        for (i, ed) in editors.iter().enumerate() {
            assert_eq!(
                ed.cpu_rasterize_count, 0,
                "P2: covered animated CPU editor #{i} must rasterize 0 frames while covered"
            );
            assert_eq!(
                ed.pixmap.capacity_bytes(),
                0,
                "P2: covered CPU editor #{i} must not allocate Pixmap while covered"
            );
            assert_eq!(
                ed.renderer.cpu_buffer_capacity_bytes(),
                0,
                "P2: covered CPU editor #{i} must not allocate LinearFramebuffer while covered"
            );
            assert!(
                !ed.has_shown_first_frame(),
                "P2/DJ-03: covered CPU editor #{i} must not earn FirstFramePresentOk"
            );
            assert_eq!(ed.presentation.deferred, DeferredPresent::CpuOccluded);
        }

        // Pause animation, uncover all 8 editors, and deliver Expose: every editor must repaint immediately!
        for (i, ed) in editors.iter_mut().enumerate() {
            ed.driver.view_mut().running = false;
            ed.window.set_headless_visibility_snapshot(Some(visible));
            let presented = ed
                .tick_with_poll(1.0 / 60.0, |_, evs| evs.push(NativeEvent::Expose))
                .expect("expose reveal tick");
            assert!(
                presented,
                "P2: revealed CPU editor #{i} must present immediately on Expose"
            );
            assert_eq!(
                ed.cpu_rasterize_count, 1,
                "P2: revealed CPU editor #{i} must rasterize once on Expose"
            );
            assert!(
                ed.has_shown_first_frame(),
                "P2: revealed CPU editor #{i} must earn FirstFramePresentOk after visible present"
            );
            assert_eq!(ed.presentation.deferred, DeferredPresent::None);
            assert_eq!((ed.pixmap.width(), ed.pixmap.height()), (240, 160));
            assert!(
                ed.pixmap.data().iter().any(|&b| b != 0),
                "P2: revealed CPU editor #{i} must render non-zero pixels"
            );
        }
        for ed in editors {
            ed.close();
        }
    }

    #[test]
    fn r01_busy_hidden_and_zero_command_frames_never_clear_device_loss_debt() {
        struct RecoveryView;
        impl View for RecoveryView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(240.0, 160.0).fill(Color::from_rgb8(64, 92, 128))
            }
        }
        let mut ed = MorfEditor::open(ParentWindow::Headless, 240, 160, 1.0, "R01", RecoveryView)
            .expect("open");
        ed.presentation.policy = GpuPolicy::Auto;
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.gpu_state = GpuState::NeedsFull;
        let _ = ed.driver.advance(1.0 / 60.0).expect("advance");

        // Inject a device-loss debt event.
        let _ = ed.record_device_loss(Instant::now());
        assert_eq!(ed.presentation.device_loss.consecutive, 1);
        assert_eq!(ed.presentation.device_loss.stable_frames, 0);
        assert_eq!(ed.presentation.surface, GpuSurfaceState::Attached);
        assert_eq!(ed.gpu.retry_gate().attempts(), 1);

        // Drive 80 non-qualifying frames (preflight Busy, executed Busy/Hidden/Retry, zero-command Shown).
        let bad_receipts = [
            GpuSubmitReceipt {
                backend: GpuActiveBackend::Metal,
                hardware_dispatched: true,
                frame_index: 0,
                primitive_count: 1,
                style_count: 1,
                uploaded_bytes: 0,
                viewport: [240, 160],
                command_count: 0,
                draw_calls: 0,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: 0,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Busy,
            },
            GpuSubmitReceipt {
                backend: GpuActiveBackend::D3d11,
                hardware_dispatched: true,
                frame_index: 1,
                primitive_count: 1,
                style_count: 1,
                uploaded_bytes: 64,
                viewport: [240, 160],
                command_count: 3,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: 240 * 160,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Hidden,
            },
            GpuSubmitReceipt {
                backend: GpuActiveBackend::D3d11,
                hardware_dispatched: true,
                frame_index: 2,
                primitive_count: 1,
                style_count: 1,
                uploaded_bytes: 64,
                viewport: [240, 160],
                command_count: 3,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: 240 * 160,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Busy,
            },
            GpuSubmitReceipt {
                backend: GpuActiveBackend::Metal,
                hardware_dispatched: true,
                frame_index: 3,
                primitive_count: 1,
                style_count: 1,
                uploaded_bytes: 64,
                viewport: [240, 160],
                command_count: 3,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: 240 * 160,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Retry,
            },
            GpuSubmitReceipt {
                backend: GpuActiveBackend::Vulkan,
                hardware_dispatched: true,
                frame_index: 4,
                primitive_count: 0,
                style_count: 0,
                uploaded_bytes: 0,
                viewport: [240, 160],
                command_count: 0,
                draw_calls: 0,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: 0,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Shown,
            },
        ];

        for i in 0..(DEVICE_LOSS_STABLE_FRAMES + 20) {
            ed.presentation.mark_needs_full();
            let receipt = bad_receipts[(i as usize) % bad_receipts.len()];
            let ok = ed.draw_gpu_frame_with(1.0, |_, _, _, _| Ok(receipt));
            assert!(ok);
            if !receipt.executed_gpu_work() {
                ed.record_frame_present_milestones(true, Some(receipt.present_outcome));
                assert!(
                    !ed.first_frame_submitted_reported,
                    "01: zero-command preflight skip must not latch FirstFrameSubmitted"
                );
            }
        }

        assert_eq!(
            ed.presentation.device_loss.consecutive, 1,
            "01: Busy/Hidden/Retry/zero-command frames must NEVER clear consecutive_device_losses"
        );
        assert_eq!(
            ed.presentation.device_loss.stable_frames, 0,
            "01: Busy/Hidden/Retry/zero-command frames must NEVER earn device_loss_stable_frames"
        );
        assert_eq!(
            ed.presentation.surface,
            GpuSurfaceState::Attached,
            "01: attached surface cannot hold stale reattach attempts"
        );
        assert_eq!(
            ed.gpu.retry_gate().attempts(),
            1,
            "01: non-Shown / zero-command frames must NEVER clear GpuRetryGate attempts"
        );
        assert_eq!(
            ed.presentation.gpu_state,
            GpuState::NeedsFull,
            "01: non-Shown / zero-command frames must keep NeedsFull until a real Shown frame succeeds"
        );

        // Now submit DEVICE_LOSS_STABLE_FRAMES real executed Shown frames and verify honest recovery.
        for frame_no in 1..=DEVICE_LOSS_STABLE_FRAMES {
            ed.presentation.mark_needs_full();
            let ok = ed.draw_gpu_frame_with(1.0, |_, frame, _, _| {
                Ok(GpuSubmitReceipt {
                    backend: GpuActiveBackend::Vulkan,
                    hardware_dispatched: true,
                    frame_index: u64::from(frame_no),
                    primitive_count: frame.prims.len(),
                    style_count: frame.styles.len(),
                    uploaded_bytes: 64,
                    viewport: frame.viewport,
                    command_count: 3,
                    draw_calls: 1,
                    compute_dispatched: false,
                    record_copies: 0,
                    atlas_uploads: 0,
                    atlas_bytes: 0,
                    copied_bytes: 0,
                    damage_px: 240 * 160,
                    direct: true,
                    gpu_ns: None,
                    present_outcome: morf_hal_native::PresentOutcome::Shown,
                })
            });
            assert!(ok);
            if frame_no == 1 {
                assert_eq!(ed.presentation.gpu_state, GpuState::Active);
                assert_eq!(ed.presentation.surface.failed_attempts(), 0);
                assert_eq!(ed.gpu.retry_gate().attempts(), 0);
                assert_eq!(ed.presentation.device_loss.stable_frames, 1);
            }
        }
        assert_eq!(
            ed.presentation.device_loss.consecutive, 0,
            "01: DEVICE_LOSS_STABLE_FRAMES real Shown frames must clear device-loss debt"
        );
        assert_eq!(ed.presentation.device_loss.stable_frames, 0);
        ed.close();
    }

    #[test]
    fn r03_refused_unsolicited_scale_resize_reconciles_to_host_granted_bounds() {
        struct StaticBoxView;
        impl View for StaticBoxView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(640.0, 360.0)
            }
        }

        let mut ed = open_ed(640, 360, 1.0, StaticBoxView);
        let calls = Rc::new(RefCell::new(Vec::<(f64, f64, (u32, u32))>::new()));
        let calls_cb = Rc::clone(&calls);
        ed.on_unsolicited_scale_changed_checked(move |prev_scale, next_scale, logical| {
            calls_cb
                .borrow_mut()
                .push((prev_scale, next_scale, logical));
            false // Host refuses the mixed-DPI resize!
        });

        // Unsolicited ScaleChanged(2.0): host refuses, so embedded child and resolved viewport must
        // stay reconciled to host-granted 640×360 @ 1.0 while preserving real `viewport.os_dpi`.
        ed.handle_event(NativeEvent::ScaleChanged(2.0))
            .expect("refused scale 2.0");
        assert_eq!(calls.borrow().as_slice(), &[(1.0, 2.0, (640, 360))]);
        assert_eq!(
            ed.window().size(),
            (640, 360),
            "03: refused mixed-DPI resize must keep child window at host-granted physical bounds"
        );
        assert_eq!(ed.physical_size(), (640, 360));
        assert_eq!(ed.logical_size(), (640, 360));
        assert!((ed.scale() - 1.0).abs() < 1e-6);
        assert!(
            (ed.viewport().os_dpi - 2.0).abs() < 1e-6,
            "03: os_dpi telemetry still tracks reported OS scale"
        );
        let resolved_after_refusal = ed.viewport().resolve();
        assert!(
            (resolved_after_refusal.dpi_scale - 1.0).abs() < 1e-6,
            "03: resolved dpi_scale must stay at granted 1.0, not jump to refused 2.0"
        );
        assert_eq!(
            resolved_after_refusal.phys_size,
            (640, 360),
            "03: resolved viewport physical bounds must match host-granted 640×360"
        );
        assert!(
            (ed.driver.ui_scale() - 1.0).abs() < 1e-6,
            "03: ui_scale must stay aligned with granted scale"
        );

        // Duplicate ScaleChanged(2.0) while bounds unchanged must not spam the host.
        ed.handle_event(NativeEvent::ScaleChanged(2.0))
            .expect("duplicate refused scale 2.0");
        assert_eq!(calls.borrow().len(), 1);

        // Subsequent NativeEvent::Resize must keep reconciled granted scale AND preserve real os_dpi.
        ed.handle_event(NativeEvent::Resize(700, 400))
            .expect("subsequent resize after refused scale");
        assert_eq!(ed.window().size(), (700, 400));
        assert_eq!(ed.physical_size(), (700, 400));
        assert_eq!(ed.logical_size(), (700, 400));
        assert!((ed.scale() - 1.0).abs() < 1e-6);
        assert!(
            (ed.viewport().os_dpi - 2.0).abs() < 1e-6,
            "03: subsequent Resize event must not clobber real os_dpi with retained granted scale"
        );
        let resolved_after_resize = ed.viewport().resolve();
        assert!((resolved_after_resize.dpi_scale - 1.0).abs() < 1e-6);
        assert_eq!(resolved_after_resize.phys_size, (700, 400));

        // If the host clamps/grants a different physical size before refusing, child reconciles to it.
        ed.window_mut().resize(500, 300);
        ed.handle_event(NativeEvent::ScaleChanged(1.5))
            .expect("refused scale 1.5 with clamped host window");
        assert_eq!(calls.borrow().len(), 2);
        assert_eq!(ed.window().size(), (500, 300));
        assert_eq!(ed.physical_size(), (500, 300));
        assert_eq!(ed.logical_size(), (500, 300));
        assert!((ed.scale() - 1.0).abs() < 1e-6);
        assert!((ed.viewport().os_dpi - 1.5).abs() < 1e-6);
        assert_eq!(ed.viewport().resolve().phys_size, (500, 300));

        // Subsequent host-committed resize still works cleanly.
        ed.resize(800, 480, 2.0);
        assert_eq!(ed.logical_size(), (800, 480));
        assert_eq!(ed.physical_size(), (1600, 960));
        assert_eq!(ed.window().size(), (1600, 960));
        assert!((ed.scale() - 2.0).abs() < 1e-6);
        assert_eq!(ed.viewport().resolve().phys_size, (1600, 960));
        ed.close();
    }

    #[test]
    fn p2_paced_reveal_without_expose_repaints_once_pacing_yields() {
        struct ColorToggleView {
            bright: bool,
        }
        impl View for ColorToggleView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let c = if self.bright {
                    morf::Color::from_rgb8(220, 120, 40)
                } else {
                    morf::Color::from_rgb8(20, 30, 50)
                };
                block(240.0, 160.0).fill(c)
            }
        }

        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            240,
            160,
            1.0,
            "P2PacedReveal",
            ColorToggleView { bright: false },
        )
        .expect("open");
        ed.presentation.policy = GpuPolicy::ForcedCpu;
        let interval = ed.refresh_interval();

        // Initial visible frame + first resize stamps `pace.answered`.
        assert!(ed.tick(interval).expect("initial tick"));
        ed.resize(260, 170, 1.0);
        assert!(ed.tick(interval).expect("first resize tick"));
        let rasters_before_cover = ed.cpu_rasterize_count;

        // Hide the editor, dirty the view, and resize while hidden -> `tick(interval)` stamps
        // `pace.answered = Some(pace.clock)` and consumes the dirty build while skipping CPU
        // rasterization (`cpu_present_deferred_occluded = true`, clean driver).
        ed.set_visible(false);
        ed.driver_mut().view_mut().bright = true;
        ed.driver_mut().mark_dirty();
        ed.resize(280, 180, 1.0);
        assert!(!ed.tick(interval).expect("hidden tick"));
        assert_eq!(ed.cpu_rasterize_count, rasters_before_cover);
        assert_eq!(ed.presentation.deferred, DeferredPresent::CpuOccluded);
        assert!(
            !ed.driver().wants_frame(),
            "P2 test setup: driver must be clean so only deferred reveal drives the post-pace repaint"
        );

        // Reveal WITHOUT an explicit Expose event while resize pacing is active (`pace.owed = true`,
        // `dt < interval`, and driver NOT dirty):
        ed.pace.owed = true;
        ed.explicitly_hidden = false;
        ed.window_mut().set_visible(true);
        // Paced early return (`dt < interval`) MUST NOT drop the deferred CPU reveal repaint.
        assert!(
            !ed.tick_with_poll(interval * 0.1, |_, _| {})
                .expect("paced reveal tick"),
            "P2: tick inside refresh interval must be paced"
        );
        assert!(ed.resize_owed());
        assert_eq!(ed.cpu_rasterize_count, rasters_before_cover);
        assert!(
            ed.presentation.deferred == DeferredPresent::CpuOccluded && ed.pace.deferred_expose,
            "P2: paced reveal must preserve deferred CPU repaint until pacing yields"
        );

        // Once pacing yields — with ZERO explicit Expose events and a clean driver — the editor
        // MUST repaint via the preserved deferred reveal!
        assert!(
            ed.tick_with_poll(interval, |_, _| {})
                .expect("post-pace reveal tick"),
            "P2: editor must repaint cleanly once resize pacing yields even without Expose"
        );
        assert_eq!(ed.presentation.deferred, DeferredPresent::None);
        assert!(
            ed.cpu_rasterize_count > rasters_before_cover,
            "P2: deferred CPU reveal must rasterize once pacing yields"
        );
        assert_eq!(ed.pixmap().width(), 280);
        assert_eq!((ed.pixmap().width(), ed.pixmap().height()), (280, 180));
        assert!(
            ed.pixmap().data().iter().any(|&b| b > 180),
            "P2: revealed frame must contain updated bright pixels"
        );
        ed.close();
    }

    #[test]
    fn cpu_present_passes_narrow_damage_on_steady_updates_and_full_on_first_expose_resize() {
        struct ToggleCornerView {
            hot: bool,
        }
        impl View for ToggleCornerView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let badge = if self.hot {
                    Color::from_rgb8(240, 40, 60)
                } else {
                    Color::from_rgb8(30, 120, 220)
                };
                col([
                    block(24.0, 24.0).fill(badge),
                    block(320.0, 200.0).fill(Color::from_rgb8(20, 22, 28)),
                ])
                .w(320.0)
                .h(224.0)
            }
        }

        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            224,
            1.0,
            "CpuDamageTest",
            ToggleCornerView { hot: false },
        )
        .expect("open headless editor");
        ed.presentation.policy = GpuPolicy::ForcedCpu;

        // First present must be full-frame (`headless_last_present_damage() == None`).
        assert!(ed.tick(0.016).expect("frame 1"));
        assert!(
            ed.window().headless_last_present_damage().is_none(),
            "first CPU present must upload full frame"
        );

        // Steady-state small change in top-left 24x24 corner must pass narrow partial damage.
        ed.driver.view_mut().hot = true;
        ed.driver.mark_dirty();
        assert!(ed.tick(0.016).expect("frame 2"));
        let damage = ed
            .window()
            .headless_last_present_damage()
            .expect("steady-state CPU update must pass partial damage rects");
        assert!(!damage.is_empty());
        let damaged_px: u64 = damage
            .iter()
            .map(|r| u64::from(r[2]) * u64::from(r[3]))
            .sum();
        assert!(
            damaged_px < (320 * 224) / 4,
            "partial damage area ({damaged_px} px) must stay narrow"
        );
        assert_eq!(
            ed.window().pixels(),
            Some(ed.pixmap().data()),
            "partial CPU present must keep window pixels bit-for-bit identical to full pixmap"
        );

        // Expose must force full-frame present.
        assert!(
            ed.tick_with_poll(0.016, |_, evs| evs.push(NativeEvent::Expose))
                .expect("expose")
        );
        assert!(
            ed.window().headless_last_present_damage().is_none(),
            "Expose must force a full-frame CPU present"
        );

        // Resize must force full-frame present.
        ed.resize(340, 240, 1.0);
        assert!(ed.tick(0.05).expect("resize frame"));
        assert!(
            ed.window().headless_last_present_damage().is_none(),
            "Resize must force a full-frame CPU present"
        );
        assert_eq!(
            ed.window().pixels(),
            Some(ed.pixmap().data()),
            "post-resize CPU present must match full pixmap"
        );
        ed.close();
    }

    #[test]
    fn scale_changed_and_same_scale_monitor_move_sync_live_diagnostics_display_metrics() {
        let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
        use moose_core::diagnostics::{SessionGuard, SessionInfo};
        use std::sync::atomic::{AtomicU64, Ordering};

        struct StaticView;
        impl View for StaticView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(200.0, 120.0).fill(Color::from_rgb8(24, 24, 28))
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-display-sync-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: "com.matari.test.display_sync".to_owned(),
                plugin_name: "display_sync".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Standalone,
                host_name: "TestHost".to_owned(),
            },
        );
        let handle = guard.handle();
        handle.record_display_info("Software", 60, 100);

        let mut ed = open_ed(200, 120, 1.0, StaticView);
        ed.bind_diagnostics_session(handle.clone());

        // 1. Committed ScaleChanged (1.0 -> 1.5) updates display_scale_pct in LiveDiagnosticsSnapshot.
        ed.handle_event(NativeEvent::ScaleChanged(1.5))
            .expect("handle ScaleChanged(1.5)");
        let snap1 = handle.snapshot();
        assert_eq!(snap1.display_hz, 60);
        assert_eq!(snap1.display_scale_pct, 150);

        // Return to 100% scale (1.0).
        ed.handle_event(NativeEvent::ScaleChanged(1.0))
            .expect("handle ScaleChanged(1.0)");
        let snap2 = handle.snapshot();
        assert_eq!(snap2.display_hz, 60);
        assert_eq!(snap2.display_scale_pct, 100);

        // 2. Same-scale monitor move (60 Hz 100% -> 144 Hz 100%) updates display_hz while keeping scale 100%.
        ed.window_mut().set_headless_refresh_hz(144.0);
        ed.handle_event(NativeEvent::DisplayMetricsChanged {
            refresh_hz: 144.0,
            scale: 1.0,
        })
        .expect("handle DisplayMetricsChanged(144 Hz)");
        let snap3 = handle.snapshot();
        assert_eq!(snap3.display_hz, 144);
        assert_eq!(snap3.display_scale_pct, 100);

        ed.close();
        drop(guard);
    }

    #[test]
    fn dirty_frame_with_expose_after_first_visible_forces_full_cpu_upload() {
        struct ToggleCornerView {
            hot: bool,
        }
        impl View for ToggleCornerView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let badge = if self.hot {
                    Color::from_rgb8(240, 40, 60)
                } else {
                    Color::from_rgb8(30, 120, 220)
                };
                col([
                    block(24.0, 24.0).fill(badge),
                    block(320.0, 200.0).fill(Color::from_rgb8(20, 22, 28)),
                ])
                .w(320.0)
                .h(224.0)
            }
        }

        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            224,
            1.0,
            "ExposeDirtyCpuTest",
            ToggleCornerView { hot: false },
        )
        .expect("open headless editor");
        ed.presentation.policy = GpuPolicy::ForcedCpu;

        // Frame 1 completes first_visible_pending().
        assert!(ed.tick(0.016).expect("frame 1"));
        assert!(!ed.first_visible_pending());
        assert!(ed.window().headless_last_present_damage().is_none());

        // Frame 2: steady dirty update without Expose uses narrow partial damage.
        ed.driver.view_mut().hot = true;
        ed.driver.mark_dirty();
        assert!(ed.tick(0.016).expect("frame 2"));
        assert!(ed.window().headless_last_present_damage().is_some());

        // Frame 3: dirty update coinciding with Expose AFTER first_visible MUST force full upload.
        ed.driver.view_mut().hot = false;
        ed.driver.mark_dirty();
        assert!(
            ed.tick_with_poll(0.016, |_, evs| evs.push(NativeEvent::Expose))
                .expect("dirty frame + Expose")
        );
        assert!(
            ed.window().headless_last_present_damage().is_none(),
            "dirty frame coinciding with Expose after first_visible must force a full CPU upload"
        );
        assert_eq!(ed.window().pixels(), Some(ed.pixmap().data()));
        ed.close();
    }

    #[test]
    fn deferred_or_failed_cpu_present_forces_full_upload_on_next_frame_preserving_skipped_damage() {
        struct TwoCornersView {
            left_hot: bool,
            right_hot: bool,
        }
        impl View for TwoCornersView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let left = if self.left_hot {
                    Color::from_rgb8(245, 50, 60)
                } else {
                    Color::from_rgb8(30, 60, 120)
                };
                let right = if self.right_hot {
                    Color::from_rgb8(40, 230, 90)
                } else {
                    Color::from_rgb8(60, 30, 120)
                };
                col([
                    row([
                        block(24.0, 24.0).fill(left),
                        block(272.0, 24.0).fill(Color::from_rgb8(20, 22, 28)),
                        block(24.0, 24.0).fill(right),
                    ])
                    .w(320.0)
                    .h(24.0),
                    block(320.0, 200.0).fill(Color::from_rgb8(20, 22, 28)),
                ])
                .w(320.0)
                .h(224.0)
            }
        }

        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            224,
            1.0,
            "DeferredCpuDamageTest",
            TwoCornersView {
                left_hot: false,
                right_hot: false,
            },
        )
        .expect("open headless editor");
        ed.presentation.policy = GpuPolicy::ForcedCpu;

        // Frame 1: initial full present.
        assert!(ed.tick(0.016).expect("frame 1"));
        assert!(ed.window().headless_last_present_damage().is_none());
        assert!(
            ed.presentation.last_present_was_cpu,
            "successful CPU present must set last_present_was_cpu"
        );

        // Frame 2 (deferred): mutate left corner while CPU present is deferred (backpressure).
        ed.window_mut().set_headless_cpu_present_deferred(true);
        ed.driver.view_mut().left_hot = true;
        ed.driver.mark_dirty();
        assert!(ed.tick(0.016).expect("deferred frame 2"));
        assert!(
            !ed.presentation.last_present_was_cpu,
            "deferred CPU present must invalidate editor.last_present_was_cpu directly"
        );

        // Frame 3 (recovered): mutate ONLY disjoint right corner. Because Frame 2 was deferred,
        // Frame 3 must force a full upload so the skipped left-corner change is not lost!
        ed.window_mut().set_headless_cpu_present_deferred(false);
        ed.driver.view_mut().right_hot = true;
        ed.driver.mark_dirty();
        assert!(ed.tick(0.016).expect("recovered frame 3"));
        assert!(ed.presentation.last_present_was_cpu);
        assert!(
            ed.window().headless_last_present_damage().is_none(),
            "first CPU present after a deferred frame must upload full frame"
        );
        assert_eq!(
            ed.window().pixels(),
            Some(ed.pixmap().data()),
            "window pixels must include both skipped left-corner and new right-corner updates"
        );

        // Frame 4 (error): mutate left corner back while present returns Err(PresentFailed).
        ed.window_mut().set_headless_present_error(true);
        ed.driver.view_mut().left_hot = false;
        ed.driver.mark_dirty();
        assert!(ed.tick(0.016).is_err());
        assert!(
            !ed.presentation.last_present_was_cpu,
            "failed CPU present must invalidate editor.last_present_was_cpu directly"
        );

        // Frame 5 (recovered): mutate ONLY right corner back -> must force full upload again.
        ed.window_mut().set_headless_present_error(false);
        ed.driver.view_mut().right_hot = false;
        ed.driver.mark_dirty();
        assert!(ed.tick(0.016).expect("recovered frame 5"));
        assert!(ed.presentation.last_present_was_cpu);
        assert!(
            ed.window().headless_last_present_damage().is_none(),
            "first CPU present after a failed frame must upload full frame"
        );
        assert_eq!(
            ed.window().pixels(),
            Some(ed.pixmap().data()),
            "window pixels must match full pixmap after recovering from present error"
        );
        ed.close();
    }

    #[test]
    fn compute_dirty_subrect_and_shader_image_consumer_tracking() {
        use crate::gpu_encode::{GpuSceneEncoder, ImageConsumerRect};
        use morf::image::{Fit, Image, ImageFormat, ImageStyle};
        use morf::shader::{ShaderDesc, ShaderInput};
        use morf::{PaintCmd, Rect, ResolvedScene};

        fn dummy_cpu(_: &ShaderInput<'_>, _: &[f32]) -> [f32; 4] {
            [0.0; 4]
        }
        static DUMMY_SHADER: ShaderDesc = ShaderDesc {
            name: "test_compute_shader_image",
            id: 0xABCD_1234,
            spirv: &[0x0723_0203],
            msl: "",
            hlsl: "",
            cpu: dummy_cpu,
            params: &[],
            reads_time: false,
            reads_pointer: false,
            extended: true,
            source_path: None,
        };

        // 1. Direct projection: a 16x256 column dirty rect on a 1024x256 target drawn 1:1 at
        // [100, 50, 1024, 256] must damage ONLY the matching [164, 50, 16, 256] band.
        let img = Image::gpu_surface(1024, 256, ImageFormat::Rgba8);
        let img_id = img.texels().id();
        let mut scene = ResolvedScene::default();
        scene.commands.push(PaintCmd::Image {
            rect: Rect {
                x: 100.0,
                y: 50.0,
                w: 1024.0,
                h: 256.0,
            },
            image: img,
            style: ImageStyle {
                fit: Fit::Fill,
                ..ImageStyle::default()
            },
        });
        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, 1.0, [1280, 400], None);

        let band = union_compute_dirty_damage(
            &FrameDamage::None,
            [ComputeTargetDamage {
                image_id: img_id,
                image_size: [1024, 256],
                dirty_rect: Some([64, 0, 16, 256]),
            }],
            |t| enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
        );
        assert_eq!(
            band,
            FrameDamage::from_tiles(&[[164, 50, 16, 256]]).unwrap(),
            "16x256 dirty column must damage only the matching screen-space band"
        );

        // 2. `dirty_rect: None` preserves conservative full-image invalidation.
        let full_img = union_compute_dirty_damage(
            &FrameDamage::None,
            [ComputeTargetDamage {
                image_id: img_id,
                image_size: [1024, 256],
                dirty_rect: None,
            }],
            |t| enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
        );
        assert_eq!(
            full_img,
            FrameDamage::from_tiles(&[[100, 50, 1024, 256]]).unwrap(),
            "dirty_rect: None must conservatively invalidate full image bounds"
        );

        // 3. Out-of-bounds dirty subrect clamps cleanly to target dimensions.
        let clamped = union_compute_dirty_damage(
            &FrameDamage::None,
            [ComputeTargetDamage {
                image_id: img_id,
                image_size: [1024, 256],
                dirty_rect: Some([1000, 0, 100, 500]),
            }],
            |t| enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
        );
        assert_eq!(
            clamped,
            FrameDamage::from_tiles(&[[1100, 50, 24, 256]]).unwrap(),
            "overhanging dirty_rect must clamp to target dimensions"
        );

        // 4. `.shader_image()` referencing a compute texture is registered in the unified
        // consumer dependency map and gets exact consumer damage invalidation (not missing,
        // not full-canvas).
        let shader_img = Image::gpu_surface(256, 128, ImageFormat::Rgba8);
        let shader_img_id = shader_img.texels().id();
        let mut shader_scene = ResolvedScene::default();
        shader_scene.commands.push(PaintCmd::Shader {
            rect: Rect {
                x: 40.0,
                y: 80.0,
                w: 300.0,
                h: 160.0,
            },
            radii: [0.0; 4],
            shader: &DUMMY_SHADER,
            params: Vec::new(),
            time: 0.0,
            pointer: [0.0, 0.0],
            hovered: false,
            data: None,
            image: Some(shader_img),
            ramp: None,
        });
        enc.encode(&shader_scene, 1.0, [1280, 400], None);
        assert_eq!(
            enc.image_screen_rect(shader_img_id),
            Some([40, 80, 300, 160]),
            ".shader_image() must be registered in the unified screen-space consumer map"
        );
        let shader_dmg = union_compute_dirty_damage(
            &FrameDamage::None,
            [ComputeTargetDamage {
                image_id: shader_img_id,
                image_size: [256, 128],
                dirty_rect: Some([0, 0, 16, 128]),
            }],
            |t| enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
        );
        assert_eq!(
            shader_dmg,
            FrameDamage::from_tiles(&[[40, 80, 300, 160]]).unwrap(),
            ".shader_image() consumer must invalidate exact shader element bounds conservatively"
        );

        // 5. Non-trivial UV consumer (`map_rect: None`) falls back to full consumer screen rect.
        let cropped = ImageConsumerRect {
            screen_rect: [20, 30, 200, 100],
            map_rect: None,
            image_size: [512, 256],
        };
        assert_eq!(
            cropped.project_dirty_rect(Some([0, 0, 8, 8]), [512, 256]),
            Some([20, 30, 200, 100])
        );

        // 6. Completely clipped-out dirty band returns `None` without underflow panic!
        let clipped_consumer = ImageConsumerRect {
            screen_rect: [100, 100, 50, 50],
            map_rect: Some([0.0, 0.0, 200.0, 200.0]),
            image_size: [200, 200],
        };
        assert_eq!(
            clipped_consumer.project_dirty_rect(Some([0, 0, 16, 16]), [200, 200]),
            None,
            "completely clipped dirty subrect must return None without underflow"
        );
        assert_eq!(
            clipped_consumer.project_dirty_rect(Some([180, 180, 16, 16]), [200, 200]),
            None,
            "dirty subrect past bottom-right clip edge must return None without underflow"
        );

        // 7. 4× magnified bilinear image expands projected dirty rect by half a source texel
        // (`ceil(0.5 * 4.0) = 2` screen px on each side) to cover the full bilinear footprint.
        let mag4x = ImageConsumerRect {
            screen_rect: [0, 0, 256, 256],
            map_rect: Some([0.0, 0.0, 256.0, 256.0]),
            image_size: [64, 64],
        };
        // Dirty texel [10, 20, 1, 1] maps to screen [40..44, 80..84], plus +-2 px bilinear pad
        // -> [38..46, 78..86] = [38, 78, 8, 8] (covers pixels 38..=45 whose uv falls in (9.5, 11.5)).
        assert_eq!(
            mag4x.project_dirty_rect(Some([10, 20, 1, 1]), [64, 64]),
            Some([38, 78, 8, 8]),
            "4x magnified bilinear image must expand dirty rect by ceil(0.5 * scale) per axis"
        );

        // 8. Crossing the 512-consumer cap sets overflow and forces conservative full-frame
        // invalidation (`None` -> `FrameDamage::Full`) instead of under-invalidating evicted images,
        // until a full scene encode with <= 512 consumers clears overflow.
        let mut overflow_scene = ResolvedScene::default();
        let mut first_id = 0u64;
        for i in 0..520u32 {
            let im = Image::gpu_surface(4, 4, ImageFormat::Rgba8);
            if i == 0 {
                first_id = im.texels().id();
            }
            let x = (i % 64) as f32 * 4.0;
            let y = (i / 64) as f32 * 4.0;
            overflow_scene.commands.push(PaintCmd::Image {
                rect: Rect {
                    x,
                    y,
                    w: 4.0,
                    h: 4.0,
                },
                image: im,
                style: ImageStyle::default(),
            });
        }
        let mut ov_enc = GpuSceneEncoder::new();
        ov_enc.encode(&overflow_scene, 1.0, [512, 512], None);
        assert_eq!(
            ov_enc.image_damage_rects(first_id, [4, 4], Some([0, 0, 2, 2])),
            None,
            "overflowing 512-consumer cap must force conservative None (Full) invalidation"
        );
        let escalated = union_compute_dirty_damage(
            &FrameDamage::None,
            [ComputeTargetDamage {
                image_id: first_id,
                image_size: [4, 4],
                dirty_rect: Some([0, 0, 2, 2]),
            }],
            |t| ov_enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
        );
        assert_eq!(escalated, FrameDamage::Full);

        // A subsequent full (unculled) encode with <= 512 consumers clears overflow cleanly.
        ov_enc.encode(&scene, 1.0, [1280, 400], None);
        assert_eq!(
            ov_enc.image_damage_rects(img_id, [1024, 256], Some([64, 0, 16, 256])),
            Some(vec![[164, 50, 16, 256]]),
            "full rebuild under 512 consumers must clear overflow and restore subrect tracking"
        );
    }

    #[test]
    fn set_present_config_propagates_hdr_settings_to_software_renderer() {
        use morf::Color;

        struct EmissiveHdrView;
        impl View for EmissiveHdrView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                col([block(40.0, 40.0).fill(Color::oklch(0.85, 0.25, 145.0).emissive(4.0))])
                    .w(128.0)
                    .h(128.0)
                    .pad(44.0)
                    .fill(Color::oklch(0.0, 0.0, 0.0))
            }
        }

        // Open a CPU-locked editor and let it settle through an initial tick.
        let mut ed = open_ed(128, 128, 1.0, EmissiveHdrView);
        ed.presentation.policy = GpuPolicy::ForcedCpu;
        assert!(
            !ed.tick(0.016).expect("settled tick"),
            "editor must be settled idle before PresentConfig toggle"
        );
        let baseline_pixels = ed.pixmap.data().to_vec();
        let halo_idx = ((64 * 128 + 38) * 4) as usize; // 6 px left of the emissive quad
        assert_eq!(
            baseline_pixels[halo_idx + 1],
            0,
            "without PresentConfig, pixel outside emissive quad must stay black"
        );

        // Passthrough `PresentConfig::default()` must be a true CPU no-op: keep 0-Hz idle on the
        // next tick AND leave pixels bit-for-bit identical even after a later forced repaint
        // (no silent highlight roll-off or dither enabled in `SoftwareRenderer`).
        let before_passthrough = ed.cpu_rasterize_count;
        ed.set_present_config(Some(PresentConfig::default()));
        assert!(
            !ed.tick(0.016).expect("passthrough default tick"),
            "PresentConfig::default() must preserve 0-Hz idle on a settled CPU-locked editor"
        );
        assert_eq!(ed.cpu_rasterize_count, before_passthrough);
        ed.driver.mark_dirty();
        assert!(
            ed.tick(0.016)
                .expect("forced repaint after passthrough default"),
            "forced repaint must re-rasterize the frame"
        );
        assert_eq!(
            ed.pixmap.data(),
            baseline_pixels.as_slice(),
            "PresentConfig::default() must not alter software-rendered pixels on subsequent repaints"
        );
        assert!(!ed.tick(0.016).expect("re-settled tick before HDR enable"));

        // Enabling PresentConfig with bloom on a settled CPU-locked editor must schedule a redraw
        // and update the presented software pixmap on the very next `tick()`.
        let before_raster = ed.cpu_rasterize_count;
        ed.set_present_config(Some(PresentConfig {
            bloom_intensity: 0.75,
            bloom_threshold: 1.0,
            exposure: 1.2,
            dither: false,
            direct: false,
        }));
        assert!(
            ed.tick(0.016).expect("tick after enabling HDR"),
            "enabling PresentConfig must trigger an editor tick redraw even in CPU-locked mode"
        );
        assert!(ed.cpu_rasterize_count > before_raster);
        let hdr_halo_g = ed.pixmap.data()[halo_idx + 1];
        assert!(
            hdr_halo_g > 20,
            "set_present_config must propagate bloom/exposure to SoftwareRenderer on tick (got g={hdr_halo_g})"
        );

        // Settle idle again, then clear PresentConfig back to None (SDR) — must schedule another
        // redraw and clear bloom on the next `tick()`.
        assert!(!ed.tick(0.016).expect("settled HDR tick"));
        let before_clear = ed.cpu_rasterize_count;
        ed.set_present_config(None);
        assert!(
            ed.tick(0.016).expect("tick after clearing HDR"),
            "clearing PresentConfig back to SDR must trigger an editor tick redraw"
        );
        assert!(ed.cpu_rasterize_count > before_clear);
        assert_eq!(
            ed.pixmap.data()[halo_idx + 1],
            0,
            "set_present_config(None) must disable software HDR bloom on tick"
        );
        ed.close();
    }

    #[test]
    fn set_visible_false_trims_gpu_fx_pools_immediately() {
        use morf::Color;

        struct BlurLayerView;
        impl View for BlurLayerView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                col([block(160.0, 120.0)
                    .fill(Color::oklch(0.6, 0.15, 220.0))
                    .effects(morf::EffectChain::new().blur(4.0))])
                .w(256.0)
                .h(256.0)
                .fill(Color::oklch(0.12, 0.01, 260.0))
            }
        }

        let mut ed = open_ed(256, 256, 1.0, BlurLayerView);
        if ed.gpu.capabilities().backend == GpuActiveBackend::ParallelCpu {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but GPU backend is unavailable"
            );
            ed.close();
            return;
        }
        ed.set_present_config(Some(PresentConfig::default()));
        ed.driver.mark_dirty();
        assert!(ed.tick(1.0 / 60.0).expect("GPU blur frame"));
        assert!(
            ed.fx_pool_resident_bytes() > 0,
            "GPU blur frame must populate FX target pool"
        );

        ed.set_visible(false);
        assert_eq!(
            ed.fx_pool_resident_bytes(),
            0,
            "set_visible(false) must trim GPU FX target pools to 0 bytes immediately"
        );
        ed.close();
    }

    #[test]
    fn typed_presentation_state_lifecycle_leaves_zero_stale_flags() {
        struct SimpleView;
        impl View for SimpleView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(160.0, 100.0).fill(Color::oklch(0.3, 0.05, 240.0))
            }
        }

        let mut ed = open_ed(160, 100, 1.0, SimpleView);
        let t0 = Instant::now();
        let refresh = Duration::from_millis(16);

        // 1. Start attached -> simulate Wayland detach -> schedule reattach.
        ed.test_surface_handle = Some(RawSurfaceHandle::Wayland {
            display: 1,
            surface: 2,
        });
        ed.presentation.policy = GpuPolicy::Auto;
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.gpu_state = GpuState::Active;
        ed.presentation.on_surface_detached(true);
        assert!(
            matches!(
                ed.presentation.surface,
                GpuSurfaceState::NeedsReattach { attempts: 0 }
            ),
            "detach with reattach must enter NeedsReattach with zero stale attempts"
        );
        assert!(!ed.presentation.surface.is_attached());
        assert!(!ed.presentation.last_present_was_cpu);
        assert_eq!(ed.presentation.retry, PresentRetry::None);

        // 2. Reattach -> clears busy retry, forces first-visible full frame, zero failed attempts.
        ed.presentation.on_surface_attached();
        assert_eq!(ed.presentation.surface, GpuSurfaceState::Attached);
        assert_eq!(ed.presentation.surface.failed_attempts(), 0);
        assert!(!ed.presentation.surface.needs_reattach());
        assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);
        assert_eq!(ed.presentation.retry, PresentRetry::None);

        // 3. First-visible confirmed recovery -> steady Active state with presented size recorded.
        ed.presentation.on_gpu_confirmed_recovery(Some((160, 100)));
        assert_eq!(ed.presentation.gpu_state, GpuState::Active);
        assert_eq!(ed.presentation.presented_phys_size, Some((160, 100)));
        assert!(!ed.presentation.needs_full_gpu_frame());

        // 4. Busy retry escalation -> BusyImmediate -> BusyPending -> BusyBackoff -> confirmed recovery.
        let trimmed =
            ed.presentation
                .record_gpu_present_outcome(true, PresentOutcome::Busy, 1.0 / 60.0, t0);
        assert!(!trimmed);
        assert_eq!(
            ed.presentation.retry,
            PresentRetry::BusyImmediate { streak: 1 }
        );
        assert!(ed.presentation.needs_full_gpu_frame());
        assert!(ed.presentation.retry.redraw_owed());
        assert!(!ed.presentation.retry.is_waiting());

        assert!(ed.presentation.retry.take_due(t0));
        assert_eq!(
            ed.presentation.retry,
            PresentRetry::BusyPending { streak: 1 }
        );
        assert!(!ed.presentation.retry.redraw_owed());

        // Escalate busy streak past immediate threshold into BusyBackoff.
        for _ in 0..4 {
            let _ = ed.presentation.record_gpu_present_outcome(
                true,
                PresentOutcome::Busy,
                1.0 / 60.0,
                t0,
            );
            let _ = ed.presentation.retry.take_due(t0 + Duration::from_secs(10));
        }
        let _ =
            ed.presentation
                .record_gpu_present_outcome(true, PresentOutcome::Busy, 1.0 / 60.0, t0);
        assert!(matches!(
            ed.presentation.retry,
            PresentRetry::BusyBackoff { .. }
        ));
        assert!(ed.presentation.retry.is_waiting());
        assert!(ed.presentation.retry.busy_streak() >= 4);

        // Recovery clears busy streak/retry and returns to steady Active state.
        let _ =
            ed.presentation
                .record_gpu_present_outcome(true, PresentOutcome::Shown, 1.0 / 60.0, t0);
        ed.presentation.on_gpu_confirmed_recovery(Some((160, 100)));
        assert_eq!(ed.presentation.retry, PresentRetry::None);
        assert_eq!(ed.presentation.retry.busy_streak(), 0);
        assert_eq!(ed.presentation.gpu_state, GpuState::Active);

        // 5. Hide -> detaches Wayland surface, arms reattach & full frame, zero stale busy state.
        ed.set_visible(false);
        assert!(!ed.presentation.surface.is_attached());
        assert!(ed.presentation.surface.needs_reattach());
        assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);
        assert_eq!(ed.presentation.retry, PresentRetry::None);

        // 6. Reopen -> keeps reattach armed and full redraw scheduled without stale flags.
        ed.presentation.clear_reattach_schedule();
        ed.set_visible(true);
        assert!(ed.presentation.needs_full_gpu_frame());
        assert_eq!(ed.presentation.retry, PresentRetry::None);
        assert!(
            ed.presentation
                .retry
                .wake_delay(t0, refresh, false)
                .is_none(),
            "clean reopen must not leave stale retry wake timers"
        );
        ed.close();
    }

    #[test]
    fn single_damage_plan_encodes_at_most_once_per_frame_and_preserves_zero_hz_idle() {
        struct ToggleEffectsView {
            pulse: f32,
            blur_on: bool,
            dirty: bool,
        }
        impl View for ToggleEffectsView {
            fn changed(&mut self) -> bool {
                std::mem::take(&mut self.dirty)
            }
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                let mut children = vec![
                    row([
                        block(48.0, 48.0).fill(Color::oklch(0.35 + self.pulse * 0.2, 0.12, 220.0)),
                        block(80.0, 48.0).fill(Color::oklch(0.2, 0.02, 260.0)),
                        block(48.0, 48.0).fill(Color::oklch(0.55 - self.pulse * 0.2, 0.15, 40.0)),
                    ])
                    .gap(8.0)
                    .pad(8.0),
                ];
                if self.blur_on {
                    children.push(
                        block(190.0, 40.0)
                            .fill(Color::oklcha(0.25, 0.04, 240.0, 0.5))
                            .backdrop_blur(4.0),
                    );
                }
                morf::prelude::stack(children)
                    .w(240.0)
                    .h(120.0)
                    .fill(Color::oklch(0.12, 0.01, 260.0))
            }
        }

        let mut ed = open_ed(
            240,
            120,
            1.0,
            ToggleEffectsView {
                pulse: 0.1,
                blur_on: false,
                dirty: true,
            },
        );
        if ed.gpu.capabilities().backend == GpuActiveBackend::ParallelCpu {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but GPU backend is unavailable"
            );
            ed.close();
            return;
        }
        ed.set_present_config(Some(PresentConfig::default()));

        let assert_max_one_encode = |ed: &mut MorfEditor<ToggleEffectsView>, label: &str| {
            let before = ed.gpu_scene_encode_count();
            let drew = ed.tick(1.0 / 60.0).expect(label);
            let delta = ed.gpu_scene_encode_count() - before;
            assert!(
                drew && delta <= 1,
                "{label}: expected drew=true and <= 1 scene encode, got drew={drew}, encodes={delta}"
            );
        };

        // 1. First full frame.
        assert_max_one_encode(&mut ed, "initial full frame");

        // 2. Partial UI update (two disjoint tiles).
        ed.driver_mut().view_mut().pulse = 0.5;
        ed.driver_mut().view_mut().dirty = true;
        assert_max_one_encode(&mut ed, "partial UI update");

        // 3. Toggle BackdropBlur ON -> upfront plan promotes to Full in 1 encode.
        ed.driver_mut().view_mut().blur_on = true;
        ed.driver_mut().view_mut().pulse = 0.7;
        ed.driver_mut().view_mut().dirty = true;
        assert_max_one_encode(&mut ed, "backdrop blur ON");

        // 4. Two disjoint tiles overlapping live BackdropBlur -> upfront merged bbox in 1 encode!
        ed.driver_mut().view_mut().pulse = 0.25;
        ed.driver_mut().view_mut().dirty = true;
        assert_max_one_encode(&mut ed, "multi-tile partial over backdrop blur");

        // 5. Toggle BackdropBlur OFF -> upfront effects_toggled Full in 1 encode.
        ed.driver_mut().view_mut().blur_on = false;
        ed.driver_mut().view_mut().pulse = 0.4;
        ed.driver_mut().view_mut().dirty = true;
        assert_max_one_encode(&mut ed, "backdrop blur OFF");

        // 6. Resize -> 1 encode.
        ed.resize(280, 140, 1.0);
        assert_max_one_encode(&mut ed, "resize frame");

        // 7. Expose -> 1 encode.
        let before = ed.gpu_scene_encode_count();
        ed.present_expose().expect("expose");
        assert!(
            ed.gpu_scene_encode_count() - before <= 1,
            "expose must execute <= 1 scene encode"
        );

        // 8. Hide -> reveal -> expose -> 1 encode.
        ed.set_visible(false);
        ed.set_visible(true);
        let before = ed.gpu_scene_encode_count();
        ed.present_expose().expect("reveal expose");
        assert!(
            ed.gpu_scene_encode_count() - before <= 1,
            "reveal expose must execute <= 1 scene encode"
        );

        // 9. Strict 0-Hz idle preserved after settle.
        assert!(
            !ed.wants_frame(),
            "static settled editor must not want frames"
        );
        assert!(
            !ed.redraw_owed(),
            "static settled editor must not owe redraws"
        );
        // Mark first-frame shown settled (headless offscreen editor already reported FirstFramePresentOk).
        let wake = ed.autonomous_wake_delay(Instant::now(), Duration::from_millis(16));
        assert!(
            wake.is_none(),
            "settled editor must return None wake delay for 0-Hz idle, got {wake:?}"
        );
        let idle_encodes = ed.gpu_scene_encode_count();
        for _ in 0..5 {
            assert!(
                !ed.tick(1.0 / 60.0).expect("idle tick"),
                "idle tick must not draw"
            );
        }
        assert_eq!(
            ed.gpu_scene_encode_count(),
            idle_encodes,
            "idle ticks must execute zero scene encodes"
        );
        ed.close();
    }

    #[test]
    fn deferred_native_startup_preserves_reattach_across_set_present_config() {
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(160.0, 90.0).fill(Color::oklch(0.25, 0.04, 240.0))
            }
        }

        let mut win = NativeWindow::open(ParentWindow::Headless, 160, 90, "deferred-hdr-reattach")
            .expect("headless window");
        win.set_headless_surface_ready(false);

        let mut ed = MorfEditor::from_window(win, 160, 90, 1.0, Backdrop::Opaque, SolidView)
            .expect("editor");
        ed.test_surface_handle = Some(RawSurfaceHandle::Wayland {
            display: 0x1000,
            surface: 0x2000,
        });
        ed.presentation.policy = GpuPolicy::Auto;
        ed.presentation.surface = GpuSurfaceState::NeedsReattach { attempts: 0 };
        ed.presentation.deferred = DeferredPresent::UntilSurfaceReady;

        // Toggling HDR PresentConfig while native surface is still deferred must NEVER clobber
        // pending native reattachment or enter headless offscreen mode.
        ed.set_present_config(Some(PresentConfig {
            bloom_intensity: 0.35,
            bloom_threshold: 0.8,
            direct: true,
            ..PresentConfig::default()
        }));
        assert_eq!(
            ed.presentation.surface,
            GpuSurfaceState::NeedsReattach { attempts: 0 },
            "set_present_config(Some(hdr)) must preserve NeedsReattach on native windows"
        );
        assert!(
            !ed.presentation.offscreen_present,
            "native window must not enter headless offscreen mode while awaiting surface_ready"
        );
        assert_eq!(ed.presentation.deferred, DeferredPresent::UntilSurfaceReady);

        // Once native surface becomes ready, newly_ready keeps reattachment armed and tick
        // invokes `try_reattach_gpu_surface` (which drains the pending reattach on the ready
        // tick instead of getting stuck in offscreen mode).
        ed.window_mut().set_headless_surface_ready(true);
        assert!(ed.wants_frame());
        let _ = ed.tick(1.0 / 60.0).expect("ready tick");
        assert_eq!(ed.presentation.deferred, DeferredPresent::None);
        assert!(
            !ed.presentation.surface.needs_reattach(),
            "ready tick must invoke try_reattach_gpu_surface and consume pending reattach, got {:?}",
            ed.presentation.surface
        );
        assert!(!ed.presentation.offscreen_present);

        // Contrast: a truly headless editor (no native surface) still enters offscreen mode.
        ed.test_surface_handle = None;
        ed.set_present_config(Some(PresentConfig::default()));
        assert!(ed.presentation.offscreen_present);
        assert!(ed.gpu_target());
        ed.close();
    }

    #[test]
    fn occluded_present_expose_while_surface_not_ready_preserves_until_surface_ready() {
        struct SolidView;
        impl View for SolidView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(160.0, 90.0).fill(Color::oklch(0.22, 0.03, 250.0))
            }
        }

        let mut win =
            NativeWindow::open(ParentWindow::Headless, 160, 90, "occluded-unready-expose")
                .expect("headless window");
        win.set_headless_surface_ready(false);

        let mut ed = MorfEditor::from_window(win, 160, 90, 1.0, Backdrop::Opaque, SolidView)
            .expect("editor");
        ed.test_surface_handle = Some(RawSurfaceHandle::Wayland {
            display: 0x1000,
            surface: 0x2000,
        });
        ed.presentation.deferred = DeferredPresent::UntilSurfaceReady;
        ed.presentation.surface = GpuSurfaceState::Detached { failed_attempts: 0 };
        ed.explicitly_hidden = true;

        // Occluded/hidden expose while !surface_ready must preserve UntilSurfaceReady rather than
        // downgrading to CpuOccluded (which would skip newly_ready reattach when surface_ready flips).
        ed.present_expose().expect("occluded unready expose");
        assert_eq!(
            ed.presentation.deferred,
            DeferredPresent::UntilSurfaceReady,
            "present_expose while !surface_ready must preserve UntilSurfaceReady"
        );

        ed.explicitly_hidden = false;
        ed.window_mut().set_headless_surface_ready(true);
        assert!(
            ed.wants_frame(),
            "preserved UntilSurfaceReady must wake editor when surface becomes ready"
        );
        assert!(ed.tick(1.0 / 60.0).expect("ready tick"));
        assert_eq!(ed.presentation.deferred, DeferredPresent::None);
        ed.close();
    }
}
