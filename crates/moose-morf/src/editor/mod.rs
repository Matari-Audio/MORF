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
    AdapterFilter, AtlasFormat, AtlasTextureDesc, AtlasTextureId, FfiError, FrameDamage, GpuFrame,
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

/// Threshold in ms above which a HAL teardown phase logs at `warn` level instead of `info`.
const TEARDOWN_WARN_THRESHOLD_MS: u64 = 50;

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

    fn record_teardown(&self, phase: &'static str, elapsed_ms: u64, detail: &str) {
        let level = if elapsed_ms >= TEARDOWN_WARN_THRESHOLD_MS {
            "warn"
        } else {
            "info"
        };
        diagnostics::log_event(level, phase, detail);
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
/// Low-frequency attach/visibility probe while an opened view is detached or placeholder-sized
/// before its first visible frame, keeping recovery alive without 10 Hz render spin.
const DETACHED_ATTACH_RETRY: Duration = Duration::from_millis(500);
/// Post-submission grace window for asynchronous GPU presentation backends (e.g. Metal
/// `addCompletedHandler:`) so `ui_never_visible` never fires immediately after first submission
/// while the initial command buffer is still in flight.
const ASYNC_FIRST_PRESENT_CONFIRM_GRACE: Duration = Duration::from_secs(2);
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
    max_image_side: u32,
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

    /// Largest side in texels that `AtlasTextureId::IMAGES` can still grow to. It drops to the current
    /// side when the device has no memory for a larger atlas.
    #[must_use]
    pub fn max_image_side(&self) -> u32 {
        self.0.borrow().max_image_side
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

    fn sync_status(
        &self,
        capability: ComputeCapability,
        available: bool,
        max_image_side: u32,
        atlas_epoch: u64,
    ) {
        let mut s = self.0.borrow_mut();
        s.capability = capability;
        s.available = available;
        s.max_image_side = max_image_side;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FallbackCause {
    Encode(Fallback),
    SubmitFailed,
    NotDispatched,
}

/// Unified GPU presentation lifecycle replacing separate policy and frame-state fields so
/// impossible combinations (such as `RetiredToCpu` or `ForcedCpu` paired with `Active` or
/// `NeedsFull`) are unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuState {
    /// Last frame was presented on the GPU; incremental tile damage is valid.
    Active,
    /// Hardware GPU eligible; next GPU frame must be full (initial frame, resize/expose,
    /// Wayland hide/show, present-config change, shader reload, or post-recovery rebuild).
    NeedsFull,
    /// Temporarily presenting on CPU until the offending scene subset changes (`Encode`) or
    /// frame backoff / `GpuRetryGate` expires (`SubmitFailed` / `NotDispatched`).
    CpuFallback {
        cause: FallbackCause,
        fingerprint: u64,
        retry_in: u32,
        backoff: u32,
    },
    /// Retired to CPU after runtime GPU failures; CPU-locked until `GpuRetryGate` permits
    /// hardware recovery (for example when `DriverFingerprint` changes or retry cooldown expires).
    RetiredToCpu,
    /// Explicitly forced to CPU (`MORF_FORCE_CPU=1`, tripped sentinel, WARP degradation, or
    /// init failure); never eligible for hardware GPU recovery.
    ForcedCpu,
}

impl GpuState {
    const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
    const fn is_gpu_ready(self) -> bool {
        matches!(self, Self::Active | Self::NeedsFull)
    }
    const fn is_cpu_locked(self) -> bool {
        matches!(self, Self::RetiredToCpu | Self::ForcedCpu)
    }
    const fn is_explicit_cpu(self) -> bool {
        matches!(self, Self::ForcedCpu)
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
    /// Enters [`Self::CpuFallback`] unless already CPU-locked (`RetiredToCpu`/`ForcedCpu`).
    /// Returns `true` when the cause was unchanged (or already CPU-locked) to suppress duplicate logs.
    fn enter_cpu_fallback(&mut self, cause: FallbackCause, fingerprint: u64) -> bool {
        if self.is_cpu_locked() {
            return true;
        }
        let same_cause = matches!(*self, Self::CpuFallback { cause: c, .. } if c == cause);
        let backoff = match cause {
            FallbackCause::Encode(_) => 0,
            FallbackCause::SubmitFailed | FallbackCause::NotDispatched => {
                let prev = match *self {
                    Self::CpuFallback { backoff, .. } => backoff,
                    _ => 0,
                };
                Self::next_backoff(prev)
            }
        };
        *self = Self::cpu_fallback(cause, fingerprint, backoff);
        same_cause
    }
}

/// Typed native GPU swapchain attachment state; makes `attached && needs_reattach` and stale
/// reattach attempt counts unrepresentable. Headless offscreen rendering is tracked orthogonally
/// on [`PresentationState::offscreen_present`] so toggling `PresentConfig` never clobbers pending
/// native surface reattachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuSurfaceState {
    Detached {
        failed_attempts: u8,
    },
    NeedsReattach {
        attempts: u8,
    },
    /// A worker builds the pipelines; the CPU draws and the GPU is not used. Not a failure.
    Warming,
    Attached,
}

impl GpuSurfaceState {
    const fn is_attached(self) -> bool {
        matches!(self, Self::Attached)
    }
    const fn needs_reattach(self) -> bool {
        matches!(self, Self::NeedsReattach { .. })
    }
    const fn is_warming(self) -> bool {
        matches!(self, Self::Warming)
    }
    const fn failed_attempts(self) -> u8 {
        match self {
            Self::Detached { failed_attempts: n } | Self::NeedsReattach { attempts: n } => n,
            Self::Warming | Self::Attached => 0,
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
    fn wake_delay(
        self,
        now: Instant,
        refresh: Duration,
        suppress_unseen_backoff: bool,
    ) -> Option<Duration> {
        let dl = match self {
            Self::BusyImmediate { .. } => return Some(refresh),
            Self::BusyBackoff { until, .. } => until,
            Self::UnseenBackoff { until } if !suppress_unseen_backoff => until,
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
    gpu_state: GpuState,
    surface: GpuSurfaceState,
    offscreen_present: bool,
    retry: PresentRetry,
    deferred: DeferredPresent,
    device_loss: DeviceLossTracker,
    presented_phys_size: Option<(u32, u32)>,
    last_present_was_cpu: bool,
    last_gpu_had_effects: bool,
}

impl PresentationState {
    fn new(force_cpu: bool, surface: GpuSurfaceState, retry_init: bool, ready: bool) -> Self {
        Self {
            gpu_state: if force_cpu {
                GpuState::ForcedCpu
            } else if retry_init {
                GpuState::cpu_fallback(FallbackCause::SubmitFailed, 0, GpuState::next_backoff(0))
            } else {
                GpuState::NeedsFull
            },
            surface,
            offscreen_present: false,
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
        self.surface.is_attached() || (self.offscreen_present && !self.gpu_state.is_cpu_locked())
    }
    const fn needs_full_gpu_frame(&self) -> bool {
        !self.gpu_state.is_active()
    }
    fn mark_needs_full(&mut self) {
        if self.gpu_state.is_active() {
            self.gpu_state = GpuState::NeedsFull;
        }
    }
    fn invalidate_gpu_frame(&mut self) {
        if !self.gpu_state.is_cpu_locked() {
            self.gpu_state = GpuState::NeedsFull;
        }
    }
    fn schedule_reattach(&mut self) {
        if !self.gpu_state.is_cpu_locked()
            && let GpuSurfaceState::Detached { failed_attempts: n } = self.surface
            && n < MAX_GPU_REATTACH_ATTEMPTS
        {
            self.surface = GpuSurfaceState::NeedsReattach { attempts: n };
        }
    }
    /// The pipelines are ready: the next frame attaches the surface.
    fn on_warmed(&mut self) {
        if self.surface.is_warming() {
            self.surface = GpuSurfaceState::Detached { failed_attempts: 0 };
            self.schedule_reattach();
            self.mark_needs_full();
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
        self.invalidate_gpu_frame();
        self.retry.clear_busy();
    }
    fn on_surface_detached(&mut self, reattach: bool) {
        let n = self.surface.failed_attempts();
        self.surface =
            if reattach && !self.gpu_state.is_cpu_locked() && n < MAX_GPU_REATTACH_ATTEMPTS {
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
        self.surface = if has_surface && !self.gpu_state.is_cpu_locked() {
            GpuSurfaceState::NeedsReattach { attempts: 0 }
        } else {
            GpuSurfaceState::Detached { failed_attempts: 0 }
        };
        self.invalidate_gpu_frame();
        self.device_loss.stable_frames = 0;
        self.device_loss.recovered_at = (self.device_loss.consecutive > 0).then_some(now);
    }
    fn on_retire_to_cpu(&mut self) {
        self.clear_reattach_schedule();
        if !self.gpu_state.is_explicit_cpu() {
            self.gpu_state = GpuState::RetiredToCpu;
        }
    }
    fn on_retry_hardware(
        &mut self,
        driver_changed: bool,
        force_full_target_rebuild: bool,
        has_surface: bool,
    ) {
        if driver_changed {
            self.device_loss = DeviceLossTracker::default();
        }
        match self.gpu_state {
            GpuState::ForcedCpu => {}
            GpuState::RetiredToCpu => self.gpu_state = GpuState::NeedsFull,
            _ if force_full_target_rebuild => self.gpu_state = GpuState::NeedsFull,
            _ => {}
        }
        if has_surface {
            self.schedule_reattach();
        }
    }
    fn on_gpu_confirmed_recovery(&mut self, phys_size: Option<(u32, u32)>) {
        if !self.gpu_state.is_cpu_locked() {
            self.gpu_state = GpuState::Active;
        }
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
            self.invalidate_gpu_frame();
        }
    }
    fn on_present_config_changed(
        &mut self,
        has_config: bool,
        headless: bool,
        changed: bool,
        hdr_visual_changed: bool,
    ) -> bool {
        let offscreen = has_config
            && !self.surface.is_attached()
            && headless
            && !self.gpu_state.is_cpu_locked();
        self.offscreen_present = offscreen;
        let dirty = offscreen || hdr_visual_changed || (changed && self.surface.is_attached());
        if dirty && self.has_gpu_target() {
            self.invalidate_gpu_frame();
        }
        dirty
    }
    fn tick_submit_fallback_retry(&mut self) -> bool {
        let GpuState::CpuFallback { retry_in, .. } = &mut self.gpu_state else {
            return false;
        };
        if *retry_in > 0 {
            *retry_in -= 1;
            return false;
        }
        true
    }
    fn defer(&mut self, kind: DeferredPresent) {
        self.deferred = kind;
        self.mark_needs_full();
        self.last_present_was_cpu = false;
    }
    #[cfg(test)]
    fn record_gpu_present_outcome(
        &mut self,
        drawn: bool,
        outcome: PresentOutcome,
        refresh: f64,
        now: Instant,
    ) -> bool {
        self.record_gpu_present_outcome_with_unseen_retry(
            drawn,
            outcome,
            refresh,
            now,
            UNSEEN_RETRY,
        )
    }

    fn record_gpu_present_outcome_with_unseen_retry(
        &mut self,
        drawn: bool,
        outcome: PresentOutcome,
        refresh: f64,
        now: Instant,
        unseen_retry: Duration,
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
                    until: now + unseen_retry,
                };
                true
            }
        }
    }
}

/// Typed lifecycle state for the lazily-allocated `IMAGES` GPU atlas; makes compute storage
/// while unregistered and stale registered dimensions while unregistered unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuAtlasState {
    Unregistered {
        preferred_side: u32,
        generation: u64,
    },
    Sampled {
        side: u32,
        generation: u64,
    },
    Storage {
        side: u32,
        generation: u64,
    },
}

impl GpuAtlasState {
    const fn side(self) -> u32 {
        match self {
            Self::Unregistered {
                preferred_side: s, ..
            }
            | Self::Sampled { side: s, .. }
            | Self::Storage { side: s, .. } => s,
        }
    }
    const fn generation(self) -> u64 {
        match self {
            Self::Unregistered { generation, .. }
            | Self::Sampled { generation, .. }
            | Self::Storage { generation, .. } => generation,
        }
    }
    const fn is_registered(self) -> bool {
        !matches!(self, Self::Unregistered { .. })
    }
    const fn has_storage(self) -> bool {
        matches!(self, Self::Storage { .. })
    }
    fn set(&mut self, side: u32, storage: bool, bump: bool) {
        let generation = if bump {
            self.generation().saturating_add(1)
        } else {
            self.generation()
        };
        *self = if storage {
            Self::Storage { side, generation }
        } else {
            Self::Sampled { side, generation }
        };
    }
    fn bump_generation(&mut self) {
        let (Self::Unregistered { generation, .. }
        | Self::Sampled { generation, .. }
        | Self::Storage { generation, .. }) = self;
        *generation = generation.saturating_add(1);
    }
    fn reset(&mut self, preferred_side: u32) {
        *self = Self::Unregistered {
            preferred_side,
            generation: self.generation(),
        };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GpuAtlases {
    images: GpuAtlasState,
    max_side: u32,
    shader_data_registered: bool,
}

impl GpuAtlases {
    const fn new(preferred_side: u32) -> Self {
        Self {
            images: GpuAtlasState::Unregistered {
                preferred_side,
                generation: 0,
            },
            max_side: crate::images::IMAGE_TEXTURE_SIDE,
            shader_data_registered: false,
        }
    }
    fn reset_for_rebuild(&mut self, preferred_side: u32) {
        self.images.reset(preferred_side);
        self.max_side = crate::images::IMAGE_TEXTURE_SIDE;
        self.shader_data_registered = false;
    }
    fn register_images(&mut self, side: u32, storage: bool, force_bump: bool) -> bool {
        let resized = side != self.images.side();
        self.images.set(side, storage, resized || force_bump);
        if resized {
            self.max_side = side;
        }
        resized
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
    features: &[([u8; 4], bool)],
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
    h = mix_u64(h, features.len() as u64);
    for (tag, on) in features {
        h = mix_u64(
            h,
            (u64::from(u32::from_le_bytes(*tag)) << 1) | u64::from(*on),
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
                    features,
                    ..
                } = cmd
                {
                    h = hash_text_run(h, face.content_hash(), *weight, axes, features, text);
                }
            }
            visit_scene_draws(scene, &mut |d| {
                if let D::Text(dt) = d {
                    let fh = dt.font.as_ref().map_or(0, |f| f.content_hash());
                    h = hash_text_run(
                        h ^ 0x9e37_79b9_7f4a_7c15,
                        fh,
                        dt.weight,
                        &dt.axes,
                        &dt.features,
                        &dt.text,
                    );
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

#[derive(Debug)]
struct ActiveClipboardImageSlot {
    id: morf::ClipboardImageRequestId,
    focus_epoch: u64,
    target_focus: Option<morf::Id>,
    started_at_ms: u64,
    timeout_reported: bool,
    job: morf_os::ClipboardImageJob,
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
    gpu_encoder: Box<GpuSceneEncoder>,
    compute: GpuComputeHandle,
    ramp_staging: Vec<u8>,
    curve_staging: Vec<u8>,
    last_gpu_receipt: Option<GpuSubmitReceipt>,
    fallbacks: FallbackCounts,
    /// Set while a worker builds the pipelines; see [`GpuSurfaceState::Warming`].
    warming: Option<crate::warm::Warming>,
    presentation: PresentationState,
    atlas: GpuAtlases,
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
    pending_image_slot: Option<ActiveClipboardImageSlot>,
    active_clipboard_image_id: Option<morf::ClipboardImageRequestId>,
    stale_clipboard_jobs: VecDeque<morf_os::native_window::ClipboardJob>,
    stale_clipboard_image_jobs: VecDeque<morf_os::ClipboardImageJob>,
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
    first_frame_submitted_at: Option<Instant>,
    first_frame_present_ok_reported: bool,
    first_visible_recheck: Option<Instant>,
    eligible_elapsed: Duration,
    last_blocker: Option<&'static str>,
    eligible_since: Option<Instant>,
    was_startup_blocked: bool,
    last_transition: &'static str,
    submitted_frames: u64,
    shown_frames: u32,
    present_counter: Option<Arc<AtomicU64>>,
    busy_frames: u32,
    hidden_frames: u32,
    retry_frames: u32,
    /// Last observed `GpuPresenter::confirmed_present_frames()` count on async-present backends.
    last_confirmed_gpu_presents: u64,
    // Headless tests inject async present counts that Metal normally updates via completion handlers.
    #[cfg(test)]
    test_confirmed_gpu_presents: Option<u64>,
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
        } | FfiError::D3d11DeviceRemoved { .. }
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
    gpu_state: GpuState,
    gpu_surface_attached: bool,
    backend: GpuActiveBackend,
) -> bool {
    !gpu_state.is_cpu_locked()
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

/// Validates descriptors targeting editor-owned core atlases before forwarding to [`GpuPresenter`]
/// so mismatched dimensions/formats or orphaned glyph/ramp tables are rejected without mutating
/// GPU or encoder state. Custom/external atlas IDs pass through unrestricted.
const fn validate_editor_atlas_desc(desc: AtlasTextureDesc) -> Result<(), FfiError> {
    match desc.id {
        AtlasTextureId::GLYPH_CURVES | AtlasTextureId::COLOR_RAMP => Err(FfiError::Backend(
            "cannot replace editor-owned GLYPH_CURVES or COLOR_RAMP atlas",
        )),
        AtlasTextureId::IMAGES => {
            if !matches!(desc.format, AtlasFormat::Rgba8Unorm) {
                return Err(FfiError::AtlasFormatMismatch(desc.id));
            }
            if desc.width != desc.height || desc.width < 4 {
                return Err(FfiError::InvalidDimensions {
                    width: desc.width,
                    height: desc.height,
                });
            }
            Ok(())
        }
        AtlasTextureId::SHADER_DATA => {
            if !matches!(desc.format, AtlasFormat::R32Float) {
                return Err(FfiError::AtlasFormatMismatch(desc.id));
            }
            if desc.width != crate::images::DATA_TEXTURE_SIDE
                || desc.height != crate::images::DATA_TEXTURE_SIDE
            {
                return Err(FfiError::InvalidDimensions {
                    width: desc.width,
                    height: desc.height,
                });
            }
            Ok(())
        }
        _ => Ok(()),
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
            // Compiling can take seconds, and this thread belongs to the host.
            let warming = if !gpu_force_cpu && hw_backend && has_native_surface {
                let wait = if surface_ready {
                    crate::warm::OPEN_WAIT
                } else {
                    Duration::ZERO
                };
                crate::warm::Warming::start(&gpu, window.wake_handle(), wait)
            } else {
                None
            };
            let (display_hz, display_scale_pct) = display_metrics(&window, scale);
            let surface_state = if warming.is_some() {
                GpuSurfaceState::Warming
            } else if gpu_force_cpu || !hw_backend || deferred_gpu_attach {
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
                && !surface_state.is_warming()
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
            let mut gpu_encoder = Box::<GpuSceneEncoder>::default();
            gpu_encoder.set_image_side(image_atlas_side);
            gpu_encoder.set_persistent_records(
                !gpu_force_cpu && gpu.capabilities().backend != GpuActiveBackend::ParallelCpu,
            );
            let cap = gpu.compute_capability();
            compute.sync_status(
                cap,
                !gpu_force_cpu && cap.supported && gpu_surface_attached,
                crate::images::IMAGE_TEXTURE_SIDE,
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
                warming,
                presentation: PresentationState::new(
                    gpu_force_cpu,
                    surface_state,
                    initial_device_retry,
                    surface_ready,
                ),
                atlas: GpuAtlases::new(image_atlas_side),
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
                pending_image_slot: None,
                active_clipboard_image_id: None,
                stale_clipboard_jobs: VecDeque::new(),
                stale_clipboard_image_jobs: VecDeque::new(),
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
                first_frame_submitted_at: None,
                first_frame_present_ok_reported: false,
                first_visible_recheck: None,
                eligible_elapsed: Duration::ZERO,
                last_blocker: None,
                eligible_since: None,
                was_startup_blocked: false,
                last_transition: "opened",
                submitted_frames: 0,
                shown_frames: 0,
                present_counter: None,
                busy_frames: 0,
                hidden_frames: 0,
                retry_frames: 0,
                last_confirmed_gpu_presents: 0,
                #[cfg(test)]
                test_confirmed_gpu_presents: None,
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
            editor.was_startup_blocked = editor.current_startup_blocker().is_some();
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

    fn push_stale_clipboard_image_job(&mut self, job: morf_os::ClipboardImageJob) {
        job.cancel();
        self.stale_clipboard_image_jobs
            .retain(|existing| matches!(existing.try_poll(), morf_os::ClipboardImagePoll::Pending));
        while self.stale_clipboard_image_jobs.len() >= MAX_STALE_CLIPBOARD_JOBS {
            let _ = self.stale_clipboard_image_jobs.pop_front();
        }
        self.stale_clipboard_image_jobs.push_back(job);
    }

    fn invalidate_pending_clipboard_image_except(
        &mut self,
        keep: Option<morf::ClipboardImageRequestId>,
    ) {
        let keep = keep.filter(|id| id.is_valid());
        if self.active_clipboard_image_id != keep {
            self.active_clipboard_image_id = keep;
        }
        self.driver.invalidate_clipboard_image_requests_except(keep);
        if self
            .pending_image_slot
            .as_ref()
            .is_some_and(|slot| Some(slot.id) != keep)
            && let Some(slot) = self.pending_image_slot.take()
        {
            if matches!(slot.job.try_poll(), morf_os::ClipboardImagePoll::Pending) {
                self.push_stale_clipboard_image_job(slot.job);
            } else {
                slot.job.cancel();
            }
        }
    }

    fn invalidate_pending_clipboard(&mut self) {
        self.invalidate_pending_clipboard_preserving(None);
    }

    fn invalidate_pending_clipboard_preserving(
        &mut self,
        keep_image: Option<morf::ClipboardImageRequestId>,
    ) {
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
        self.invalidate_pending_clipboard_image_except(keep_image);
    }

    fn bump_focus_epoch(&mut self) {
        self.focus_epoch = self.focus_epoch.wrapping_add(1);
        self.invalidate_pending_clipboard();
    }

    fn sync_logical_focus_epoch(&mut self) {
        self.sync_logical_focus_epoch_preserving(None);
    }

    fn sync_logical_focus_epoch_preserving(
        &mut self,
        keep_image: Option<morf::ClipboardImageRequestId>,
    ) {
        let current = self.driver.ui().focused_id();
        if current != self.last_logical_focus {
            self.last_logical_focus = current;
            self.focus_epoch = self.focus_epoch.wrapping_add(1);
            self.focus_requested = false;
            self.invalidate_pending_clipboard_preserving(keep_image);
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

    /// Starts an explicit, user-initiated OS clipboard image read for `req`.
    ///
    /// Returns `Some(delivery)` immediately on synchronous OS backends (macOS/Win32/Headless) or
    /// `None` when an asynchronous transfer (Wayland/X11) has been armed in `pending_image_slot`.
    /// Any previously pending image job is cancelled and superseded deterministically.
    fn request_clipboard_image(
        &mut self,
        req: morf::ClipboardImageRequest,
    ) -> Option<morf::ClipboardImageDelivery> {
        self.sync_logical_focus_epoch_preserving(Some(req.id));
        let target_focus = self.driver.ui().focused_id();
        let focus_epoch = self.focus_epoch;
        self.invalidate_pending_clipboard_image_except(Some(req.id));
        self.active_clipboard_image_id = Some(req.id);
        match self
            .window
            .request_clipboard_image_with_limit(req.max_bytes)
        {
            morf_os::ClipboardImageResponse::Ready(outcome) => {
                if matches!(
                    outcome,
                    morf::ClipboardImageOutcome::Timeout | morf::ClipboardImageOutcome::Failed(_)
                ) {
                    let now_ms = self.ui_health_now_ms();
                    if let Some(rec) = self.ui_health.on_clipboard_read_error(now_ms) {
                        self.emit_ui_health(rec);
                    }
                }
                Some(morf::ClipboardImageDelivery {
                    id: req.id,
                    outcome,
                })
            }
            morf_os::ClipboardImageResponse::Pending(job) => {
                self.pending_image_slot = Some(ActiveClipboardImageSlot {
                    id: req.id,
                    focus_epoch,
                    target_focus,
                    started_at_ms: self.ui_health_now_ms(),
                    timeout_reported: false,
                    job,
                });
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
        self.stale_clipboard_image_jobs
            .retain(|job| matches!(job.try_poll(), morf_os::ClipboardImagePoll::Pending));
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
        if let Some(mut slot) = self.pending_image_slot.take() {
            let valid = slot.id.is_valid()
                && self.active_clipboard_image_id == Some(slot.id)
                && slot.focus_epoch == self.focus_epoch
                && slot.target_focus == current_focus
                && !self.close_requested;
            match slot.job.try_poll() {
                morf_os::ClipboardImagePoll::Ready(outcome) => {
                    if valid {
                        if matches!(
                            outcome,
                            morf::ClipboardImageOutcome::Timeout
                                | morf::ClipboardImageOutcome::Failed(_)
                        ) && !slot.timeout_reported
                            && let Some(rec) = self.ui_health.on_clipboard_read_error(now_ms)
                        {
                            self.emit_ui_health(rec);
                        }
                        if self
                            .driver
                            .deliver_clipboard_image(morf::ClipboardImageDelivery {
                                id: slot.id,
                                outcome,
                            })
                        {
                            delivered = true;
                        }
                    }
                }
                morf_os::ClipboardImagePoll::Pending => {
                    if !valid {
                        self.push_stale_clipboard_image_job(slot.job);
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
                        self.pending_image_slot = Some(slot);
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
                self.invalidate_pending_clipboard();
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
        if self.warming.take_if(|w| w.is_finished()).is_some() {
            self.presentation.on_warmed();
            self.pace.deferred_expose = true;
        }
        let surface_ready = self.window.surface_ready();
        let startup_blocked_now =
            self.first_visible_pending() && self.current_startup_blocker().is_some();
        let newly_unblocked =
            self.first_visible_pending() && self.was_startup_blocked && !startup_blocked_now;
        self.was_startup_blocked = startup_blocked_now;
        if self.first_visible_pending() {
            self.sample_startup_visibility(frame_start);
        }
        let cpu_occluded_or_hidden =
            !surface_ready || self.explicitly_hidden || self.reported_surface_occluded();
        let newly_ready =
            surface_ready && self.presentation.deferred == DeferredPresent::UntilSurfaceReady;
        let newly_revealed_cpu =
            self.presentation.deferred == DeferredPresent::CpuOccluded && !cpu_occluded_or_hidden;
        if newly_ready || newly_unblocked {
            if newly_ready
                || (newly_unblocked && self.presentation.deferred == DeferredPresent::CpuOccluded)
            {
                self.presentation.deferred = DeferredPresent::None;
            }
            if newly_ready {
                self.ui_health.bump_surface_epoch();
            }
            self.presentation.mark_needs_full();
            self.presentation.retry.clear_wait_deadlines();
            if self.window.raw_surface_handle().is_some()
                && self.gpu.capabilities().backend != GpuActiveBackend::ParallelCpu
            {
                self.presentation.schedule_reattach();
            }
        }
        if needs_expose || newly_ready || newly_unblocked {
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
                || newly_unblocked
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
        if (needs_expose || newly_ready || newly_unblocked || self.pace.deferred_expose)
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
            || newly_unblocked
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
                let (
                    mut animating,
                    clipboard,
                    request_clipboard,
                    request_clipboard_image,
                    ime,
                    has_file_drag,
                ) = (
                    frame.animating,
                    frame.clipboard,
                    frame.request_clipboard,
                    frame.request_clipboard_image,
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
                    request_clipboard_image,
                    ime,
                    eff_f32,
                    has_file_drag,
                ))
            }),
        );
        #[cfg(feature = "hot-reload")]
        if shader_reloaded {
            self.presentation.invalidate_gpu_frame();
        }
        let now_ms = self.ui_health_now_ms();
        if let Some((
            animating,
            clipboard,
            request_clipboard,
            request_clipboard_image,
            ime,
            eff_scale,
            has_file_drag,
        )) = advanced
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
            let preserve_image_req = request_clipboard_image.map(|req| req.id);
            if preserve_image_req.is_some() {
                self.invalidate_pending_clipboard_image_except(preserve_image_req);
            }
            self.sync_logical_focus_epoch_preserving(preserve_image_req);
            let _ = self.deliver_ready_clipboard_jobs();
            if let Some(clip) = &clipboard {
                self.write_clipboard(clip, NativeWindow::clipboard_set);
            }
            if request_clipboard
                && let Some(clip) = self.request_clipboard(ClipboardPurpose::ClipboardRead)
            {
                self.driver.push_input(self.input.clipboard(clip));
            }
            if let Some(img_req) = request_clipboard_image
                && let Some(delivery) = self.request_clipboard_image(img_req)
            {
                let _ = self.driver.deliver_clipboard_image(delivery);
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
                clipboard_intent: clipboard.is_some()
                    || request_clipboard
                    || request_clipboard_image.is_some(),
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
        let gpu = self.presentation.gpu_state;
        let want_gpu = !gpu.is_explicit_cpu()
            && !self.presentation.surface.is_warming()
            && (self.gpu_target() || self.window.raw_surface_handle().is_some());
        let gpu_candidate = !gpu.is_explicit_cpu()
            && (!force_full || gpu.is_gpu_ready())
            && (self.gpu_target()
                || self.presentation.surface.needs_reattach()
                || matches!(gpu, GpuState::RetiredToCpu));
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
                self.presentation.mark_needs_full();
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
                && !self.presentation.gpu_state.is_explicit_cpu()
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

    fn current_startup_blocker(&self) -> Option<&'static str> {
        self.reported_surface_visibility()
            .as_ref()
            .and_then(|vis| self.startup_blocker(vis))
            .or_else(|| (!self.window.surface_ready()).then_some("surface_not_ready"))
            .or_else(|| (self.phys_width == 0 || self.phys_height == 0).then_some("placeholder"))
    }

    fn startup_first_present_blocked(&self) -> bool {
        self.first_visible_pending()
            && (self.explicitly_hidden
                || self.reported_surface_occluded()
                || self.current_startup_blocker().is_some()
                || self.has_async_gpu_error_pending())
    }

    fn startup_detached_or_placeholder(&self) -> bool {
        self.first_visible_pending()
            && matches!(
                self.current_startup_blocker(),
                Some("detached" | "placeholder")
            )
    }

    #[inline]
    fn confirmed_gpu_presents(&self) -> Option<u64> {
        #[cfg(test)]
        if let Some(c) = self.test_confirmed_gpu_presents {
            return Some(c);
        }
        self.gpu.confirmed_present_frames()
    }

    #[inline]
    fn awaiting_async_first_present(&self, now: Instant) -> bool {
        self.shown_frames == 0
            && self.confirmed_gpu_presents().is_some()
            && !self.startup_first_present_blocked()
            && self.first_frame_submitted_at.is_some_and(|t| {
                now.saturating_duration_since(t) < ASYNC_FIRST_PRESENT_CONFIRM_GRACE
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
            self.was_startup_blocked = false;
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
    /// completed presentation without falsely counting failed command buffers, occluded probes,
    /// or frames whose completion arrived after the view detached or shrank to a `<= 1 px`
    /// placeholder.
    fn sync_confirmed_gpu_presents(&mut self) {
        let Some(confirmed) = self.confirmed_gpu_presents() else {
            return;
        };
        if confirmed > self.last_confirmed_gpu_presents {
            let delta =
                u32::try_from(confirmed - self.last_confirmed_gpu_presents).unwrap_or(u32::MAX);
            self.last_confirmed_gpu_presents = confirmed;
            if self.startup_first_present_blocked() {
                // Consume the stale async completion without marking FirstFramePresentOk so a
                // frame submitted before detach/placeholder shrink cannot disarm recovery.
                self.was_startup_blocked = true;
                self.presentation.mark_needs_full();
                return;
            }
            self.mark_visible_frame_shown(true, delta);
        }
    }

    fn record_frame_present_milestones(
        &mut self,
        gpu_presented: bool,
        outcome: Option<PresentOutcome>,
    ) {
        let now = Instant::now();
        let occluded = self.reported_surface_occluded();
        let startup_blocked = self.startup_first_present_blocked();
        let async_confirmed = gpu_presented
            .then(|| self.confirmed_gpu_presents())
            .flatten();
        let visible_now = if gpu_presented {
            !occluded
                && !startup_blocked
                && !self.has_async_gpu_error_pending()
                && async_confirmed.map_or(outcome == Some(PresentOutcome::Shown), |c| {
                    c > self.last_confirmed_gpu_presents
                })
        } else {
            !self.window.cpu_present_deferred()
                && !occluded
                && !startup_blocked
                && !self.explicitly_hidden
        };
        if gpu_presented
            && !visible_now
            && startup_blocked
            && let Some(c) = async_confirmed
            && c > self.last_confirmed_gpu_presents
        {
            self.last_confirmed_gpu_presents = c;
        }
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
                let delay = if self.startup_detached_or_placeholder() {
                    DETACHED_ATTACH_RETRY
                } else {
                    UNSEEN_RETRY
                };
                self.first_visible_recheck = Some(now + delay);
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
            self.first_frame_submitted_at = Some(now);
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
        let blocker = self.current_startup_blocker();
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
        // Sample visibility BEFORE checking wall-clock timeout so `eligible_ms` is always
        // synchronized with `now` and never reports a stale 0 ms jump 1 ms later.
        if self.shown_frames == 0 {
            self.sample_startup_visibility(now);
        }
        // Do not falsely fire attach-timeout or `ui_never_visible` right after first submission
        // while an async presentation backend (such as Metal `addCompletedHandler:`) still has its
        // initial command buffer in flight; keep a recheck scheduled until confirmation or grace expiry.
        if self.awaiting_async_first_present(now) {
            if self.first_visible_recheck.is_none() {
                self.first_visible_recheck = Some(now + UNSEEN_RETRY);
            }
            return;
        }
        self.maybe_report_wall_clock_attach_visibility_timeout(now);
        if self.shown_frames > 0 || self.never_visible_reported {
            return;
        }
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
        let since_submit = self.first_frame_submitted_at.map_or_else(
            || "none".to_owned(),
            |t| now.saturating_duration_since(t).as_millis().to_string(),
        );
        let reason = format!(
            "role={} {} eligible_ms={} submitted={} occluded_probes={} last={} last_blocker={} since_submit_ms={}",
            self.window_role.label(),
            self.never_visible_reason(),
            self.eligible_elapsed.as_millis(),
            submitted,
            probes,
            self.last_transition,
            self.last_blocker.unwrap_or("none"),
            since_submit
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
            atlas_size: [self.atlas.images.side(); 2],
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
        if self.presentation.surface.is_attached() && !self.presentation.gpu_state.is_cpu_locked() {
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
        if (record_failure || self.presentation.gpu_state.is_cpu_locked())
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
        self.atlas.images.bump_generation();
        self.sync_compute_handle();
    }

    fn try_rebuild_gpu_backend(&mut self) -> bool {
        if self.presentation.gpu_state.is_cpu_locked() {
            return false;
        }
        if self.gpu.capabilities().backend != GpuActiveBackend::ParallelCpu {
            return true;
        }
        let fail_rebuild = |ed: &mut Self, detail: String| {
            if ed.record_device_loss(Instant::now()) == GpuRecoveryAction::RetireToCpuFallback {
                diagnostics::log_event("warn", "gpu.rebuild_retired_to_cpu", &detail);
                ed.record_software_render("rebuild.retired", &detail);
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
                    let ok_detail = format!(
                        "rebuild_succeeded backend={} consecutive_losses={}",
                        gpu_backend_label(self.gpu.capabilities().backend),
                        self.presentation.device_loss.consecutive
                    );
                    diagnostics::log_event("info", "gpu.rebuild_succeeded", &ok_detail);
                    self.record_milestone(
                        moose_core::diagnostics::Milestone::GpuDeviceOk,
                        &ok_detail,
                    );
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
        if self.presentation.surface.is_attached() || self.presentation.gpu_state.is_cpu_locked() {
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
                // The view may have chosen CPU drawing before this frame attached the surface.
                self.driver.mark_dirty();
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
                self.presentation.invalidate_gpu_frame();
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
                    self.presentation.gpu_state,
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
        self.presentation.gpu_state.is_gpu_ready()
            && (self.gpu_target()
                || (self.presentation.surface.needs_reattach()
                    && !matches!(
                        self.gpu.capabilities().backend,
                        GpuActiveBackend::ParallelCpu
                    )))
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
            let interactive_active = extra_active
                || self.last_animating
                || self.pace.owed
                || self.pace.deferred_expose
                || self.redraw_owed()
                || self.driver.ui().is_animating();
            let wants_meter_frame =
                !interactive_active && self.with_diag_session(|this| this.driver.wants_frame());
            if !interactive_active && !wants_meter_frame {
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
            // Passive audio meters (`wants_frame()` without active input or animations) do not need
            // 144-240 Hz redraws: cap passive meter cadence to 60 Hz while waking immediately at full
            // display refresh (0 ms on discrete clicks/keys) as soon as user input arrives.
            const PASSIVE_METER_PERIOD: Duration = Duration::from_nanos(16_666_667);
            let target_deadline = if wants_meter_frame {
                now + period.max(PASSIVE_METER_PERIOD)
            } else {
                now + period
            };
            let interactive_deadline = now + period;
            self.wait_until_deadline(
                stop,
                &fds,
                target_deadline,
                |ed, did_wake, extra_ready, needs_expose, resize_pending| {
                    let pace_ready = resize_pending
                        && ed.window.surface_ready()
                        && !ed.pace.too_soon(ed.refresh_interval());
                    let user_input_wake = wants_meter_frame
                        && did_wake
                        && (ed.driver.has_discrete_input()
                            || Instant::now() >= interactive_deadline);
                    extra_ready || user_input_wake || (needs_expose && pace_ready)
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
        self.presentation.retry.redraw_owed()
            || self.has_async_gpu_error_pending()
            || self
                .warming
                .as_ref()
                .is_some_and(crate::warm::Warming::is_finished)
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
        if self.has_async_gpu_error_pending()
            || self
                .warming
                .as_ref()
                .is_some_and(crate::warm::Warming::is_finished)
        {
            return Some(refresh_delay);
        }
        let suppress_unseen_spin = self.startup_detached_or_placeholder();
        if let Some(delay) =
            self.presentation
                .retry
                .wake_delay(now, refresh_delay, suppress_unseen_spin)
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
            .filter(|_| !suppress_unseen_spin)
            .map(|at| at.saturating_duration_since(now));
        let ui_health = self.ui_health_wake_delay(refresh_delay);
        let awaiting_async = self.awaiting_async_first_present(now);
        let wall_clock = (self.first_visible_pending()
            && !self.wall_clock_visibility_timeout_reported
            && !awaiting_async)
            .then(|| {
                (self.opened_at + WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT)
                    .saturating_duration_since(now)
            });
        // Keep a low-frequency attach/visibility retry alive while the first visible frame is
        // blocked by a detached, placeholder, or covered host view (e.g. deferred AU hosting) so
        // the editor never goes permanently dormant before rendering its first visible frame.
        let blocked_attach_retry = (self.first_visible_pending()
            && self.current_startup_blocker().is_some())
        .then_some(DETACHED_ATTACH_RETRY);
        let async_confirm = awaiting_async.then_some(UNSEEN_RETRY);
        [
            blink,
            first,
            ui_health,
            wall_clock,
            blocked_attach_retry,
            async_confirm,
        ]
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
        let retry_armed = self.retry_gate_armed();
        match self.presentation.gpu_state {
            GpuState::ForcedCpu => false,
            GpuState::RetiredToCpu => retry_armed && self.evaluate_retry_gate_now(),
            GpuState::Active | GpuState::NeedsFull => true,
            GpuState::CpuFallback {
                cause: FallbackCause::Encode(why),
                fingerprint,
                ..
            } => fallback_fingerprint(self.driver.ui().scene(), why) != fingerprint,
            GpuState::CpuFallback {
                cause: FallbackCause::SubmitFailed | FallbackCause::NotDispatched,
                ..
            } => {
                if retry_armed {
                    self.evaluate_retry_gate_now()
                } else {
                    self.presentation.tick_submit_fallback_retry()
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
        let same_cause = self
            .presentation
            .gpu_state
            .enter_cpu_fallback(cause, fingerprint);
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
            && !self.presentation.gpu_state.is_cpu_locked()
            && self.gpu.capabilities().backend != GpuActiveBackend::ParallelCpu
            && !scene_has_unfit_image_beyond_max(self.driver.ui().scene(), self.atlas.max_side)
        {
            while let Some(next_side) =
                crate::images::next_image_atlas_side(self.atlas.images.side())
                    .filter(|&s| s <= self.atlas.max_side)
            {
                let desc = AtlasTextureDesc::images(AtlasTextureId::IMAGES, next_side)
                    .with_storage(self.atlas.images.has_storage());
                match self.gpu.register_atlas(desc) {
                    Ok(()) => {
                        self.atlas
                            .images
                            .set(next_side, self.atlas.images.has_storage(), true);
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
                        // Tell the view, so that it can ask for images that fit.
                        self.atlas.max_side = self.atlas.images.side();
                        self.sync_compute_handle();
                        self.driver.mark_dirty();
                        diagnostics::log_event(
                            "warn",
                            "gpu.atlas_grow_failed",
                            &format!(
                                "images atlas grow {} -> {} failed ({:?}): {err}",
                                self.atlas.images.side(),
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
        let unseen_retry = if self.startup_detached_or_placeholder() {
            DETACHED_ATTACH_RETRY
        } else {
            UNSEEN_RETRY
        };
        if self
            .presentation
            .record_gpu_present_outcome_with_unseen_retry(
                drawn,
                outcome,
                interval,
                Instant::now(),
                unseen_retry,
            )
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
            self.presentation.invalidate_gpu_frame();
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
            if !self.atlas.images.has_storage() && self.gpu.supports_compute() {
                match register_images_atlas_with(self.atlas.images.side(), true, |d| {
                    self.gpu.register_atlas(d)
                }) {
                    Ok(side) => {
                        if self.atlas.register_images(side, true, true) {
                            self.gpu_encoder.images_mut().resize_side(side);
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
            if images && !self.atlas.images.is_registered() {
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
                        let recovering_from_loss = self.presentation.device_loss.consecutive > 0
                            && self.presentation.device_loss.stable_frames == 0;
                        let shown_sz =
                            (receipt.draw_calls > 0 || receipt.damage_px > 0).then_some((pw, ph));
                        self.presentation.on_gpu_confirmed_recovery(shown_sz);
                        self.gpu.record_submit_success();
                        self.release_cpu_buffers_if_gpu_active();
                        if recovering_from_loss {
                            let ok_detail = format!(
                                "rebuild_first_frame_ok backend={} mode={}",
                                gpu_backend_label(self.gpu.capabilities().backend),
                                self.gpu.swapchain_mode_name(),
                            );
                            diagnostics::log_event(
                                "info",
                                "gpu.rebuild_first_frame_ok",
                                &ok_detail,
                            );
                            self.record_milestone(
                                moose_core::diagnostics::Milestone::FirstFramePresentOk,
                                &ok_detail,
                            );
                        }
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
        let removed_tag = e
            .d3d11_device_removed_reason()
            .map_or_else(String::new, |r| {
                format!(
                    ", removed_reason=0x{:08X} ({})",
                    r.cast_unsigned(),
                    morf_hal_native::resilience::d3d11_hresult_name(r)
                )
            });
        let detail = format!(
            "{reporting_backend:?}: submit_frame failed ({error_class:?} -> {action:?}{frame_tag}{removed_tag}): {e}"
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
                self.detach_gpu_surface(&format!(
                    "device lost (bounded rebuild scheduled{removed_tag}): {e}"
                ));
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
            self.presentation.on_retry_hardware(
                driver_changed,
                force_full_target_rebuild,
                self.window.raw_surface_handle().is_some(),
            );
            if force_full_target_rebuild {
                self.driver.mark_dirty();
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
        self.presentation.gpu_state.is_cpu_locked()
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
        if self.presentation.on_present_config_changed(
            config.is_some(),
            self.raw_surface_handle().is_none(),
            changed,
            hdr_visual_changed,
        ) {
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
        let avail =
            !self.presentation.gpu_state.is_cpu_locked() && cap.supported && self.gpu_target();
        self.compute.sync_status(
            cap,
            avail,
            self.atlas.max_side,
            self.gpu_encoder
                .images()
                .reset_count()
                .saturating_add(self.atlas.images.generation()),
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
        let res = validate_editor_atlas_desc(desc).and_then(|()| self.gpu.register_atlas(desc));
        if res.is_ok() {
            if id == AtlasTextureId::IMAGES {
                let side = desc.width;
                self.atlas.images.set(side, desc.storage, true);
                self.atlas.max_side = self.atlas.max_side.max(side);
                if side != self.gpu_encoder.images().side() {
                    self.gpu_encoder.images_mut().resize_side(side);
                } else {
                    self.gpu_encoder.images_mut().reset();
                }
                self.presentation.mark_needs_full();
                self.driver.mark_dirty();
                self.sync_compute_handle();
            } else if id == AtlasTextureId::SHADER_DATA {
                self.atlas.shader_data_registered = true;
                self.gpu_encoder.data_mut().reset();
                self.presentation.mark_needs_full();
                self.driver.mark_dirty();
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
        match register_images_atlas_with(self.atlas.images.side(), false, |desc| {
            self.gpu.register_atlas(desc)
        }) {
            Ok(side) => {
                if !self.atlas.register_images(side, false, false) {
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
/// The VST3 SDK assigns the primary command/shortcut key (`Ctrl` on Windows/Linux, `Cmd`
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
mod tests;
