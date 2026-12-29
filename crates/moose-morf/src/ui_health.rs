#![forbid(unsafe_code)]
//! Bounded, privacy-minimized live `ui_health_v1` automatic bug detectors for [`crate::MorfEditor`].
//!
//! All monitor state fits within a fixed `<= 2 KiB` per-editor footprint with **strictly zero
//! heap allocations during steady-state per-frame monitoring**. Only the rare cold emission path
//! ([`UiHealthMonitor::build_record`]) allocates the short static ASCII `String` fields required
//! by [`UiHealthRecord`]. Widget identifiers are never stored or exported; comparisons use a
//! per-monitor randomized salted 64-bit hash token, and every emitted [`UiHealthRecord`] carries
//! only static closed ASCII tokens validated against `moose_core::diagnostics`'s `ui_health_v1`
//! schema.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use moose_core::diagnostics::{
    UI_HEALTH_STALL_BIN_COUNT, UiHealthDetector, UiHealthRecord, UiSurfaceRoute, UiWindowRole,
};

/// Maximum logical pointer excursion (in logical units) still classified as a clean click.
pub(crate) const DEAD_CLICK_MAX_EXCURSION_PX: f32 = 4.0;
const DEAD_CLICK_MAX_EXCURSION_SQ: f32 = DEAD_CLICK_MAX_EXCURSION_PX * DEAD_CLICK_MAX_EXCURSION_PX;
/// Minimum processed builds after primary release before a click can be declared unmatched.
pub(crate) const DEAD_CLICK_ACK_MIN_BUILDS: u8 = 2;
/// Minimum elapsed wall time (ms) after primary release before a click can be declared unmatched.
/// Kept strictly above the standard 300–500 ms double-click interval so the first click of a
/// double-click never settles prematurely before its partner arrives.
pub(crate) const DEAD_CLICK_ACK_MIN_MS: u64 = 550;
/// Unmatched clean click pairs on the same target token required to emit `DeadClick`.
pub(crate) const DEAD_CLICK_BURST_COUNT: usize = 3;
/// Rolling window (ms) for [`DEAD_CLICK_BURST_COUNT`].
pub(crate) const DEAD_CLICK_BURST_WINDOW_MS: u64 = 8_000;

/// Rejected explicit user focus requests for the same logically focused text field required to emit.
pub(crate) const FOCUS_REJECT_THRESHOLD: usize = 2;
/// Rolling window (ms) for [`FOCUS_REJECT_THRESHOLD`].
pub(crate) const FOCUS_REJECT_WINDOW_MS: u64 = 5_000;

/// Async clipboard read failures/timeouts within [`CLIPBOARD_READ_FAIL_WINDOW_MS`] required to emit.
pub(crate) const CLIPBOARD_READ_FAIL_THRESHOLD: usize = 2;
/// Rolling window (ms) for async clipboard read failures/timeouts.
pub(crate) const CLIPBOARD_READ_FAIL_WINDOW_MS: u64 = 30_000;
/// Elapsed wall time (ms) after which an unanswered async clipboard job counts as timed out.
pub(crate) const ASYNC_CLIPBOARD_READ_TIMEOUT_MS: u64 = 2_000;

/// Minimum host-expected logical width/height (pt) to arm tiny-viewport detection without an attached handle.
pub(crate) const EXPECTED_VIEWPORT_MIN_PT: u32 = 64;
/// Observed logical width or height (pt) at or below which a visible viewport is considered tiny.
pub(crate) const TINY_VIEWPORT_MAX_PT: u32 = 2;
/// Consecutive eligible snapshots required before emitting `StuckZeroOrTinyViewport`.
pub(crate) const TINY_VIEWPORT_MIN_SNAPSHOTS: u32 = 3;
/// Minimum eligible visible duration (ms) spanned by tiny snapshots before emitting.
pub(crate) const TINY_VIEWPORT_MIN_MS: u64 = 3_000;
/// Bounded wake interval (ms) while `StuckZeroOrTinyViewport` is armed on a static/timerless editor.
pub(crate) const TINY_VIEWPORT_POLL_INTERVAL_MS: u64 = 1_000;

/// Frame stall thresholds and rolling windows for `MainThreadFrameStall`.
pub(crate) const STALL_250_MS: u64 = 250;
pub(crate) const STALL_250_COUNT: usize = 3;
pub(crate) const STALL_250_WINDOW_MS: u64 = 10_000;
pub(crate) const STALL_500_MS: u64 = 500;
pub(crate) const STALL_500_COUNT: usize = 2;
pub(crate) const STALL_500_WINDOW_MS: u64 = 30_000;
pub(crate) const STALL_2000_MS: u64 = 2_000;

/// Minimum complete drains, builds, and elapsed time (ms) after cancel/release before capture is stuck.
pub(crate) const CANCEL_STUCK_MIN_DRAINS: u8 = 1;
pub(crate) const CANCEL_STUCK_MIN_BUILDS: u8 = 2;
pub(crate) const CANCEL_STUCK_MIN_MS: u64 = 250;

/// Wall-clock double/multi-click window (ms), matching `morf::DEFAULT_DOUBLE_CLICK_MAX_SECS` (0.50 s).
const DEAD_CLICK_MULTI_CLICK_WINDOW_MS: u64 = 500;

const STAGE_DEAD_CLICK: &str = "ui.health.dead_click";
const REASON_UNMATCHED_PRIMARY_CLICK: &str = "unmatched_primary_click";
const EVIDENCE_INPUT_ACTION_GAP: &str = "input_action_gap";

const STAGE_FOCUS: &str = "ui.health.focus";
const REASON_FOCUS_REQUEST_REJECTED: &str = "focus_request_rejected";
const EVIDENCE_NATIVE_RESPONDER_GAP: &str = "native_responder_gap";

const STAGE_CLIPBOARD: &str = "ui.health.clipboard";
const REASON_CLIPBOARD_WRITE_FAILED: &str = "clipboard_write_failed";
const REASON_CLIPBOARD_READ_FAILED: &str = "clipboard_read_failed";
const EVIDENCE_OS_CLIPBOARD_RESULT: &str = "os_clipboard_result";

const STAGE_DIALOG: &str = "ui.health.dialog";
const REASON_DIALOG_FAILED: &str = "dialog_failed";
const EVIDENCE_OS_DIALOG_RESULT: &str = "os_dialog_result";

const STAGE_VIEWPORT: &str = "ui.health.viewport";
const REASON_TINY_VIEWPORT: &str = "tiny_viewport_while_visible";
const EVIDENCE_GEOMETRY_SNAPSHOT: &str = "geometry_snapshot";

const STAGE_FRAME_STALL: &str = "ui.health.frame_stall";
const REASON_FRAME_BUDGET_EXCEEDED: &str = "frame_budget_exceeded";
const EVIDENCE_FRAME_TIMING_HISTOGRAM: &str = "frame_timing_histogram";

const STAGE_CANCEL_STUCK: &str = "ui.health.cancel_stuck";
const REASON_CAPTURE_SURVIVED_CANCEL: &str = "capture_survived_cancel";
const EVIDENCE_POINTER_LIFECYCLE: &str = "pointer_lifecycle";

const STAGE_ATTACH_TIMEOUT: &str = "ui.health.attach_timeout";
const EVIDENCE_ATTACH_VISIBILITY_TIMEOUT: &str = "attach_visibility_timeout";

const STAGE_OPEN: &str = "ui.health.open";
const REASON_OPEN_ERROR: &str = "open_error";
const REASON_INITIAL_TICK_ERROR: &str = "initial_tick_error";
const EVIDENCE_EMBEDDED_OPEN_ERROR: &str = "embedded_open_error";
const EVIDENCE_INITIAL_TICK_ERROR: &str = "initial_tick_error";

static NEXT_TOKEN_SALT: AtomicU64 = AtomicU64::new(1);

fn next_token_salt() -> u64 {
    let seq = NEXT_TOKEN_SALT.fetch_add(1, Ordering::Relaxed);
    RandomState::new().hash_one(seq).max(1)
}

/// Per-editor action acknowledgment epoch counter shared exclusively between one editor and its
/// own window manager / handles (never process-global).
#[derive(Clone, Debug, Default)]
pub(crate) struct EditorActionScope(Rc<Cell<u64>>);

impl EditorActionScope {
    #[inline]
    #[must_use]
    pub(crate) fn epoch(&self) -> u64 {
        self.0.get()
    }

    #[inline]
    pub(crate) fn bump(&self) {
        self.0.set(self.0.get().wrapping_add(1));
    }

    /// Enters this editor's action-acknowledgment scope on the current UI thread for the duration
    /// of the returned guard (restoring any outer editor scope on drop).
    #[must_use]
    pub(crate) fn enter(&self) -> EditorActionScopeGuard {
        let prev =
            CURRENT_EDITOR_ACTION_SCOPE.with(|slot| slot.borrow_mut().replace(Rc::clone(&self.0)));
        EditorActionScopeGuard(prev)
    }
}

pub(crate) struct EditorActionScopeGuard(Option<Rc<Cell<u64>>>);

impl Drop for EditorActionScopeGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        CURRENT_EDITOR_ACTION_SCOPE.with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

thread_local! {
    static CURRENT_EDITOR_ACTION_SCOPE: RefCell<Option<Rc<Cell<u64>>>> = const { RefCell::new(None) };
    static MODAL_WAIT_SUSPEND_DEPTH: Cell<u32> = const { Cell::new(0) };
    static TICK_OBSERVED_MODAL_WAIT: Cell<bool> = const { Cell::new(false) };
}

/// Records an observable action acknowledgment (parameter edit, URL launch, or child window op)
/// strictly against the currently active editor's [`EditorActionScope`] (no-op if none).
#[inline]
pub(crate) fn record_editor_action_ack() {
    CURRENT_EDITOR_ACTION_SCOPE.with(|slot| {
        if let Some(counter) = slot.borrow().as_ref() {
            counter.set(counter.get().wrapping_add(1));
        }
    });
}

/// RAII guard suspending `ui_health_v1` `MainThreadFrameStall` accounting while a synchronous
/// modal wait (such as an OS file picker or native modal alert) runs on the UI thread.
#[derive(Debug)]
pub struct UiHealthModalSuspendGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for UiHealthModalSuspendGuard {
    fn drop(&mut self) {
        MODAL_WAIT_SUSPEND_DEPTH.with(|depth| {
            depth.set(depth.get().saturating_sub(1));
        });
    }
}

/// Suspends `ui_health_v1` main-thread frame-stall timing for the duration of a blocking modal
/// wait on the current UI thread (e.g., native OS file dialogs or modal prompts).
#[must_use]
pub fn suspend_ui_health_modal_wait() -> UiHealthModalSuspendGuard {
    MODAL_WAIT_SUSPEND_DEPTH.with(|depth| {
        depth.set(depth.get().saturating_add(1));
    });
    TICK_OBSERVED_MODAL_WAIT.with(|flag| flag.set(true));
    UiHealthModalSuspendGuard {
        _not_send: std::marker::PhantomData,
    }
}

pub(crate) fn begin_tick_modal_tracking() {
    let already_suspended = MODAL_WAIT_SUSPEND_DEPTH.with(|depth| depth.get() > 0);
    TICK_OBSERVED_MODAL_WAIT.with(|flag| flag.set(already_suspended));
}

pub(crate) fn take_tick_modal_suspended() -> bool {
    let active_now = MODAL_WAIT_SUSPEND_DEPTH.with(|depth| depth.get() > 0);
    TICK_OBSERVED_MODAL_WAIT.with(|flag| flag.replace(active_now) || active_now)
}

/// Maps an explicit [`morf_os::FloatingWindowRole`] onto the closed [`UiWindowRole`] vocabulary.
///
/// `moose_core::diagnostics::UiWindowRole` currently defines `Main`, `Settings`, `About`,
/// `Diagnostics`, `License`, `Popup`, and `Unknown` (no dedicated `Inspector` variant), so
/// [`morf_os::FloatingWindowRole::Inspector`] maps explicitly to [`UiWindowRole::Popup`].
#[must_use]
pub(crate) const fn map_floating_window_role(role: morf_os::FloatingWindowRole) -> UiWindowRole {
    match role {
        morf_os::FloatingWindowRole::Settings => UiWindowRole::Settings,
        morf_os::FloatingWindowRole::About => UiWindowRole::About,
        morf_os::FloatingWindowRole::Diagnostics => UiWindowRole::Diagnostics,
        morf_os::FloatingWindowRole::License => UiWindowRole::License,
        morf_os::FloatingWindowRole::Inspector | morf_os::FloatingWindowRole::Popup => {
            UiWindowRole::Popup
        }
        _ => UiWindowRole::Popup,
    }
}

/// Maps a `morf_os::ParentWindow` to the corresponding closed [`UiSurfaceRoute`].
#[must_use]
pub(crate) const fn route_for_parent(parent: morf_os::ParentWindow) -> UiSurfaceRoute {
    match parent {
        morf_os::ParentWindow::X11(0)
        | morf_os::ParentWindow::Wayland(0)
        | morf_os::ParentWindow::Win32(0)
        | morf_os::ParentWindow::AppKit(0) => UiSurfaceRoute::Standalone,
        morf_os::ParentWindow::X11(_)
        | morf_os::ParentWindow::Wayland(_)
        | morf_os::ParentWindow::WaylandOnDisplay { .. }
        | morf_os::ParentWindow::WaylandNested { .. }
        | morf_os::ParentWindow::Win32(_)
        | morf_os::ParentWindow::AppKit(_) => UiSurfaceRoute::Embedded,
        morf_os::ParentWindow::Headless => UiSurfaceRoute::Unknown,
    }
}

/// Builds a privacy-minimized `ui_health_v1` record when embedded editor open fails before a
/// `MorfEditor` instance can be constructed.
#[must_use]
pub(crate) fn build_open_error_record(
    window_role: UiWindowRole,
    route: UiSurfaceRoute,
    expected_size: [u32; 2],
) -> UiHealthRecord {
    let mut rec = UiHealthRecord::new(UiHealthDetector::PipelineOrReplayFailure);
    rec.stage = STAGE_OPEN.to_owned();
    rec.reason = REASON_OPEN_ERROR.to_owned();
    rec.evidence_class = EVIDENCE_EMBEDDED_OPEN_ERROR.to_owned();
    rec.window_role = window_role;
    rec.route = route;
    rec.expected_size = expected_size;
    rec
}

/// Maps a frame wall-clock duration (ms) to its index in the 11-bin `stall_bins` histogram:
/// `<=8, 16, 33, 50, 100, 250, 500, 1000, 2000, 5000, >5000 ms`.
#[inline]
#[must_use]
pub(crate) const fn stall_bin_index(frame_ms: u64) -> usize {
    match frame_ms {
        0..=8 => 0,
        9..=16 => 1,
        17..=33 => 2,
        34..=50 => 3,
        51..=100 => 4,
        101..=250 => 5,
        251..=500 => 6,
        501..=1_000 => 7,
        1_001..=2_000 => 8,
        2_001..=5_000 => 9,
        _ => 10,
    }
}

/// Window/surface identity attached to every emitted [`UiHealthRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UiHealthContext {
    pub(crate) window_role: UiWindowRole,
    pub(crate) route: UiSurfaceRoute,
    pub(crate) window_ordinal: u16,
    pub(crate) surface_epoch: u32,
}

impl Default for UiHealthContext {
    fn default() -> Self {
        Self {
            window_role: UiWindowRole::Main,
            route: UiSurfaceRoute::Unknown,
            window_ordinal: 0,
            surface_epoch: 1,
        }
    }
}

/// Snapshot of observable view/editor state used to detect click acknowledgments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ActionSnapshot {
    pub(crate) logical_focus_token: Option<u64>,
    pub(crate) overlay_count: u32,
    pub(crate) scene_hash: Option<u64>,
    pub(crate) scroll_gen: u64,
    pub(crate) editor_action_epoch: u64,
}

impl ActionSnapshot {
    #[inline]
    fn non_scene_changed(self, other: Self) -> bool {
        self.logical_focus_token != other.logical_focus_token
            || self.overlay_count != other.overlay_count
            || self.scroll_gen != other.scroll_gen
            || self.editor_action_epoch != other.editor_action_epoch
    }
}

/// Per-build action signals captured during `Driver::advance` and post-frame host syncing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FrameSignals {
    pub(crate) full_build: bool,
    pub(crate) multi_click: bool,
    pub(crate) view_changed: bool,
    pub(crate) clipboard_intent: bool,
    pub(crate) file_drag_intent: bool,
    pub(crate) close_requested: bool,
    pub(crate) resize_requested: bool,
    pub(crate) animation_started: bool,
    pub(crate) scene_diff_non_empty: bool,
}

impl FrameSignals {
    #[inline]
    const fn any_explicit_action_ack(self) -> bool {
        self.clipboard_intent
            || self.file_drag_intent
            || self.close_requested
            || self.resize_requested
            || self.animation_started
    }
}

/// Geometry and visibility snapshot fed to the `StuckZeroOrTinyViewport` detector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ViewportSample {
    pub(crate) expected_size: [u32; 2],
    pub(crate) actual_size: [u32; 2],
    pub(crate) attached_window: bool,
    pub(crate) visible: bool,
    pub(crate) minimized_or_occluded: bool,
    pub(crate) resizing: bool,
    pub(crate) closing: bool,
    pub(crate) occlusion_bits: u32,
}

#[derive(Debug, Clone, Copy)]
struct InFlightPrimaryClick {
    target_token: u64,
    baseline_target_visual_hash: u64,
    down_pos: [f32; 2],
    max_excursion_sq: f32,
    baseline: ActionSnapshot,
    background_animating: bool,
    acked_during_press: bool,
}

#[derive(Debug, Clone, Copy)]
struct PendingClickAck {
    target_token: u64,
    baseline_target_visual_hash: u64,
    released_at_ms: u64,
    builds_seen: u8,
    background_animating: bool,
    wall_clock_rapid: bool,
    wall_clock_spaced_single: bool,
    baseline: ActionSnapshot,
}

#[derive(Debug, Clone, Copy)]
struct UnmatchedClick {
    target_token: u64,
    at_ms: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct FocusRejectState {
    logical_focus_token: Option<u64>,
    reject_times_ms: [Option<u64>; 4],
    accepted_edit_in_focus: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct TinyViewportState {
    snapshots: u32,
    elapsed_ms: u64,
    last_sample_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct CancelWatch {
    armed_at_ms: u64,
    drains_seen: u8,
    builds_seen: u8,
}

fn push_rolling_timestamp<const N: usize>(
    slots: &mut [Option<u64>; N],
    now_ms: u64,
    window_ms: u64,
) -> usize {
    let mut oldest_idx = 0usize;
    let mut oldest_ts = u64::MAX;
    let mut free_idx = None;
    for (idx, slot) in slots.iter_mut().enumerate() {
        if let Some(ts) = *slot {
            if now_ms.saturating_sub(ts) > window_ms {
                *slot = None;
                if free_idx.is_none() {
                    free_idx = Some(idx);
                }
            } else if ts < oldest_ts {
                oldest_ts = ts;
                oldest_idx = idx;
            }
        } else if free_idx.is_none() {
            free_idx = Some(idx);
        }
    }
    let write_idx = free_idx.unwrap_or(oldest_idx);
    slots[write_idx] = Some(now_ms);
    slots.iter().filter(|s| s.is_some()).count()
}

/// Bounded (`<= 2 KiB`), zero-per-frame-allocation live `ui_health_v1` detector state machine.
#[derive(Debug)]
pub(crate) struct UiHealthMonitor {
    context: UiHealthContext,
    token_salt: u64,
    eligible_elapsed_ms: u64,
    last_eligible_sample_ms: Option<u64>,
    attempt_occlusion_bits: u32,
    snapshot_occlusion_bits: u32,
    expected_size: [u32; 2],
    actual_size: [u32; 2],
    primary_downs: u32,
    primary_hits: u32,
    action_acks: u32,
    frame_submits: u32,
    frame_completions: u32,
    stall_bins: [u32; UI_HEALTH_STALL_BIN_COUNT],

    // Detector 1: DeadClick
    in_flight_click: Option<InFlightPrimaryClick>,
    pending_clicks: [Option<PendingClickAck>; 4],
    unmatched_clicks: [Option<UnmatchedClick>; 8],
    last_primary_up: Option<(u64, u64)>,

    // Detector 2: FocusRequestRejectedLoop
    focus_reject: FocusRejectState,

    // Detector 3: ClipboardOrDialogSilentFailure (async read failures/timeouts)
    clipboard_read_failures_ms: [Option<u64>; 4],

    // Detector 4: StuckZeroOrTinyViewport
    tiny_viewport: TinyViewportState,

    // Detector 5: MainThreadFrameStall
    stall_250_ms: [Option<u64>; 4],
    stall_500_ms: [Option<u64>; 4],

    // Detector 6: TouchOrPointerCancelStuck
    cancel_watch: Option<CancelWatch>,
}

const _: () = assert!(
    std::mem::size_of::<UiHealthMonitor>() <= 2048,
    "UiHealthMonitor must stay <= 2 KiB per editor"
);

impl UiHealthMonitor {
    /// Creates a fresh monitor for the given window/surface context and initial logical size.
    #[must_use]
    pub(crate) fn new(context: UiHealthContext, initial_size: [u32; 2]) -> Self {
        Self {
            context,
            token_salt: next_token_salt(),
            eligible_elapsed_ms: 0,
            last_eligible_sample_ms: None,
            attempt_occlusion_bits: 0,
            snapshot_occlusion_bits: 0,
            expected_size: initial_size,
            actual_size: initial_size,
            primary_downs: 0,
            primary_hits: 0,
            action_acks: 0,
            frame_submits: 0,
            frame_completions: 0,
            stall_bins: [0; UI_HEALTH_STALL_BIN_COUNT],
            in_flight_click: None,
            pending_clicks: [None; 4],
            unmatched_clicks: [None; 8],
            last_primary_up: None,
            focus_reject: FocusRejectState::default(),
            clipboard_read_failures_ms: [None; 4],
            tiny_viewport: TinyViewportState::default(),
            stall_250_ms: [None; 4],
            stall_500_ms: [None; 4],
            cancel_watch: None,
        }
    }

    /// Updates window role, surface route, and window ordinal (e.g. when adopted as a child window).
    pub(crate) fn set_identity(
        &mut self,
        window_role: UiWindowRole,
        route: UiSurfaceRoute,
        window_ordinal: u16,
    ) {
        self.context.window_role = window_role;
        self.context.route = route;
        self.context.window_ordinal = window_ordinal;
    }

    /// Clears all transient detector histories, pending windows, and per-epoch counters while
    /// preserving window/surface identity and token salt.
    pub(crate) fn reset_transient_state(&mut self) {
        self.eligible_elapsed_ms = 0;
        self.last_eligible_sample_ms = None;
        self.attempt_occlusion_bits = 0;
        self.snapshot_occlusion_bits = 0;
        self.primary_downs = 0;
        self.primary_hits = 0;
        self.action_acks = 0;
        self.frame_submits = 0;
        self.frame_completions = 0;
        self.stall_bins = [0; UI_HEALTH_STALL_BIN_COUNT];
        self.in_flight_click = None;
        self.pending_clicks = [None; 4];
        self.unmatched_clicks = [None; 8];
        self.last_primary_up = None;
        self.focus_reject = FocusRejectState::default();
        self.clipboard_read_failures_ms = [None; 4];
        self.tiny_viewport = TinyViewportState::default();
        self.stall_250_ms = [None; 4];
        self.stall_500_ms = [None; 4];
        self.cancel_watch = None;
    }

    /// Bumps the monotonic `surface_epoch` on surface attach/reattach or visibility remap and
    /// resets transient detector state so pre-transition history never leaks across epochs.
    pub(crate) fn bump_surface_epoch(&mut self) {
        self.context.surface_epoch = self.context.surface_epoch.wrapping_add(1).max(1);
        self.reset_transient_state();
    }

    /// Returns `true` when a pending dead-click or cancel-capture watch has reached its time
    /// threshold on an otherwise static view and requires a follow-up full UI build to satisfy
    /// the 2-build settlement gate.
    #[must_use]
    pub(crate) fn needs_followup_full_build(
        &self,
        now_ms: u64,
        native_buttons_clear: bool,
        has_pointer_capture: bool,
    ) -> bool {
        let click_needs_build = self.pending_clicks.iter().flatten().any(|p| {
            p.builds_seen < DEAD_CLICK_ACK_MIN_BUILDS
                && now_ms.saturating_sub(p.released_at_ms) >= DEAD_CLICK_ACK_MIN_MS
        });
        let cancel_needs_build = native_buttons_clear
            && has_pointer_capture
            && self.cancel_watch.is_some_and(|w| {
                w.builds_seen < CANCEL_STUCK_MIN_BUILDS
                    && now_ms.saturating_sub(w.armed_at_ms) >= CANCEL_STUCK_MIN_MS
            });
        click_needs_build || cancel_needs_build
    }

    /// Returns the remaining duration (ms) until the earliest pending `DeadClick` (`550 ms`),
    /// `TouchOrPointerCancelStuck` (`250 ms`), or armed `StuckZeroOrTinyViewport` (`1000 ms`)
    /// settle/sample deadline, or `None` when no watch is pending.
    ///
    /// Wired into `MorfEditor`'s wake scheduler so completely static editors wake automatically at
    /// the settle/sample deadline without polling while idle (0 Hz when `None`).
    #[must_use]
    pub(crate) fn next_wake_delay_ms(
        &self,
        now_ms: u64,
        native_buttons_clear: bool,
        has_pointer_capture: bool,
    ) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        for pending in self.pending_clicks.iter().flatten() {
            let deadline = pending.released_at_ms.saturating_add(DEAD_CLICK_ACK_MIN_MS);
            let rem = deadline.saturating_sub(now_ms);
            earliest = Some(earliest.map_or(rem, |e| e.min(rem)));
        }
        if native_buttons_clear
            && has_pointer_capture
            && let Some(watch) = self.cancel_watch
        {
            let deadline = watch.armed_at_ms.saturating_add(CANCEL_STUCK_MIN_MS);
            let rem = deadline.saturating_sub(now_ms);
            earliest = Some(earliest.map_or(rem, |e| e.min(rem)));
        }
        if self.tiny_viewport.snapshots > 0
            && let Some(last_ms) = self.tiny_viewport.last_sample_ms
        {
            let step_ms = if self.tiny_viewport.snapshots + 1 >= TINY_VIEWPORT_MIN_SNAPSHOTS {
                TINY_VIEWPORT_MIN_MS
                    .saturating_sub(self.tiny_viewport.elapsed_ms)
                    .clamp(1, TINY_VIEWPORT_POLL_INTERVAL_MS)
            } else {
                TINY_VIEWPORT_POLL_INTERVAL_MS
            };
            let deadline = last_ms.saturating_add(step_ms);
            let rem = deadline.saturating_sub(now_ms);
            earliest = Some(earliest.map_or(rem, |e| e.min(rem)));
        }
        earliest
    }

    /// Current window/surface identity context.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn context(&self) -> UiHealthContext {
        self.context
    }

    /// Returns this monitor's randomized per-instance token salt (internal lookup helper only).
    #[inline]
    #[must_use]
    pub(crate) const fn token_salt(&self) -> u64 {
        self.token_salt
    }

    /// Derives a monitor-local salted 64-bit token for a named [`morf::Id`] using `salt`.
    #[must_use]
    pub(crate) fn token_for_salt(salt: u64, id: morf::Id) -> Option<u64> {
        let s = id.as_str();
        if s.is_empty() {
            return None;
        }
        let mut h = 0xcbf2_9ce4_8422_2325u64 ^ salt;
        for &b in s.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Some(h.max(1))
    }

    /// Derives a monitor-local salted 64-bit token for a named [`morf::Id`] without storing strings.
    #[must_use]
    pub(crate) fn target_token(&self, id: morf::Id) -> Option<u64> {
        Self::token_for_salt(self.token_salt, id)
    }

    /// Records a submitted frame (GPU or CPU presentation attempt).
    pub(crate) fn record_frame_submit(&mut self) {
        self.frame_submits = self.frame_submits.saturating_add(1);
    }

    /// Records completed/shown presentation frames.
    pub(crate) fn record_frame_completions(&mut self, count: u32) {
        self.frame_completions = self.frame_completions.saturating_add(count);
    }

    /// Builds a privacy-minimized `ui_health_v1` event for a wall-clock attach/visibility timeout
    /// (fires even when detached, hidden, occluded, or stuck at `<= 2pt` where eligible time never
    /// advances).
    #[must_use]
    pub(crate) fn build_attach_visibility_timeout_record(
        &mut self,
        blocker: &'static str,
        actual_size: [u32; 2],
        occlusion_bits: u32,
    ) -> UiHealthRecord {
        self.actual_size = actual_size;
        self.snapshot_occlusion_bits = occlusion_bits;
        let detector = match blocker {
            "tiny_viewport" => UiHealthDetector::StuckZeroOrTinyViewport,
            "initial_tick_error" | "open_error" => UiHealthDetector::PipelineOrReplayFailure,
            _ => UiHealthDetector::SilentBlankOrMonochromeFrame,
        };
        self.build_record(
            detector,
            STAGE_ATTACH_TIMEOUT,
            blocker,
            EVIDENCE_ATTACH_VISIBILITY_TIMEOUT,
        )
    }

    /// Builds a privacy-minimized `ui_health_v1` event when the initial `tick(0.0)` fails on open.
    #[must_use]
    pub(crate) fn build_initial_tick_error_record(&self) -> UiHealthRecord {
        self.build_record(
            UiHealthDetector::PipelineOrReplayFailure,
            STAGE_OPEN,
            REASON_INITIAL_TICK_ERROR,
            EVIDENCE_INITIAL_TICK_ERROR,
        )
    }

    fn build_record(
        &self,
        detector: UiHealthDetector,
        stage: &'static str,
        reason: &'static str,
        evidence_class: &'static str,
    ) -> UiHealthRecord {
        let mut rec = UiHealthRecord::new(detector);
        rec.stage = stage.to_owned();
        rec.reason = reason.to_owned();
        rec.evidence_class = evidence_class.to_owned();
        rec.window_role = self.context.window_role;
        rec.route = self.context.route;
        rec.window_ordinal = self.context.window_ordinal;
        rec.surface_epoch = self.context.surface_epoch;
        rec.eligible_elapsed_ms = self.eligible_elapsed_ms;
        rec.attempt_occlusion_bits = self.attempt_occlusion_bits;
        rec.snapshot_occlusion_bits = self.snapshot_occlusion_bits;
        rec.expected_size = self.expected_size;
        rec.actual_size = self.actual_size;
        rec.primary_downs = self.primary_downs;
        rec.primary_hits = self.primary_hits;
        rec.action_acks = self.action_acks;
        rec.frame_submits = self.frame_submits;
        rec.frame_completions = self.frame_completions;
        rec.stall_bins = self.stall_bins;
        rec
    }

    // -------------------------------------------------------------------------
    // Detector 1: DeadClick
    // -------------------------------------------------------------------------

    /// Observes a primary pointer press at logical `pos`.
    pub(crate) fn on_primary_down(
        &mut self,
        pos: [f32; 2],
        hit: Option<morf::PrimaryHitProbe>,
        has_pointer_capture: bool,
        background_animating: bool,
        snapshot: ActionSnapshot,
        occlusion_bits: u32,
    ) {
        self.primary_downs = self.primary_downs.saturating_add(1);
        self.attempt_occlusion_bits = occlusion_bits;
        self.cancel_watch = None;
        self.in_flight_click = None;

        if has_pointer_capture {
            return;
        }
        let Some(probe) = hit else {
            return;
        };
        if probe.disabled || !probe.interactive || probe.already_selected {
            return;
        }
        let Some(target_token) = self.target_token(probe.id) else {
            return;
        };
        self.primary_hits = self.primary_hits.saturating_add(1);
        self.in_flight_click = Some(InFlightPrimaryClick {
            target_token,
            baseline_target_visual_hash: probe.visual_hash,
            down_pos: pos,
            max_excursion_sq: 0.0,
            baseline: snapshot,
            background_animating,
            acked_during_press: false,
        });
    }

    /// Observes a non-primary pointer press, invalidating any in-flight primary click candidate
    /// and disarming any cancel-capture watch (native buttons are no longer clear).
    pub(crate) fn on_non_primary_down(&mut self) {
        self.in_flight_click = None;
        self.cancel_watch = None;
    }

    /// Updates pointer excursion for any in-flight primary click candidate.
    pub(crate) fn on_pointer_move(&mut self, pos: [f32; 2]) {
        let Some(click) = &mut self.in_flight_click else {
            return;
        };
        let dx = pos[0] - click.down_pos[0];
        let dy = pos[1] - click.down_pos[1];
        let dist_sq = dx * dx + dy * dy;
        if !dist_sq.is_finite() || dist_sq > DEAD_CLICK_MAX_EXCURSION_SQ {
            self.in_flight_click = None;
        } else if dist_sq > click.max_excursion_sq {
            click.max_excursion_sq = dist_sq;
        }
    }

    /// Observes a primary pointer release at logical `pos`.
    pub(crate) fn on_primary_up(
        &mut self,
        now_ms: u64,
        pos: [f32; 2],
        hit: Option<morf::PrimaryHitProbe>,
        snapshot: ActionSnapshot,
    ) {
        let Some(click) = self.in_flight_click.take() else {
            return;
        };
        let dx = pos[0] - click.down_pos[0];
        let dy = pos[1] - click.down_pos[1];
        let dist_sq = dx * dx + dy * dy;
        let max_sq = click.max_excursion_sq.max(dist_sq);
        if !dist_sq.is_finite() || max_sq > DEAD_CLICK_MAX_EXCURSION_SQ {
            return;
        }
        let Some(probe) = hit else {
            return;
        };
        if probe.disabled || !probe.interactive || probe.already_selected {
            return;
        }
        if self.target_token(probe.id) != Some(click.target_token) {
            return;
        }
        let prev_up_on_target = self
            .last_primary_up
            .filter(|(tok, _)| *tok == click.target_token)
            .map(|(_, ts)| ts);
        self.last_primary_up = Some((click.target_token, now_ms));
        let wall_clock_rapid = prev_up_on_target
            .is_some_and(|prev| now_ms.saturating_sub(prev) <= DEAD_CLICK_MULTI_CLICK_WINDOW_MS);
        let wall_clock_spaced_single = prev_up_on_target
            .is_some_and(|prev| now_ms.saturating_sub(prev) > DEAD_CLICK_MULTI_CLICK_WINDOW_MS);
        if wall_clock_rapid {
            // A rapid double/multi-click sequence cancels any still-pending earlier click on the
            // same target so the first half of a double-click never settles as a dead click.
            for slot in &mut self.pending_clicks {
                if slot.is_some_and(|p| p.target_token == click.target_token) {
                    *slot = None;
                }
            }
        }
        if click.acked_during_press || click.baseline.non_scene_changed(snapshot) {
            self.action_acks = self.action_acks.saturating_add(1);
            return;
        }
        let pending = PendingClickAck {
            target_token: click.target_token,
            baseline_target_visual_hash: click.baseline_target_visual_hash,
            released_at_ms: now_ms,
            builds_seen: 0,
            background_animating: click.background_animating,
            wall_clock_rapid,
            wall_clock_spaced_single,
            baseline: click.baseline,
        };
        if let Some(slot) = self.pending_clicks.iter_mut().find(|s| s.is_none()) {
            *slot = Some(pending);
        } else {
            let oldest_idx = self
                .pending_clicks
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.map_or(u64::MAX, |p| p.released_at_ms))
                .map_or(0, |(idx, _)| idx);
            self.pending_clicks[oldest_idx] = Some(pending);
        }
    }

    /// Invalidates in-flight click candidates on pointer cancel, focus loss, resize, or teardown.
    pub(crate) fn on_tree_or_focus_invalidation(&mut self, clear_pending: bool) {
        self.in_flight_click = None;
        if clear_pending {
            self.pending_clicks = [None; 4];
        }
    }

    /// Evaluates pending click acknowledgments after a processed frame step.
    ///
    /// Only genuine full UI builds (`signals.full_build == true`) advance the 2-build settlement
    /// counter. Multi-click sequences are excluded cleanly, and target-scoped visual/state
    /// changes (`target_visual_hash_for_token`) are checked strictly on the clicked widget/subtree
    /// so unrelated animated controls elsewhere in the tree never mask a dead button.
    #[must_use]
    pub(crate) fn on_frame_processed(
        &mut self,
        now_ms: u64,
        snapshot: ActionSnapshot,
        signals: FrameSignals,
        mut target_visual_hash_for_token: impl FnMut(u64) -> Option<u64>,
    ) -> Option<UiHealthRecord> {
        if let Some(click) = &mut self.in_flight_click {
            let target_acked = target_visual_hash_for_token(click.target_token)
                != Some(click.baseline_target_visual_hash);
            let non_bg_view_ack = !click.background_animating && signals.view_changed;
            if target_acked
                || signals.any_explicit_action_ack()
                || non_bg_view_ack
                || click.baseline.non_scene_changed(snapshot)
            {
                click.acked_during_press = true;
            }
        }

        let mut emitted = None;
        for idx in 0..self.pending_clicks.len() {
            let Some(mut pending) = self.pending_clicks[idx] else {
                continue;
            };
            if signals.full_build {
                pending.builds_seen = pending.builds_seen.saturating_add(1);
            }
            let target_acked = target_visual_hash_for_token(pending.target_token)
                != Some(pending.baseline_target_visual_hash);
            let scene_acked = if pending.background_animating {
                target_acked
            } else {
                target_acked
                    || signals.view_changed
                    || match (pending.baseline.scene_hash, snapshot.scene_hash) {
                        (Some(base), Some(cur)) => base != cur,
                        (None, Some(_)) => signals.scene_diff_non_empty,
                        _ => signals.scene_diff_non_empty,
                    }
            };
            if signals.any_explicit_action_ack()
                || pending.baseline.non_scene_changed(snapshot)
                || scene_acked
            {
                self.pending_clicks[idx] = None;
                self.action_acks = self.action_acks.saturating_add(1);
                continue;
            }
            // Exclude genuine double/multi-click sequences from DeadClick adjudication while
            // staying immune to frozen idle `ui.clock_s()` when wall-clock spacing exceeds 500 ms.
            if pending.wall_clock_rapid
                || (signals.multi_click && !pending.wall_clock_spaced_single)
            {
                self.pending_clicks[idx] = None;
                continue;
            }
            if pending.builds_seen >= DEAD_CLICK_ACK_MIN_BUILDS
                && now_ms.saturating_sub(pending.released_at_ms) >= DEAD_CLICK_ACK_MIN_MS
            {
                self.pending_clicks[idx] = None;
                if let Some(rec) =
                    self.record_unmatched_click(pending.target_token, pending.released_at_ms)
                {
                    emitted = Some(rec);
                }
            } else {
                self.pending_clicks[idx] = Some(pending);
            }
        }
        emitted
    }

    /// Settles pending clicks on idle ticks ONLY after `>= 2` genuine full UI builds have already
    /// run (`builds_seen >= DEAD_CLICK_ACK_MIN_BUILDS`) and `>= 550 ms` have elapsed since release.
    #[must_use]
    pub(crate) fn on_idle_tick(
        &mut self,
        now_ms: u64,
        snapshot: ActionSnapshot,
        mut target_visual_hash_for_token: impl FnMut(u64) -> Option<u64>,
    ) -> Option<UiHealthRecord> {
        let mut emitted = None;
        for idx in 0..self.pending_clicks.len() {
            let Some(pending) = self.pending_clicks[idx] else {
                continue;
            };
            let target_acked = target_visual_hash_for_token(pending.target_token)
                != Some(pending.baseline_target_visual_hash);
            let scene_acked = if pending.background_animating {
                target_acked
            } else {
                target_acked
                    || matches!(
                        (pending.baseline.scene_hash, snapshot.scene_hash),
                        (Some(base), Some(cur)) if base != cur
                    )
            };
            if pending.baseline.non_scene_changed(snapshot) || scene_acked {
                self.pending_clicks[idx] = None;
                self.action_acks = self.action_acks.saturating_add(1);
                continue;
            }
            if pending.builds_seen >= DEAD_CLICK_ACK_MIN_BUILDS
                && now_ms.saturating_sub(pending.released_at_ms) >= DEAD_CLICK_ACK_MIN_MS
            {
                self.pending_clicks[idx] = None;
                if let Some(rec) =
                    self.record_unmatched_click(pending.target_token, pending.released_at_ms)
                {
                    emitted = Some(rec);
                }
            }
        }
        emitted
    }

    fn record_unmatched_click(&mut self, target_token: u64, at_ms: u64) -> Option<UiHealthRecord> {
        let mut free_idx = None;
        let mut oldest_idx = 0usize;
        let mut oldest_ts = u64::MAX;
        for (idx, slot) in self.unmatched_clicks.iter_mut().enumerate() {
            if let Some(entry) = *slot {
                if at_ms.saturating_sub(entry.at_ms) > DEAD_CLICK_BURST_WINDOW_MS {
                    *slot = None;
                    if free_idx.is_none() {
                        free_idx = Some(idx);
                    }
                } else if entry.at_ms < oldest_ts {
                    oldest_ts = entry.at_ms;
                    oldest_idx = idx;
                }
            } else if free_idx.is_none() {
                free_idx = Some(idx);
            }
        }
        let write_idx = free_idx.unwrap_or(oldest_idx);
        self.unmatched_clicks[write_idx] = Some(UnmatchedClick {
            target_token,
            at_ms,
        });
        let same_target_count = self
            .unmatched_clicks
            .iter()
            .flatten()
            .filter(|e| {
                e.target_token == target_token
                    && at_ms.saturating_sub(e.at_ms) <= DEAD_CLICK_BURST_WINDOW_MS
            })
            .count();
        if same_target_count >= DEAD_CLICK_BURST_COUNT {
            for slot in &mut self.unmatched_clicks {
                if slot.is_some_and(|e| e.target_token == target_token) {
                    *slot = None;
                }
            }
            Some(self.build_record(
                UiHealthDetector::DeadClick,
                STAGE_DEAD_CLICK,
                REASON_UNMATCHED_PRIMARY_CLICK,
                EVIDENCE_INPUT_ACTION_GAP,
            ))
        } else {
            None
        }
    }

    // -------------------------------------------------------------------------
    // Detector 2: FocusRequestRejectedLoop
    // -------------------------------------------------------------------------

    /// Observes the result of `NativeWindow::request_focus(true)`.
    #[must_use]
    pub(crate) fn on_focus_request_result(
        &mut self,
        now_ms: u64,
        logical_focus: Option<morf::Id>,
        focus_is_text: bool,
        user_intent: bool,
        granted: bool,
    ) -> Option<UiHealthRecord> {
        if granted {
            self.focus_reject = FocusRejectState::default();
            return None;
        }
        let Some(token) = focus_is_text
            .then_some(logical_focus)
            .flatten()
            .and_then(|id| self.target_token(id))
        else {
            self.focus_reject = FocusRejectState::default();
            return None;
        };
        if !user_intent {
            return None;
        }
        if self.focus_reject.logical_focus_token != Some(token) {
            self.focus_reject = FocusRejectState {
                logical_focus_token: Some(token),
                reject_times_ms: [Some(now_ms), None, None, None],
                accepted_edit_in_focus: false,
            };
            return None;
        }
        if self.focus_reject.accepted_edit_in_focus {
            return None;
        }
        let count = push_rolling_timestamp(
            &mut self.focus_reject.reject_times_ms,
            now_ms,
            FOCUS_REJECT_WINDOW_MS,
        );
        if count >= FOCUS_REJECT_THRESHOLD {
            self.focus_reject.reject_times_ms = [None; 4];
            Some(self.build_record(
                UiHealthDetector::FocusRequestRejectedLoop,
                STAGE_FOCUS,
                REASON_FOCUS_REQUEST_REJECTED,
                EVIDENCE_NATIVE_RESPONDER_GAP,
            ))
        } else {
            None
        }
    }

    /// Synchronizes logical focus changes so switching or blurring clears pending focus rejection loops.
    pub(crate) fn on_logical_focus_changed(
        &mut self,
        logical_focus: Option<morf::Id>,
        focus_is_text: bool,
    ) {
        let token = focus_is_text
            .then_some(logical_focus)
            .flatten()
            .and_then(|id| self.target_token(id));
        if token != self.focus_reject.logical_focus_token {
            self.focus_reject = FocusRejectState::default();
        }
    }

    /// Clears focus rejection loop tracking on OS focus gain or deactivation.
    pub(crate) fn on_focus_state_reset(&mut self) {
        self.focus_reject = FocusRejectState::default();
    }

    /// Marks that text input was accepted in the currently focused text field (negative control).
    pub(crate) fn on_text_edit_accepted(&mut self) {
        self.focus_reject.accepted_edit_in_focus = true;
        self.focus_reject.reject_times_ms = [None; 4];
    }

    // -------------------------------------------------------------------------
    // Detector 3: ClipboardOrDialogSilentFailure
    // -------------------------------------------------------------------------

    /// Observes the immediate boolean outcome of `NativeWindow::clipboard_set(...)`.
    #[must_use]
    pub(crate) fn on_clipboard_write_result(&self, written: bool) -> Option<UiHealthRecord> {
        if written {
            return None;
        }
        Some(self.build_record(
            UiHealthDetector::ClipboardOrDialogSilentFailure,
            STAGE_CLIPBOARD,
            REASON_CLIPBOARD_WRITE_FAILED,
            EVIDENCE_OS_CLIPBOARD_RESULT,
        ))
    }

    /// Observes a non-empty-error async clipboard read failure or timeout (never empty clipboard
    /// or superseded focus).
    #[must_use]
    pub(crate) fn on_clipboard_read_error(&mut self, now_ms: u64) -> Option<UiHealthRecord> {
        let count = push_rolling_timestamp(
            &mut self.clipboard_read_failures_ms,
            now_ms,
            CLIPBOARD_READ_FAIL_WINDOW_MS,
        );
        if count >= CLIPBOARD_READ_FAIL_THRESHOLD {
            self.clipboard_read_failures_ms = [None; 4];
            Some(self.build_record(
                UiHealthDetector::ClipboardOrDialogSilentFailure,
                STAGE_CLIPBOARD,
                REASON_CLIPBOARD_READ_FAILED,
                EVIDENCE_OS_CLIPBOARD_RESULT,
            ))
        } else {
            None
        }
    }

    /// Observes a native file-dialog execution failure (never user cancellation), emitting a
    /// strictly sanitized, path-free [`UiHealthRecord`] under
    /// [`UiHealthDetector::ClipboardOrDialogSilentFailure`].
    #[must_use]
    pub(crate) fn record_dialog_failure(&self) -> UiHealthRecord {
        self.build_record(
            UiHealthDetector::ClipboardOrDialogSilentFailure,
            STAGE_DIALOG,
            REASON_DIALOG_FAILED,
            EVIDENCE_OS_DIALOG_RESULT,
        )
    }

    // -------------------------------------------------------------------------
    // Detector 4: StuckZeroOrTinyViewport
    // -------------------------------------------------------------------------

    /// Samples current window visibility and logical viewport geometry.
    #[must_use]
    pub(crate) fn on_viewport_sample(
        &mut self,
        now_ms: u64,
        sample: ViewportSample,
    ) -> Option<UiHealthRecord> {
        self.expected_size = sample.expected_size;
        self.actual_size = sample.actual_size;
        self.snapshot_occlusion_bits = sample.occlusion_bits;

        let eligible = sample.visible && !sample.minimized_or_occluded && !sample.closing;
        if eligible {
            if let Some(prev) = self.last_eligible_sample_ms.replace(now_ms) {
                self.eligible_elapsed_ms = self
                    .eligible_elapsed_ms
                    .saturating_add(now_ms.saturating_sub(prev));
            }
        } else {
            self.last_eligible_sample_ms = None;
        }

        let watch_eligible = eligible && !sample.resizing;
        let expected_valid = sample.expected_size[0] >= EXPECTED_VIEWPORT_MIN_PT
            && sample.expected_size[1] >= EXPECTED_VIEWPORT_MIN_PT;
        let is_tiny = sample.actual_size[0] <= TINY_VIEWPORT_MAX_PT
            || sample.actual_size[1] <= TINY_VIEWPORT_MAX_PT;

        if !watch_eligible || !expected_valid || !is_tiny {
            self.tiny_viewport = TinyViewportState::default();
            return None;
        }

        self.tiny_viewport.snapshots = self.tiny_viewport.snapshots.saturating_add(1);
        if let Some(prev) = self.tiny_viewport.last_sample_ms.replace(now_ms) {
            self.tiny_viewport.elapsed_ms = self
                .tiny_viewport
                .elapsed_ms
                .saturating_add(now_ms.saturating_sub(prev));
        }

        if self.tiny_viewport.snapshots >= TINY_VIEWPORT_MIN_SNAPSHOTS
            && self.tiny_viewport.elapsed_ms >= TINY_VIEWPORT_MIN_MS
        {
            self.tiny_viewport = TinyViewportState::default();
            Some(self.build_record(
                UiHealthDetector::StuckZeroOrTinyViewport,
                STAGE_VIEWPORT,
                REASON_TINY_VIEWPORT,
                EVIDENCE_GEOMETRY_SNAPSHOT,
            ))
        } else {
            None
        }
    }

    // -------------------------------------------------------------------------
    // Detector 5: MainThreadFrameStall
    // -------------------------------------------------------------------------

    /// Records frame wall-clock timing during active interaction ticks (excluding idle ticks,
    /// modal waits, and OS polling pauses).
    #[must_use]
    pub(crate) fn on_active_frame_timing(
        &mut self,
        now_ms: u64,
        frame_ms: u64,
        active_interaction: bool,
        modal_or_os_pause: bool,
    ) -> Option<UiHealthRecord> {
        if !active_interaction || modal_or_os_pause {
            return None;
        }
        let bin = stall_bin_index(frame_ms);
        self.stall_bins[bin] = self.stall_bins[bin].saturating_add(1);

        let mut triggered = frame_ms >= STALL_2000_MS;
        if frame_ms >= STALL_500_MS {
            let count_500 =
                push_rolling_timestamp(&mut self.stall_500_ms, now_ms, STALL_500_WINDOW_MS);
            if count_500 >= STALL_500_COUNT {
                triggered = true;
            }
        }
        if frame_ms >= STALL_250_MS {
            let count_250 =
                push_rolling_timestamp(&mut self.stall_250_ms, now_ms, STALL_250_WINDOW_MS);
            if count_250 >= STALL_250_COUNT {
                triggered = true;
            }
        }

        if triggered {
            self.stall_250_ms = [None; 4];
            self.stall_500_ms = [None; 4];
            Some(self.build_record(
                UiHealthDetector::MainThreadFrameStall,
                STAGE_FRAME_STALL,
                REASON_FRAME_BUDGET_EXCEEDED,
                EVIDENCE_FRAME_TIMING_HISTOGRAM,
            ))
        } else {
            None
        }
    }

    // -------------------------------------------------------------------------
    // Detector 6: TouchOrPointerCancelStuck
    // -------------------------------------------------------------------------

    /// Arms the cancel-capture watch after an authoritative `PointerCancel` or buttons-clear release.
    pub(crate) fn on_cancel_or_buttons_clear(&mut self, now_ms: u64) {
        self.in_flight_click = None;
        if self.cancel_watch.is_none() {
            self.cancel_watch = Some(CancelWatch {
                armed_at_ms: now_ms,
                drains_seen: 0,
                builds_seen: 0,
            });
        }
    }

    /// Advances the cancel-capture watch after a tick's drain/build step.
    #[must_use]
    pub(crate) fn on_cancel_watch_step(
        &mut self,
        now_ms: u64,
        drained: bool,
        built: bool,
        native_buttons_clear: bool,
        has_pointer_capture: bool,
    ) -> Option<UiHealthRecord> {
        if !native_buttons_clear || !has_pointer_capture {
            self.cancel_watch = None;
            return None;
        }
        let watch = self.cancel_watch.as_mut()?;
        if drained {
            watch.drains_seen = watch.drains_seen.saturating_add(1);
        }
        if built {
            watch.builds_seen = watch.builds_seen.saturating_add(1);
        }
        if watch.drains_seen >= CANCEL_STUCK_MIN_DRAINS
            && watch.builds_seen >= CANCEL_STUCK_MIN_BUILDS
            && now_ms.saturating_sub(watch.armed_at_ms) >= CANCEL_STUCK_MIN_MS
        {
            self.cancel_watch = None;
            Some(self.build_record(
                UiHealthDetector::TouchOrPointerCancelStuck,
                STAGE_CANCEL_STUCK,
                REASON_CAPTURE_SURVIVED_CANCEL,
                EVIDENCE_POINTER_LIFECYCLE,
            ))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moose_core::diagnostics::{sanitize_ui_health_stage, sanitize_ui_health_token};

    fn test_monitor() -> UiHealthMonitor {
        UiHealthMonitor::new(
            UiHealthContext {
                window_role: UiWindowRole::Main,
                route: UiSurfaceRoute::Embedded,
                window_ordinal: 0,
                surface_epoch: 2,
            },
            [800, 500],
        )
    }

    fn interactive_probe(name: &str) -> Option<morf::PrimaryHitProbe> {
        Some(morf::PrimaryHitProbe {
            id: morf::Id::of(name),
            interactive: true,
            disabled: false,
            already_selected: false,
            visual_hash: 0x100,
        })
    }

    fn disabled_probe(name: &str) -> Option<morf::PrimaryHitProbe> {
        Some(morf::PrimaryHitProbe {
            id: morf::Id::of(name),
            interactive: false,
            disabled: true,
            already_selected: false,
            visual_hash: 0x200,
        })
    }

    fn already_selected_probe(name: &str) -> Option<morf::PrimaryHitProbe> {
        Some(morf::PrimaryHitProbe {
            id: morf::Id::of(name),
            interactive: true,
            disabled: false,
            already_selected: true,
            visual_hash: 0x300,
        })
    }

    fn full_build_signals() -> FrameSignals {
        FrameSignals {
            full_build: true,
            ..FrameSignals::default()
        }
    }

    fn base_snap() -> ActionSnapshot {
        ActionSnapshot {
            logical_focus_token: None,
            overlay_count: 0,
            scene_hash: Some(0x1111_2222),
            scroll_gen: 0,
            editor_action_epoch: 0,
        }
    }

    fn same_target_hash(probe: Option<morf::PrimaryHitProbe>) -> impl FnMut(u64) -> Option<u64> {
        let h = probe.map(|p| p.visual_hash);
        move |_| h
    }

    fn assert_wire_hygiene(rec: &UiHealthRecord, forbidden_widget_ids: &[&str]) {
        assert_eq!(sanitize_ui_health_stage(&rec.stage), rec.stage);
        assert_eq!(sanitize_ui_health_token(&rec.reason), rec.reason);
        assert_eq!(
            sanitize_ui_health_token(&rec.evidence_class),
            rec.evidence_class
        );
        for id in forbidden_widget_ids {
            assert!(!rec.stage.contains(id));
            assert!(!rec.reason.contains(id));
            assert!(!rec.evidence_class.contains(id));
        }
    }

    #[test]
    fn monitor_footprint_randomized_salt_and_explicit_window_role_mapping() {
        assert!(std::mem::size_of::<UiHealthMonitor>() <= 2048);

        // W1.1: per-monitor randomized 64-bit salt produces distinct nonzero target tokens.
        let m1 = test_monitor();
        let m2 = test_monitor();
        assert_ne!(m1.token_salt, 0);
        assert_ne!(m2.token_salt, 0);
        assert_ne!(m1.token_salt, m2.token_salt);
        let t1 = m1
            .target_token(morf::Id::of("same_control"))
            .expect("token 1");
        let t2 = m2
            .target_token(morf::Id::of("same_control"))
            .expect("token 2");
        assert_ne!(t1, t2);

        // S1.2: explicit FloatingWindowRole mapping (no title-string sniffing).
        assert_eq!(
            map_floating_window_role(morf_os::FloatingWindowRole::Settings),
            UiWindowRole::Settings
        );
        assert_eq!(
            map_floating_window_role(morf_os::FloatingWindowRole::About),
            UiWindowRole::About
        );
        assert_eq!(
            map_floating_window_role(morf_os::FloatingWindowRole::Diagnostics),
            UiWindowRole::Diagnostics
        );
        assert_eq!(
            map_floating_window_role(morf_os::FloatingWindowRole::License),
            UiWindowRole::License
        );
        assert_eq!(
            map_floating_window_role(morf_os::FloatingWindowRole::Inspector),
            UiWindowRole::Popup
        );
        assert_eq!(
            map_floating_window_role(morf_os::FloatingWindowRole::Popup),
            UiWindowRole::Popup
        );
    }

    #[test]
    fn surface_epoch_and_transient_reset_clear_all_detector_histories() {
        let mut mon = test_monitor();
        let snap = base_snap();
        let probe = interactive_probe("btn_reset");
        let field = Some(morf::Id::of("txt_reset"));

        // Accumulate 2 dead clicks (1 short of threshold).
        for i in 0..2u64 {
            let t = i * 1_000;
            mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
            mon.on_primary_up(t, [40.0, 20.0], probe, snap);
            assert!(
                mon.on_frame_processed(t + 16, snap, full_build_signals(), same_target_hash(probe))
                    .is_none()
            );
            assert!(
                mon.on_frame_processed(
                    t + 560,
                    snap,
                    full_build_signals(),
                    same_target_hash(probe)
                )
                .is_none()
            );
        }
        // Accumulate 1 focus rejection (1 short of threshold).
        assert!(
            mon.on_focus_request_result(2_500, field, true, true, false)
                .is_none()
        );
        // Accumulate 1 clipboard read failure (1 short of threshold).
        assert!(mon.on_clipboard_read_error(2_600).is_none());
        // Accumulate 2 tiny viewport samples (1 short of threshold).
        let tiny = ViewportSample {
            expected_size: [800, 500],
            actual_size: [2, 2],
            attached_window: true,
            visible: true,
            minimized_or_occluded: false,
            resizing: false,
            closing: false,
            occlusion_bits: 0x2,
        };
        assert!(mon.on_viewport_sample(3_000, tiny).is_none());
        assert!(mon.on_viewport_sample(5_000, tiny).is_none());
        // Accumulate 2 stall_250 frames (1 short of threshold).
        assert!(
            mon.on_active_frame_timing(6_000, 300, true, false)
                .is_none()
        );
        assert!(
            mon.on_active_frame_timing(6_500, 300, true, false)
                .is_none()
        );
        // Arm cancel watch with 1 drain + 1 build.
        mon.on_cancel_or_buttons_clear(7_000);
        assert!(
            mon.on_cancel_watch_step(7_100, true, true, true, true)
                .is_none()
        );

        // Bump surface epoch -> must wipe ALL transient detector histories cleanly!
        let prev_epoch = mon.context().surface_epoch;
        mon.bump_surface_epoch();
        assert_eq!(mon.context().surface_epoch, prev_epoch + 1);

        // One more of each detector must NOT fire because pre-epoch history was reset.
        mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
        mon.on_primary_up(8_000, [40.0, 20.0], probe, snap);
        assert!(
            mon.on_frame_processed(8_016, snap, full_build_signals(), same_target_hash(probe))
                .is_none()
        );
        assert!(
            mon.on_frame_processed(8_600, snap, full_build_signals(), same_target_hash(probe))
                .is_none()
        );
        assert!(
            mon.on_focus_request_result(8_400, field, true, true, false)
                .is_none()
        );
        assert!(mon.on_clipboard_read_error(8_500).is_none());
        assert!(mon.on_viewport_sample(9_000, tiny).is_none());
        assert!(
            mon.on_active_frame_timing(9_100, 300, true, false)
                .is_none()
        );
        assert!(
            mon.on_cancel_watch_step(9_500, true, true, true, true)
                .is_none()
        );
    }

    // -------------------------------------------------------------------------
    // Detector 1: DeadClick
    // -------------------------------------------------------------------------

    #[test]
    fn dead_click_emits_after_three_unmatched_clean_clicks_on_same_target() {
        let mut mon = test_monitor();
        let snap = base_snap();
        let probe = interactive_probe("secret_widget_btn_42");
        let mut emitted = None;

        for i in 0..3u64 {
            let t = i * 1_000;
            mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
            mon.on_pointer_move([42.0, 21.0]); // <= 4.0 logical px excursion
            mon.on_primary_up(t, [42.0, 21.0], probe, snap);
            // Wake deadline must point strictly to the 550 ms settle horizon.
            assert_eq!(
                mon.next_wake_delay_ms(t + 100, true, false),
                Some(DEAD_CLICK_ACK_MIN_MS - 100)
            );
            // 1st full build -> must not settle yet even if idle at +560ms (requires 2 full builds!).
            assert!(
                mon.on_frame_processed(t + 16, snap, full_build_signals(), same_target_hash(probe))
                    .is_none()
            );
            assert!(
                mon.on_idle_tick(t + 560, snap, same_target_hash(probe))
                    .is_none(),
                "1 build + idle must NOT settle without a 2nd full build"
            );
            assert!(
                mon.needs_followup_full_build(t + 560, true, false),
                "pending click at >= 550ms with 1 build must request 1 follow-up full build"
            );
            // Non-full (geometry-only) frame must NOT satisfy the 2nd full build requirement.
            assert!(
                mon.on_frame_processed(
                    t + 565,
                    snap,
                    FrameSignals::default(),
                    same_target_hash(probe)
                )
                .is_none()
            );
            // 2nd genuine full build at >= 550ms settles cleanly.
            let res = mon.on_frame_processed(
                t + 570,
                snap,
                full_build_signals(),
                same_target_hash(probe),
            );
            if i < 2 {
                assert!(res.is_none(), "must not emit before 3rd unmatched click");
            } else {
                emitted = res;
            }
            assert_eq!(
                mon.next_wake_delay_ms(t + 570, true, false),
                None,
                "settled click must clear wake deadline back to 0 Hz sleep"
            );
        }

        let rec = emitted.expect("3rd unmatched clean click within 8s must emit DeadClick");
        assert_eq!(rec.detector, UiHealthDetector::DeadClick);
        assert_eq!(rec.stage, "ui.health.dead_click");
        assert_eq!(rec.reason, "unmatched_primary_click");
        assert_eq!(rec.evidence_class, "input_action_gap");
        assert_eq!(rec.window_role, UiWindowRole::Main);
        assert_eq!(rec.route, UiSurfaceRoute::Embedded);
        assert_eq!(rec.surface_epoch, 2);
        assert_eq!(rec.primary_downs, 3);
        assert_eq!(rec.primary_hits, 3);
        assert_eq!(rec.action_acks, 0);
        assert_wire_hygiene(&rec, &["secret_widget_btn_42"]);
    }

    #[test]
    fn dead_click_background_animation_does_not_mask_broken_button() {
        let mut mon = test_monitor();
        let probe = interactive_probe("dead_next_to_meter");
        let mut emitted = None;
        for i in 0..3u64 {
            let t = i * 1_000;
            let mut base = base_snap();
            base.scene_hash = Some(100 + i * 10);
            let mut next = base;
            // Unrelated background animated control mutates global scene_hash + view_changed every
            // frame, while the clicked target's own visual_hash stays identical.
            next.scene_hash = Some(101 + i * 10);
            mon.on_primary_down([40.0, 20.0], probe, false, true, base, 0x2);
            mon.on_primary_up(t, [40.0, 20.0], probe, base);
            assert!(
                mon.on_frame_processed(
                    t + 16,
                    next,
                    FrameSignals {
                        full_build: true,
                        view_changed: true,
                        scene_diff_non_empty: true,
                        ..FrameSignals::default()
                    },
                    same_target_hash(probe),
                )
                .is_none()
            );
            next.scene_hash = Some(102 + i * 10);
            let res = mon.on_frame_processed(
                t + 560,
                next,
                FrameSignals {
                    full_build: true,
                    view_changed: true,
                    scene_diff_non_empty: true,
                    ..FrameSignals::default()
                },
                same_target_hash(probe),
            );
            if i == 2 {
                emitted = res;
            } else {
                assert!(res.is_none());
            }
        }
        assert_eq!(
            emitted
                .expect("background meter scene churn must NOT mask DeadClick")
                .detector,
            UiHealthDetector::DeadClick
        );
    }

    #[test]
    fn dead_click_negative_controls_emit_zero_reports() {
        let snap = base_snap();
        let probe = interactive_probe("control_neg");

        // 1. Drags (> 4.0 logical px) including out-and-back drags.
        let mut mon = test_monitor();
        for i in 0..5u64 {
            let t = i * 1_000;
            mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
            mon.on_pointer_move([45.0, 20.0]); // 5.0 px > 4.0 px
            mon.on_primary_up(t, [40.0, 20.0], probe, snap);
            assert!(
                mon.on_frame_processed(t + 16, snap, full_build_signals(), same_target_hash(probe))
                    .is_none()
            );
            assert!(
                mon.on_frame_processed(
                    t + 600,
                    snap,
                    full_build_signals(),
                    same_target_hash(probe)
                )
                .is_none()
            );
        }

        // 2. Disabled controls.
        let mut mon = test_monitor();
        let disabled = disabled_probe("disabled_btn");
        for i in 0..5u64 {
            let t = i * 1_000;
            mon.on_primary_down([40.0, 20.0], disabled, false, false, snap, 0x2);
            mon.on_primary_up(t, [40.0, 20.0], disabled, snap);
            assert!(
                mon.on_frame_processed(
                    t + 16,
                    snap,
                    full_build_signals(),
                    same_target_hash(disabled)
                )
                .is_none()
            );
            assert!(
                mon.on_frame_processed(
                    t + 600,
                    snap,
                    full_build_signals(),
                    same_target_hash(disabled)
                )
                .is_none()
            );
        }
        assert_eq!(mon.primary_hits, 0);

        // 3. Already-selected tab / radio idempotent no-op.
        let mut mon = test_monitor();
        let selected_tab = already_selected_probe("active_tab");
        for i in 0..5u64 {
            let t = i * 1_000;
            mon.on_primary_down([40.0, 20.0], selected_tab, false, false, snap, 0x2);
            mon.on_primary_up(t, [40.0, 20.0], selected_tab, snap);
            assert!(
                mon.on_frame_processed(
                    t + 16,
                    snap,
                    full_build_signals(),
                    same_target_hash(selected_tab)
                )
                .is_none()
            );
            assert!(
                mon.on_frame_processed(
                    t + 600,
                    snap,
                    full_build_signals(),
                    same_target_hash(selected_tab)
                )
                .is_none()
            );
        }
        assert_eq!(mon.primary_hits, 0);

        // 4. Double-click sequence at 350 ms (inside 500 ms window, before 550 ms settle) excluded cleanly.
        let mut mon = test_monitor();
        for i in 0..5u64 {
            let t = i * 1_200;
            // Click 1 at t
            mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
            mon.on_primary_up(t, [40.0, 20.0], probe, snap);
            assert!(
                mon.on_frame_processed(t + 16, snap, full_build_signals(), same_target_hash(probe))
                    .is_none()
            );
            // Even a 2nd build at t + 300 must NOT prematurely settle click 1 (< 550 ms).
            assert!(
                mon.on_frame_processed(
                    t + 300,
                    snap,
                    full_build_signals(),
                    same_target_hash(probe)
                )
                .is_none()
            );
            // Click 2 at t + 350 arrives within double-click interval -> cancels click 1 and excludes click 2!
            mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
            mon.on_primary_up(t + 350, [40.0, 20.0], probe, snap);
            assert!(
                mon.on_frame_processed(
                    t + 366,
                    snap,
                    FrameSignals {
                        full_build: true,
                        multi_click: true,
                        ..FrameSignals::default()
                    },
                    same_target_hash(probe),
                )
                .is_none()
            );
            assert!(
                mon.on_frame_processed(
                    t + 1_000,
                    snap,
                    full_build_signals(),
                    same_target_hash(probe)
                )
                .is_none()
            );
        }

        // 5. Outside release (different target or empty space on up).
        let mut mon = test_monitor();
        let other = interactive_probe("other_btn");
        for i in 0..5u64 {
            let t = i * 1_000;
            mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
            mon.on_primary_up(t, [40.0, 20.0], other, snap);
            assert!(
                mon.on_frame_processed(t + 16, snap, full_build_signals(), same_target_hash(probe))
                    .is_none()
            );
            assert!(
                mon.on_frame_processed(
                    t + 600,
                    snap,
                    full_build_signals(),
                    same_target_hash(probe)
                )
                .is_none()
            );
        }

        // 6. Cancelled pointers.
        let mut mon = test_monitor();
        for i in 0..5u64 {
            let t = i * 1_000;
            mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
            mon.on_cancel_or_buttons_clear(t);
            mon.on_primary_up(t + 10, [40.0, 20.0], probe, snap);
            assert!(
                mon.on_frame_processed(t + 16, snap, full_build_signals(), same_target_hash(probe))
                    .is_none()
            );
            assert!(
                mon.on_frame_processed(
                    t + 600,
                    snap,
                    full_build_signals(),
                    same_target_hash(probe)
                )
                .is_none()
            );
        }

        // 7. Idle hover without clicks.
        let mut mon = test_monitor();
        for i in 0..10u64 {
            mon.on_pointer_move([40.0 + i as f32, 20.0]);
            assert!(
                mon.on_idle_tick(i * 400, snap, same_target_hash(probe))
                    .is_none()
            );
        }

        // 8. Clicks that produce a view/focus/scene change.
        let mut mon = test_monitor();
        for i in 0..5u64 {
            let t = i * 1_000;
            let mut next = snap;
            next.scene_hash = Some(0xAAAA + i);
            mon.on_primary_down([40.0, 20.0], probe, false, false, snap, 0x2);
            mon.on_primary_up(t, [40.0, 20.0], probe, snap);
            assert!(
                mon.on_frame_processed(t + 16, next, full_build_signals(), same_target_hash(probe))
                    .is_none()
            );
            assert!(
                mon.on_frame_processed(
                    t + 600,
                    next,
                    full_build_signals(),
                    same_target_hash(probe)
                )
                .is_none()
            );
        }
        assert_eq!(mon.action_acks, 5);
    }

    // -------------------------------------------------------------------------
    // Detector 2: FocusRequestRejectedLoop
    // -------------------------------------------------------------------------

    #[test]
    fn focus_request_rejected_loop_positive_and_negative_controls() {
        let mut mon = test_monitor();
        let field = Some(morf::Id::of("search_input_private"));

        // 1st rejection -> no emit yet.
        assert!(
            mon.on_focus_request_result(100, field, true, true, false)
                .is_none()
        );
        // Automatic retry failure (user_intent == false) must not count toward user intent loop.
        assert!(
            mon.on_focus_request_result(200, field, true, false, false)
                .is_none()
        );
        // 2nd explicit user focus intent rejection within 5_000 ms -> emit.
        let rec = mon
            .on_focus_request_result(1_500, field, true, true, false)
            .expect("2nd rejected user focus intent within 5s must emit");
        assert_eq!(rec.detector, UiHealthDetector::FocusRequestRejectedLoop);
        assert_eq!(rec.stage, "ui.health.focus");
        assert_eq!(rec.reason, "focus_request_rejected");
        assert_eq!(rec.evidence_class, "native_responder_gap");
        assert_wire_hygiene(&rec, &["search_input_private"]);

        // Negative control A: single rejection that succeeds on retry emits ZERO reports.
        assert!(
            mon.on_focus_request_result(2_000, field, true, true, false)
                .is_none()
        );
        assert!(
            mon.on_focus_request_result(2_100, field, true, false, true)
                .is_none()
        );
        assert!(
            mon.on_focus_request_result(2_200, field, true, true, false)
                .is_none()
        );

        // Negative control B: deactivation resets streak.
        mon.on_focus_state_reset();
        assert!(
            mon.on_focus_request_result(3_000, field, true, true, false)
                .is_none()
        );
        mon.on_focus_state_reset();
        assert!(
            mon.on_focus_request_result(3_200, field, true, true, false)
                .is_none()
        );

        // Negative control C: accepted text input suppresses emission.
        mon.on_text_edit_accepted();
        assert!(
            mon.on_focus_request_result(3_300, field, true, true, false)
                .is_none()
        );
        assert!(
            mon.on_focus_request_result(3_400, field, true, true, false)
                .is_none()
        );
    }

    // -------------------------------------------------------------------------
    // Detector 3: ClipboardOrDialogSilentFailure
    // -------------------------------------------------------------------------

    #[test]
    fn clipboard_write_and_async_read_failure_detectors() {
        let mut mon = test_monitor();

        // Successful write -> no report.
        assert!(mon.on_clipboard_write_result(true).is_none());

        // Failed write -> immediate report.
        let rec = mon
            .on_clipboard_write_result(false)
            .expect("clipboard_set()==false must emit immediately");
        assert_eq!(
            rec.detector,
            UiHealthDetector::ClipboardOrDialogSilentFailure
        );
        assert_eq!(rec.stage, "ui.health.clipboard");
        assert_eq!(rec.reason, "clipboard_write_failed");
        assert_eq!(rec.evidence_class, "os_clipboard_result");
        assert_wire_hygiene(&rec, &[]);

        // Async read errors: 1 error -> no report; 2nd error > 30s later -> no report;
        // 2 errors within 30s -> emit.
        assert!(mon.on_clipboard_read_error(1_000).is_none());
        assert!(mon.on_clipboard_read_error(35_000).is_none());
        let rec = mon
            .on_clipboard_read_error(40_000)
            .expect("2nd async clipboard read error within 30s must emit");
        assert_eq!(
            rec.detector,
            UiHealthDetector::ClipboardOrDialogSilentFailure
        );
        assert_eq!(rec.stage, "ui.health.clipboard");
        assert_eq!(rec.reason, "clipboard_read_failed");
        assert_eq!(rec.evidence_class, "os_clipboard_result");
        assert_wire_hygiene(&rec, &[]);

        // Native file-dialog failure records under ClipboardOrDialogSilentFailure with zero path leakage.
        let dialog_rec = mon.record_dialog_failure();
        assert_eq!(
            dialog_rec.detector,
            UiHealthDetector::ClipboardOrDialogSilentFailure
        );
        assert_eq!(dialog_rec.stage, "ui.health.dialog");
        assert_eq!(dialog_rec.reason, "dialog_failed");
        assert_eq!(dialog_rec.evidence_class, "os_dialog_result");
        assert_wire_hygiene(
            &dialog_rec,
            &[
                "/home/alice/secret/  song  .wav ",
                "C:\\Users\\alice\\Documents\\private.wav",
            ],
        );
    }

    // -------------------------------------------------------------------------
    // Detector 4: StuckZeroOrTinyViewport
    // -------------------------------------------------------------------------

    #[test]
    fn stuck_tiny_viewport_positive_and_negative_controls() {
        let mut mon = test_monitor();
        let tiny = ViewportSample {
            expected_size: [800, 500],
            actual_size: [1, 500],
            attached_window: true,
            visible: true,
            minimized_or_occluded: false,
            resizing: false,
            closing: false,
            occlusion_bits: 0x2,
        };

        // Negative controls: hidden, minimized/occluded, resizing, and closing never emit.
        for (idx, mut sample) in [
            ViewportSample {
                visible: false,
                ..tiny
            },
            ViewportSample {
                minimized_or_occluded: true,
                ..tiny
            },
            ViewportSample {
                resizing: true,
                ..tiny
            },
            ViewportSample {
                closing: true,
                ..tiny
            },
        ]
        .into_iter()
        .enumerate()
        {
            sample.occlusion_bits = 0x2;
            let base = (idx as u64) * 10_000;
            assert!(mon.on_viewport_sample(base, sample).is_none());
            assert!(mon.on_viewport_sample(base + 2_000, sample).is_none());
            assert!(mon.on_viewport_sample(base + 4_000, sample).is_none());
        }

        // Positive case: >= 3 eligible visible tiny snapshots spanning >= 3_000 ms.
        assert!(mon.on_viewport_sample(50_000, tiny).is_none());
        assert!(mon.on_viewport_sample(51_500, tiny).is_none());
        let rec = mon
            .on_viewport_sample(53_000, tiny)
            .expect("3 tiny eligible visible snapshots across 3s must emit");
        assert_eq!(rec.detector, UiHealthDetector::StuckZeroOrTinyViewport);
        assert_eq!(rec.stage, "ui.health.viewport");
        assert_eq!(rec.reason, "tiny_viewport_while_visible");
        assert_eq!(rec.evidence_class, "geometry_snapshot");
        assert_eq!(rec.expected_size, [800, 500]);
        assert_eq!(rec.actual_size, [1, 500]);
        assert_wire_hygiene(&rec, &[]);
    }

    // -------------------------------------------------------------------------
    // Detector 5: MainThreadFrameStall
    // -------------------------------------------------------------------------

    #[test]
    fn main_thread_frame_stall_thresholds_and_exclusions() {
        let mut mon = test_monitor();

        // Excluded ticks (idle or modal/OS pause) must not populate histogram or emit.
        assert!(
            mon.on_active_frame_timing(100, 3_000, false, false)
                .is_none()
        );
        assert!(mon.on_active_frame_timing(200, 3_000, true, true).is_none());
        assert_eq!(mon.stall_bins, [0; UI_HEALTH_STALL_BIN_COUNT]);

        // Normal active frames populate low bins without emitting.
        assert!(mon.on_active_frame_timing(300, 4, true, false).is_none());
        assert!(mon.on_active_frame_timing(316, 16, true, false).is_none());
        assert_eq!(mon.stall_bins[0], 1);
        assert_eq!(mon.stall_bins[1], 1);

        // Rule A: >= 3 frames >= 250 ms in 10 s.
        assert!(
            mon.on_active_frame_timing(1_000, 260, true, false)
                .is_none()
        );
        assert!(
            mon.on_active_frame_timing(4_000, 300, true, false)
                .is_none()
        );
        let rec_a = mon
            .on_active_frame_timing(9_000, 250, true, false)
            .expect("3 frames >= 250ms in 10s must emit");
        assert_eq!(rec_a.detector, UiHealthDetector::MainThreadFrameStall);
        assert_eq!(rec_a.stage, "ui.health.frame_stall");
        assert_eq!(rec_a.reason, "frame_budget_exceeded");
        assert_eq!(rec_a.evidence_class, "frame_timing_histogram");
        assert_eq!(rec_a.stall_bins[5], 1); // 250ms -> <=250 bin
        assert_eq!(rec_a.stall_bins[6], 2); // 260ms, 300ms -> <=500 bin
        assert_wire_hygiene(&rec_a, &[]);

        // Rule B: >= 2 frames >= 500 ms in 30 s.
        assert!(
            mon.on_active_frame_timing(20_000, 600, true, false)
                .is_none()
        );
        let rec_b = mon
            .on_active_frame_timing(45_000, 500, true, false)
            .expect("2 frames >= 500ms in 30s must emit");
        assert_eq!(rec_b.detector, UiHealthDetector::MainThreadFrameStall);
        assert_wire_hygiene(&rec_b, &[]);

        // Rule C: 1 frame >= 2_000 ms emits immediately.
        let rec_c = mon
            .on_active_frame_timing(60_000, 2_100, true, false)
            .expect("single frame >= 2000ms must emit immediately");
        assert_eq!(rec_c.detector, UiHealthDetector::MainThreadFrameStall);
        assert_eq!(rec_c.stall_bins[9], 1); // 2100ms -> <=5000 bin
        assert_wire_hygiene(&rec_c, &[]);
    }

    // -------------------------------------------------------------------------
    // Detector 6: TouchOrPointerCancelStuck
    // -------------------------------------------------------------------------

    #[test]
    fn cancel_capture_stuck_positive_and_negative_controls() {
        let mut mon = test_monitor();

        // Negative control A: capture clears cleanly on first build after cancel -> no emit.
        mon.on_cancel_or_buttons_clear(100);
        assert!(
            mon.on_cancel_watch_step(116, true, true, true, false)
                .is_none()
        );
        assert!(
            mon.on_cancel_watch_step(400, true, true, true, true)
                .is_none()
        );

        // Negative control B: fresh button down re-engages native buttons -> disarms.
        mon.on_cancel_or_buttons_clear(1_000);
        assert!(
            mon.on_cancel_watch_step(1_016, true, true, true, true)
                .is_none()
        );
        mon.on_non_primary_down();
        assert!(
            mon.on_cancel_watch_step(1_400, true, true, true, true)
                .is_none()
        );

        // Positive case: capture survives 1 drain + 2 builds + >= 250 ms with native buttons clear.
        mon.on_cancel_or_buttons_clear(2_000);
        // Only 1 build -> must not emit.
        assert!(
            mon.on_cancel_watch_step(2_050, true, true, true, true)
                .is_none()
        );
        // 2 builds but < 250 ms -> must not emit yet.
        assert!(
            mon.on_cancel_watch_step(2_200, false, true, true, true)
                .is_none()
        );
        // >= 250 ms with >= 1 drain and >= 2 builds -> emit!
        let rec = mon
            .on_cancel_watch_step(2_260, false, false, true, true)
            .expect("capture surviving cancel past drain + 2 builds + 250ms must emit");
        assert_eq!(rec.detector, UiHealthDetector::TouchOrPointerCancelStuck);
        assert_eq!(rec.stage, "ui.health.cancel_stuck");
        assert_eq!(rec.reason, "capture_survived_cancel");
        assert_eq!(rec.evidence_class, "pointer_lifecycle");
        assert_wire_hygiene(&rec, &[]);
    }
}
