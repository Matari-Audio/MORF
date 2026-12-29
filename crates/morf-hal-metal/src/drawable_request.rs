//! On-demand bounded off-main-thread `CAMetalLayer::nextDrawable()` acquisition state machine.
//!
//! Even with `allowsNextDrawableTimeout = YES` and `in_flight_drawables < 3`, a pathological
//! WindowServer or XPC stall on macOS can block a synchronous main-thread `nextDrawable()` call
//! for up to 1.0 second, stalling the host DAW UI thread.
//!
//! This module isolates `nextDrawable()` onto a lightweight per-surface worker thread with:
//! - **Zero idle held drawables (`J10`):** No speculative post-present prefetching. Active render
//!   frames acquire on demand with a bounded [`ASYNC_ACQUIRE_WAIT`] (`2 ms`) condvar wait: on
//!   healthy macOS `nextDrawable()` completes in ~0.05–0.2 ms and returns on the same frame with
//!   zero drawables parked at idle; on a WindowServer stall, the main thread returns `Busy` in
//!   `<= 2 ms` while the single fetch stays in flight for the next retry tick.
//! - **Epoch invalidation:** Resize, scale change, occlusion/visibility loss, detach, or
//!   transactional live resize immediately bumps the generation counter so any stale or late
//!   drawable is discarded instead of presented.
//! - **Per-layer-address quiescence (`J08`):** [`LayerQuiescenceRegistry`] tracks active fetches
//!   and main-thread exclusive operations by raw `CAMetalLayer` pointer address (`usize`) so two
//!   threads can NEVER mutate layer geometry or invoke `nextDrawable()` concurrently on the same
//!   `CAMetalLayer` — even across `detach_surface` -> `attach_surface` adopting the same backing
//!   layer while an abandoned worker is still wedged mid-`nextDrawable()`.
//! - **Bounded worker-side `Drop` (`J09`):** `Drop` signals cancellation without dropping a parked
//!   drawable on the caller thread, waits up to [`DROP_JOIN_GRACE`] for the worker to drop any
//!   parked drawable AND its supplier (inside `autoreleasepool`) BEFORE marking exit, and detaches
//!   cleanly if a wedged WindowServer call or slow destructor exceeds the grace window.

use core::time::Duration;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::Instant;

/// Bounded wait allowed on active on-demand async frames: on healthy macOS `nextDrawable()`
/// finishes in ~0.05–0.2 ms and returns on the same frame with zero idle IOSurface held; under a
/// pathological WindowServer stall the main thread returns `Busy` within `<= 2 ms`.
pub const ASYNC_ACQUIRE_WAIT: Duration = Duration::from_millis(2);

/// Bounded wait allowed when transitioning into synchronous / transactional acquisition, layer
/// attach/detach, or layer geometry mutation to wait for per-layer quiescence before returning
/// `Busy` without overlapping two `nextDrawable()` calls on the same `CAMetalLayer`.
pub const SYNC_QUIESCE_WAIT: Duration = Duration::from_millis(2);

/// Maximum time `Drop` waits for an idle/finishing worker thread (including parked drawable and
/// supplier teardown) before detaching so closing an editor never hangs.
pub const DROP_JOIN_GRACE: Duration = Duration::from_millis(5);

/// One-shot TTL for an unclaimed late drawable parked after an earlier `Busy` return (`J10`).
///
/// If the main thread stops rendering (e.g. an occluded/hidden editor whose host never invokes
/// another frame or visibility callback), the worker wakes once after this TTL, drops the
/// unclaimed drawable (inside `autoreleasepool` on macOS), and returns to infinite 0-Hz sleep.
pub const PARKED_DRAWABLE_TTL: Duration = Duration::from_millis(100);

/// Result of a bounded on-demand async drawable acquisition attempt.
#[derive(Debug, PartialEq, Eq)]
pub enum DrawablePoll<D> {
    /// A current-epoch drawable is ready immediately.
    Ready(D),
    /// A background fetch (or prior layer operation) is in progress; caller must return
    /// `PresentOutcome::Busy` without stalling the main thread.
    Busy,
    /// The background fetch for the current epoch returned `None` (timeout / unavailable);
    /// caller should feed this into nil-drawable escalation tracking.
    Empty,
}

/// Parses an environment variable value for `MORF_METAL_SYNC_DRAWABLE`.
#[must_use]
pub fn parse_sync_drawable_env(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        let trimmed = raw.trim();
        trimmed == "1"
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("yes")
            || trimmed.eq_ignore_ascii_case("on")
    })
}

/// Returns `true` when `MORF_METAL_SYNC_DRAWABLE` forces synchronous main-thread `nextDrawable()`.
#[must_use]
pub fn metal_sync_drawable_env_enabled() -> bool {
    static OVERRIDE: OnceLock<bool> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let val = std::env::var("MORF_METAL_SYNC_DRAWABLE").ok();
        parse_sync_drawable_env(val.as_deref())
    })
}

/// Decides whether `nextDrawable()` MUST run synchronously on the main thread.
///
/// Apple's `CAMetalLayer.presentsWithTransaction` contract requires synchronous main-thread
/// acquisition inside `CATransaction` during live resize (`is_transaction == true`).
#[inline]
#[must_use]
pub const fn should_use_sync_drawable(is_transaction: bool, env_sync_override: bool) -> bool {
    is_transaction || env_sync_override
}

type LayerMap = Mutex<HashMap<usize, Weak<LayerInFlightState>>>;

/// Process-wide (or test-scoped) registry tracking per-`CAMetalLayer` pointer (`usize`) active
/// fetch and exclusive main-thread operations across detach -> reattach lifecycles.
///
/// Entries are held via `Weak<LayerInFlightState>` and automatically removed when the last `Arc`
/// (including any detached wedged worker) drops.
#[derive(Debug, Default)]
pub struct LayerQuiescenceRegistry {
    layers: Arc<LayerMap>,
}

impl LayerQuiescenceRegistry {
    /// Creates an empty per-layer quiescence registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            layers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns the shared quiescence token for raw layer address `layer_addr`, inserting a fresh
    /// entry if none is currently live.
    #[must_use]
    pub fn token(&self, layer_addr: usize) -> Arc<LayerInFlightState> {
        let mut map = self.layers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&layer_addr).and_then(Weak::upgrade) {
            return existing;
        }
        let state = Arc::new(LayerInFlightState {
            addr: layer_addr,
            registry: Some(Arc::clone(&self.layers)),
            active_ops: Mutex::new(0),
            idle_cv: Condvar::new(),
        });
        map.insert(layer_addr, Arc::downgrade(&state));
        state
    }

    /// Attempts to acquire exclusive main-thread access to `layer_addr` within `max_wait`,
    /// returning `Some(LayerOpGuard)` only when no worker (including an abandoned worker from a
    /// previous detach of the same backing `CAMetalLayer`) is mid-`nextDrawable()`.
    #[must_use]
    pub fn try_acquire_sync(&self, layer_addr: usize, max_wait: Duration) -> Option<LayerOpGuard> {
        let token = self.token(layer_addr);
        token.try_acquire_sync(max_wait)
    }

    /// Returns `true` when no active worker fetch or sync operation is currently running on
    /// `layer_addr`.
    #[must_use]
    pub fn is_quiescent(&self, layer_addr: usize) -> bool {
        let existing = {
            let map = self.layers.lock().unwrap_or_else(|e| e.into_inner());
            map.get(&layer_addr).and_then(Weak::upgrade)
        };
        existing.is_none_or(|state| state.is_quiescent())
    }

    /// Returns the number of tracked layer entries in the map (for verifying automatic pruning).
    #[must_use]
    pub fn tracked_layer_count(&self) -> usize {
        self.layers.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Shared per-layer exclusivity token preventing concurrent `CAMetalLayer` mutation or
/// `nextDrawable()` calls across worker and main threads (including across detach -> reattach).
pub struct LayerInFlightState {
    addr: usize,
    registry: Option<Arc<LayerMap>>,
    active_ops: Mutex<usize>,
    idle_cv: Condvar,
}

impl core::fmt::Debug for LayerInFlightState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let active = *self.active_ops.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("LayerInFlightState")
            .field("addr", &self.addr)
            .field("active_ops", &active)
            .finish()
    }
}

impl LayerInFlightState {
    /// Creates an unregistered standalone token (used by [`DrawablePrefetcher::spawn`]).
    #[must_use]
    pub fn standalone() -> Arc<Self> {
        Arc::new(Self {
            addr: 0,
            registry: None,
            active_ops: Mutex::new(0),
            idle_cv: Condvar::new(),
        })
    }

    /// Non-blocking worker entry: returns `Some(LayerOpGuard)` iff no other fetch or exclusive
    /// main-thread layer operation is active on this layer.
    #[must_use]
    pub fn try_begin_fetch(self: &Arc<Self>) -> Option<LayerOpGuard> {
        let mut active = self.active_ops.lock().unwrap_or_else(|e| e.into_inner());
        if *active != 0 {
            return None;
        }
        *active = 1;
        Some(LayerOpGuard {
            state: Arc::clone(self),
        })
    }

    /// Waits up to `max_wait` for this layer to become quiescent and atomically claims exclusive
    /// access, returning `Some(LayerOpGuard)` on success or `None` if another thread still holds
    /// the layer past `max_wait`.
    #[must_use]
    pub fn try_acquire_sync(self: &Arc<Self>, max_wait: Duration) -> Option<LayerOpGuard> {
        let deadline = (!max_wait.is_zero()).then(|| Instant::now() + max_wait);
        let mut active = self.active_ops.lock().unwrap_or_else(|e| e.into_inner());
        while *active != 0 {
            let deadline = deadline?;
            let rem = deadline.checked_duration_since(Instant::now())?;
            if rem.is_zero() {
                return None;
            }
            let (next_active, timeout) = self
                .idle_cv
                .wait_timeout(active, rem)
                .unwrap_or_else(|e| e.into_inner());
            active = next_active;
            if timeout.timed_out() && *active != 0 {
                return None;
            }
        }
        *active = 1;
        Some(LayerOpGuard {
            state: Arc::clone(self),
        })
    }

    /// Returns `true` when zero operations are currently active on this layer.
    #[must_use]
    pub fn is_quiescent(&self) -> bool {
        *self.active_ops.lock().unwrap_or_else(|e| e.into_inner()) == 0
    }
}

impl Drop for LayerInFlightState {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.take() {
            let mut map = registry.lock().unwrap_or_else(|e| e.into_inner());
            if map
                .get(&self.addr)
                .is_some_and(|weak| weak.strong_count() == 0)
            {
                map.remove(&self.addr);
            }
        }
    }
}

/// RAII guard representing exclusive ownership of a `CAMetalLayer` for either a single background
/// `nextDrawable()` fetch or a main-thread synchronous mutation / transaction / `nextDrawable()`.
#[derive(Debug)]
pub struct LayerOpGuard {
    state: Arc<LayerInFlightState>,
}

impl Drop for LayerOpGuard {
    fn drop(&mut self) {
        let mut active = self
            .state
            .active_ops
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *active = active.saturating_sub(1);
        if *active == 0 {
            self.state.idle_cv.notify_all();
        }
    }
}

struct PrefetchInner<D> {
    epoch: u64,
    ready: Option<(u64, D, Instant)>,
    requested_epoch: Option<u64>,
    in_flight: bool,
    layer_busy: bool,
    last_empty_epoch: Option<u64>,
    closed: bool,
    worker_exited: bool,
}

struct PrefetchShared<D> {
    state: Mutex<PrefetchInner<D>>,
    work_cv: Condvar,
    ready_cv: Condvar,
    done_cv: Condvar,
}

/// On-demand bounded off-main-thread drawable acquirer with generation-based invalidation and
/// per-layer-address quiescence before synchronous/transactional handoff.
pub struct DrawablePrefetcher<D: Send + 'static> {
    shared: Arc<PrefetchShared<D>>,
    layer_token: Arc<LayerInFlightState>,
    worker: Option<JoinHandle<()>>,
}

impl<D: Send + 'static> core::fmt::Debug for DrawablePrefetcher<D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("DrawablePrefetcher")
            .field("epoch", &st.epoch)
            .field("has_ready", &st.ready.is_some())
            .field("in_flight", &st.in_flight)
            .field("layer_quiescent", &self.layer_token.is_quiescent())
            .field("closed", &st.closed)
            .finish()
    }
}

impl<D: Send + 'static> DrawablePrefetcher<D> {
    /// Spawns a single lightweight background worker invoking `supplier` on demand using a
    /// standalone per-instance quiescence token and default [`PARKED_DRAWABLE_TTL`].
    pub fn spawn<F>(supplier: F) -> std::io::Result<Self>
    where
        F: Fn() -> Option<D> + Send + 'static,
    {
        Self::spawn_for_layer_with_ttl(
            LayerInFlightState::standalone(),
            PARKED_DRAWABLE_TTL,
            supplier,
        )
    }

    /// Spawns a standalone background worker with an explicit one-shot `parked_ttl` for unclaimed
    /// late drawables (useful for deterministic expiry tests).
    pub fn spawn_with_ttl<F>(parked_ttl: Duration, supplier: F) -> std::io::Result<Self>
    where
        F: Fn() -> Option<D> + Send + 'static,
    {
        Self::spawn_for_layer_with_ttl(LayerInFlightState::standalone(), parked_ttl, supplier)
    }

    /// Spawns a single lightweight background worker bound to `layer_token` so active fetches are
    /// tracked per raw `CAMetalLayer` pointer across detach -> reattach lifecycles.
    pub fn spawn_for_layer<F>(
        layer_token: Arc<LayerInFlightState>,
        supplier: F,
    ) -> std::io::Result<Self>
    where
        F: Fn() -> Option<D> + Send + 'static,
    {
        Self::spawn_for_layer_with_ttl(layer_token, PARKED_DRAWABLE_TTL, supplier)
    }

    /// Spawns a layer-bound background worker with an explicit one-shot `parked_ttl` for unclaimed
    /// late drawables.
    pub fn spawn_for_layer_with_ttl<F>(
        layer_token: Arc<LayerInFlightState>,
        parked_ttl: Duration,
        supplier: F,
    ) -> std::io::Result<Self>
    where
        F: Fn() -> Option<D> + Send + 'static,
    {
        let shared = Arc::new(PrefetchShared {
            state: Mutex::new(PrefetchInner {
                epoch: 1,
                ready: None,
                requested_epoch: None,
                in_flight: false,
                layer_busy: false,
                last_empty_epoch: None,
                closed: false,
                worker_exited: false,
            }),
            work_cv: Condvar::new(),
            ready_cv: Condvar::new(),
            done_cv: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker_layer_token = Arc::clone(&layer_token);
        let handle = thread::Builder::new()
            .name(String::from("morf-metal-drawable"))
            .spawn(move || {
                Self::worker_loop(&worker_shared, &worker_layer_token, parked_ttl, supplier);
            })?;
        Ok(Self {
            shared,
            layer_token,
            worker: Some(handle),
        })
    }

    fn worker_loop<F>(
        shared: &PrefetchShared<D>,
        layer_token: &Arc<LayerInFlightState>,
        parked_ttl: Duration,
        supplier: F,
    ) where
        F: Fn() -> Option<D>,
    {
        loop {
            let req_epoch = {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if st.closed {
                        break None;
                    }
                    if let Some(ep) = st.requested_epoch.take() {
                        if ep == st.epoch && st.ready.is_none() {
                            st.in_flight = true;
                            st.layer_busy = false;
                            break Some(ep);
                        }
                        continue;
                    }
                    if let Some((_, _, expires_at)) = st.ready.as_ref() {
                        // J10: One-shot TTL on an unclaimed parked late drawable. If the main
                        // thread stops rendering without claiming `st.ready`, wake once on expiry,
                        // drop the drawable outside the mutex, then return to infinite 0-Hz wait.
                        if let Some(rem) = expires_at.checked_duration_since(Instant::now())
                            && !rem.is_zero()
                        {
                            let (next_st, _) = shared
                                .work_cv
                                .wait_timeout(st, rem)
                                .unwrap_or_else(|e| e.into_inner());
                            st = next_st;
                            continue;
                        }
                        let expired = st.ready.take().map(|(_, d, _)| d);
                        drop(st);
                        drop(expired);
                        st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    st = shared.work_cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };
            let Some(req_epoch) = req_epoch else {
                break;
            };

            // J08: Acquire the per-layer exclusivity guard strictly outside `shared.state` so an
            // abandoned worker from a prior detach or an active main-thread sync op can never
            // overlap `supplier()` on the same `CAMetalLayer`.
            let Some(layer_guard) = layer_token.try_begin_fetch() else {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.in_flight = false;
                st.layer_busy = true;
                shared.ready_cv.notify_all();
                if st.closed {
                    break;
                }
                continue;
            };

            // Re-check epoch/close before calling `supplier()` in case invalidation raced entry.
            let aborted = {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.closed || st.epoch != req_epoch {
                    st.in_flight = false;
                    true
                } else {
                    false
                }
            };
            if aborted {
                drop(layer_guard);
                shared.ready_cv.notify_all();
                continue;
            }

            // Blocking `nextDrawable()` executes strictly outside `shared.state` while
            // `layer_guard` enforces single-thread access to the underlying `CAMetalLayer`.
            let fetched = supplier();
            // Release per-layer exclusivity strictly before clearing `in_flight` & notifying so
            // any waiting `invalidate_and_quiesce_guard` immediately sees the layer idle.
            drop(layer_guard);

            let (discarded, closed) = {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.in_flight = false;
                let discard = if st.closed || req_epoch != st.epoch || st.ready.is_some() {
                    fetched
                } else if let Some(drawable) = fetched {
                    st.ready = Some((req_epoch, drawable, Instant::now() + parked_ttl));
                    st.last_empty_epoch = None;
                    None
                } else {
                    st.last_empty_epoch = Some(req_epoch);
                    None
                };
                shared.ready_cv.notify_all();
                (discard, st.closed)
            };
            // Drop any stale/superseded drawable strictly outside the mutex BEFORE signaling exit.
            drop(discarded);
            if closed {
                break;
            }
        }

        // J09: Take and drop any parked drawable AND the supplier (including any retained
        // `CAMetalLayer` inside `autoreleasepool`) strictly outside the mutex and BEFORE setting
        // `worker_exited = true`, so `Drop::drop` can never block past `DROP_JOIN_GRACE`.
        let parked = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.ready.take().map(|(_, d, _)| d)
        };
        drop(parked);
        drop(supplier);
        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.worker_exited = true;
        shared.done_cv.notify_all();
    }

    /// Returns the current generation counter.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .epoch
    }

    /// Returns `true` when a drawable is currently parked in the 1-slot buffer (only possible
    /// after an earlier `Busy` timeout whose in-flight fetch later completed before the next tick).
    #[must_use]
    pub fn has_ready(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ready
            .is_some()
    }

    /// Returns `true` while this prefetcher's worker is actively executing `supplier()` or another
    /// holder still owns this layer's quiescence token.
    #[must_use]
    pub fn is_in_flight(&self) -> bool {
        let local = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight;
        local || !self.layer_token.is_quiescent()
    }

    /// Bumps the generation counter and immediately releases any parked drawable so a stale-size
    /// or hidden-window drawable is never presented or held in the pool.
    pub fn invalidate(&self) -> u64 {
        let (next_epoch, stale) = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.epoch = st.epoch.wrapping_add(1);
            st.requested_epoch = None;
            st.layer_busy = false;
            st.last_empty_epoch = None;
            let stale = st.ready.take().map(|(_, d, _)| d);
            if stale.is_some() {
                self.shared.work_cv.notify_one();
            }
            self.shared.ready_cv.notify_all();
            (st.epoch, stale)
        };
        drop(stale);
        next_epoch
    }

    /// Releases any parked drawable and invalidates any in-flight fetch immediately when a surface
    /// transitions to hidden or occluded (even while idle with zero subsequent render submissions).
    ///
    /// Returns `true` when `visible == false` triggered an invalidation.
    pub fn on_visibility_changed(&self, visible: bool) -> bool {
        if !visible {
            self.invalidate();
            true
        } else {
            false
        }
    }

    /// Invalidates the current epoch, cancels queued fetches, waits at most `max_wait` for BOTH
    /// this worker and the per-layer quiescence token to go idle, and returns an exclusive
    /// [`LayerOpGuard`] guaranteeing zero concurrent `CAMetalLayer` access while held.
    ///
    /// Returns `None` if a background `nextDrawable()` (either this worker or an abandoned worker
    /// from an earlier detach of the same backing `CAMetalLayer`) is still executing past
    /// `max_wait`; the caller MUST defer with `PresentOutcome::Busy`.
    #[must_use]
    pub fn invalidate_and_quiesce_guard(&self, max_wait: Duration) -> Option<LayerOpGuard> {
        let stale = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.epoch = st.epoch.wrapping_add(1);
            st.requested_epoch = None;
            st.layer_busy = false;
            st.last_empty_epoch = None;
            let stale = st.ready.take().map(|(_, d, _)| d);
            if stale.is_some() {
                self.shared.work_cv.notify_one();
            }
            self.shared.ready_cv.notify_all();
            stale
        };
        drop(stale);

        let deadline = (!max_wait.is_zero()).then(|| Instant::now() + max_wait);
        {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.in_flight {
                let deadline = deadline?;
                let rem = deadline.checked_duration_since(Instant::now())?;
                if rem.is_zero() {
                    return None;
                }
                let (next_st, timeout) = self
                    .shared
                    .ready_cv
                    .wait_timeout(st, rem)
                    .unwrap_or_else(|e| e.into_inner());
                st = next_st;
                if timeout.timed_out() && st.in_flight {
                    return None;
                }
            }
            if st.requested_epoch.is_some() {
                return None;
            }
        }

        let rem = deadline
            .and_then(|dl| dl.checked_duration_since(Instant::now()))
            .unwrap_or(Duration::ZERO);
        self.layer_token.try_acquire_sync(rem)
    }

    /// Boolean convenience wrapper around [`Self::invalidate_and_quiesce_guard`].
    #[must_use]
    pub fn invalidate_and_quiesce(&self, max_wait: Duration) -> bool {
        self.invalidate_and_quiesce_guard(max_wait).is_some()
    }

    /// Acquires a current-epoch drawable on demand without stalling the calling thread beyond
    /// `max_wait`.
    ///
    /// Pass [`ASYNC_ACQUIRE_WAIT`] (`2 ms`) on active async render frames: healthy macOS frames
    /// complete in ~0.05–0.2 ms and return `Ready` on the same frame with zero drawables parked at
    /// idle, while a stalled WindowServer returns `Busy` within `<= 2 ms`.
    pub fn acquire_async(&self, max_wait: Duration) -> DrawablePoll<D> {
        let mut stale_to_drop: Option<D> = None;
        let deadline = (!max_wait.is_zero()).then(|| Instant::now() + max_wait);
        let outcome = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let cur_epoch = st.epoch;
            if let Some((ep, d, _)) = st.ready.take() {
                self.shared.work_cv.notify_one();
                if ep == cur_epoch {
                    return DrawablePoll::Ready(d);
                }
                stale_to_drop = Some(d);
            }
            if st.last_empty_epoch == Some(cur_epoch) {
                st.last_empty_epoch = None;
                return DrawablePoll::Empty;
            }
            st.layer_busy = false;
            if !st.closed && !st.in_flight && st.requested_epoch != Some(cur_epoch) {
                st.requested_epoch = Some(cur_epoch);
                self.shared.work_cv.notify_one();
            }
            let Some(deadline) = deadline else {
                drop(st);
                drop(stale_to_drop);
                return DrawablePoll::Busy;
            };
            loop {
                if st.epoch != cur_epoch || st.closed {
                    break DrawablePoll::Busy;
                }
                if let Some((ep, d, _)) = st.ready.take() {
                    self.shared.work_cv.notify_one();
                    if ep == cur_epoch {
                        break DrawablePoll::Ready(d);
                    }
                    stale_to_drop = Some(d);
                }
                if st.last_empty_epoch == Some(cur_epoch) {
                    st.last_empty_epoch = None;
                    break DrawablePoll::Empty;
                }
                if st.layer_busy && !st.in_flight && st.requested_epoch.is_none() {
                    st.layer_busy = false;
                    break DrawablePoll::Busy;
                }
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break DrawablePoll::Busy;
                };
                if remaining.is_zero() {
                    break DrawablePoll::Busy;
                }
                let (next_st, timeout) = self
                    .shared
                    .ready_cv
                    .wait_timeout(st, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                st = next_st;
                if timeout.timed_out() {
                    if st.epoch == cur_epoch
                        && let Some((ep, d, _)) = st.ready.take()
                    {
                        self.shared.work_cv.notify_one();
                        if ep == cur_epoch {
                            break DrawablePoll::Ready(d);
                        }
                        stale_to_drop = Some(d);
                    }
                    if st.epoch == cur_epoch && st.last_empty_epoch == Some(cur_epoch) {
                        st.last_empty_epoch = None;
                        break DrawablePoll::Empty;
                    }
                    break DrawablePoll::Busy;
                }
            }
        };
        drop(stale_to_drop);
        outcome
    }
}

impl<D: Send + 'static> Drop for DrawablePrefetcher<D> {
    fn drop(&mut self) {
        {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            st.epoch = st.epoch.wrapping_add(1);
            st.requested_epoch = None;
            st.last_empty_epoch = None;
            // J09: Do NOT take or drop a parked `st.ready` drawable synchronously on the caller
            // thread before the grace deadline starts; `worker_loop` drops any parked drawable
            // alongside `supplier` strictly BEFORE signaling `worker_exited = true`.
            self.shared.work_cv.notify_all();
            self.shared.ready_cv.notify_all();
        }

        let deadline = Instant::now() + DROP_JOIN_GRACE;
        let exited = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while !st.worker_exited {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if rem.is_zero() {
                    break;
                }
                let (next_st, timeout) = self
                    .shared
                    .done_cv
                    .wait_timeout(st, rem)
                    .unwrap_or_else(|e| e.into_inner());
                st = next_st;
                if timeout.timed_out() {
                    break;
                }
            }
            st.worker_exited
        };

        if let Some(handle) = self.worker.take()
            && exited
        {
            let _ = handle.join();
        }
        // Otherwise detach cleanly: the worker owns any parked drawable and its supplier (plus the
        // per-layer quiescence guard if mid-fetch) and drops them off the main thread once
        // unblocked, without hanging plugin editor teardown.
    }
}

#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
pub(crate) mod macos {
    use super::{DrawablePrefetcher, LayerQuiescenceRegistry};
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::ProtocolObject;
    use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
    use std::sync::LazyLock;

    /// Process-wide per-`CAMetalLayer` pointer quiescence registry shared across detach/reattach
    /// lifecycles and main-thread layer mutations.
    pub(crate) static METAL_LAYER_QUIESCENCE: LazyLock<LayerQuiescenceRegistry> =
        LazyLock::new(LayerQuiescenceRegistry::new);

    /// Owns a retained `CAMetalLayer` moved to the background drawable-acquisition thread strictly
    /// to invoke Apple's thread-safe `-[CAMetalLayer nextDrawable]`.
    struct SendMetalLayer(Option<Retained<CAMetalLayer>>);

    // SAFETY: `CAMetalLayer` uses atomic ObjC retain/release, and Apple explicitly permits
    // invoking `-[CAMetalLayer nextDrawable]` off the main thread. This wrapper exposes ONLY
    // `nextDrawable()` inside an `autoreleasepool` and never mutates `CALayer` properties.
    unsafe impl Send for SendMetalLayer {}

    impl SendMetalLayer {
        fn next_drawable(&self) -> Option<SendMetalDrawable> {
            let layer = self.0.as_ref()?;
            autoreleasepool(|_| layer.nextDrawable().map(|d| SendMetalDrawable(Some(d))))
        }
    }

    impl Drop for SendMetalLayer {
        fn drop(&mut self) {
            if self.0.is_some() {
                // J09: Execute `take()` and the Objective-C `release` strictly inside an active
                // `autoreleasepool` on the worker thread.
                autoreleasepool(|_| {
                    let _ = self.0.take();
                });
            }
        }
    }

    /// Owns a `CAMetalDrawable` transferred once from the worker thread to the main thread.
    pub(crate) struct SendMetalDrawable(Option<Retained<ProtocolObject<dyn CAMetalDrawable>>>);

    // SAFETY: `CAMetalDrawable` is thread-safe to create on a background thread via
    // `nextDrawable()` and transfer uniquely (`Send`, not `Sync`) to the encoding/presenting
    // thread. Dropping an unused drawable runs inside an `autoreleasepool` so `CAMetalLayer`'s
    // drawable pool reclaims it immediately without relying on a thread-local pool.
    unsafe impl Send for SendMetalDrawable {}

    impl SendMetalDrawable {
        pub(crate) fn into_inner(mut self) -> Retained<ProtocolObject<dyn CAMetalDrawable>> {
            self.0
                .take()
                .expect("SendMetalDrawable consumed at most once")
        }
    }

    impl Drop for SendMetalDrawable {
        fn drop(&mut self) {
            if self.0.is_some() {
                // J09: Execute `take()` and the Objective-C `release` strictly inside an active
                // `autoreleasepool` so `CAMetalLayer`'s drawable pool reclaims it immediately.
                autoreleasepool(|_| {
                    let _ = self.0.take();
                });
            }
        }
    }

    pub(crate) type MetalDrawablePrefetcher = DrawablePrefetcher<SendMetalDrawable>;

    pub(crate) fn spawn_metal_drawable_prefetcher(
        layer: Retained<CAMetalLayer>,
    ) -> Option<MetalDrawablePrefetcher> {
        let layer_addr = Retained::as_ptr(&layer) as usize;
        let token = METAL_LAYER_QUIESCENCE.token(layer_addr);
        let send_layer = SendMetalLayer(Some(layer));
        DrawablePrefetcher::spawn_for_layer(token, move || send_layer.next_drawable()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Barrier;

    #[derive(Debug)]
    struct MockDrawable {
        seq: usize,
        live: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
    }

    impl MockDrawable {
        fn new(seq: usize, live: &Arc<AtomicUsize>, dropped: &Arc<AtomicUsize>) -> Self {
            live.fetch_add(1, Ordering::SeqCst);
            Self {
                seq,
                live: Arc::clone(live),
                dropped: Arc::clone(dropped),
            }
        }
    }

    impl Drop for MockDrawable {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::SeqCst);
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn sync_drawable_policy_enforces_transaction_and_env_override() {
        assert!(should_use_sync_drawable(true, false));
        assert!(should_use_sync_drawable(true, true));
        assert!(should_use_sync_drawable(false, true));
        assert!(!should_use_sync_drawable(false, false));

        assert!(parse_sync_drawable_env(Some("1")));
        assert!(parse_sync_drawable_env(Some("true")));
        assert!(parse_sync_drawable_env(Some("YES")));
        assert!(parse_sync_drawable_env(Some(" on ")));
        assert!(!parse_sync_drawable_env(Some("0")));
        assert!(!parse_sync_drawable_env(Some("false")));
        assert!(!parse_sync_drawable_env(Some("")));
        assert!(!parse_sync_drawable_env(None));
    }

    #[test]
    fn on_demand_healthy_acquire_returns_same_frame_and_holds_zero_idle_drawables() {
        let live = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let seq = Arc::new(AtomicUsize::new(0));

        let live_w = Arc::clone(&live);
        let dropped_w = Arc::clone(&dropped);
        let seq_w = Arc::clone(&seq);

        let prefetcher = DrawablePrefetcher::spawn(move || {
            let n = seq_w.fetch_add(1, Ordering::SeqCst) + 1;
            Some(MockDrawable::new(n, &live_w, &dropped_w))
        })
        .expect("spawn prefetcher");

        // Fresh idle prefetcher holds zero drawables.
        assert!(!prefetcher.has_ready());
        assert_eq!(live.load(Ordering::SeqCst), 0);

        // On-demand acquire lands on the same frame and leaves zero parked drawables while idle.
        match prefetcher.acquire_async(Duration::from_millis(200)) {
            DrawablePoll::Ready(d) => {
                assert_eq!(d.seq, 1);
                assert!(!prefetcher.has_ready());
                drop(d);
            }
            other => panic!("expected Ready(seq=1), got {other:?}"),
        }
        assert!(!prefetcher.has_ready());
        assert_eq!(live.load(Ordering::SeqCst), 0);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);

        drop(prefetcher);
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stalled_supplier_returns_busy_within_bound_and_drop_never_hangs() {
        let live = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release_gate = Arc::new((Mutex::new(false), Condvar::new()));

        let live_w = Arc::clone(&live);
        let dropped_w = Arc::clone(&dropped);
        let entered_w = Arc::clone(&entered);
        let gate_w = Arc::clone(&release_gate);

        let prefetcher = DrawablePrefetcher::spawn(move || {
            {
                let mut e = entered_w.0.lock().expect("entered");
                *e = true;
                entered_w.1.notify_all();
            }
            let mut g = gate_w.0.lock().expect("gate");
            let deadline = Instant::now() + Duration::from_millis(500);
            while !*g {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (next_g, timeout) = gate_w.1.wait_timeout(g, rem).expect("wait");
                g = next_g;
                if timeout.timed_out() {
                    break;
                }
            }
            Some(MockDrawable::new(1, &live_w, &dropped_w))
        })
        .expect("spawn prefetcher");

        // Bounded ASYNC_ACQUIRE_WAIT (2 ms) MUST return Busy quickly despite 500 ms stall.
        let t0 = Instant::now();
        assert!(matches!(
            prefetcher.acquire_async(ASYNC_ACQUIRE_WAIT),
            DrawablePoll::Busy
        ));
        let elapsed_bounded = t0.elapsed();
        assert!(
            elapsed_bounded < Duration::from_millis(50),
            "bounded acquire_async blocked main thread for {elapsed_bounded:?}"
        );

        // Wait until worker is confirmed inside the stalled supplier.
        {
            let mut e = entered.0.lock().expect("entered");
            while !*e {
                e = entered.1.wait(e).expect("wait entered");
            }
        }

        // Non-blocking poll while still stalled returns Busy immediately.
        let t1 = Instant::now();
        assert!(matches!(
            prefetcher.acquire_async(Duration::ZERO),
            DrawablePoll::Busy
        ));
        assert!(t1.elapsed() < Duration::from_millis(5));

        // Dropping while worker is still stalled MUST NOT hang past DROP_JOIN_GRACE.
        let t_drop = Instant::now();
        drop(prefetcher);
        let drop_elapsed = t_drop.elapsed();
        assert!(
            drop_elapsed < Duration::from_millis(50),
            "Drop hung while supplier was stalled: {drop_elapsed:?}"
        );

        // Release the stalled supplier and confirm the late drawable is dropped cleanly (0 leaks).
        {
            let mut g = release_gate.0.lock().expect("gate");
            *g = true;
            release_gate.1.notify_all();
        }
        let wait_deadline = Instant::now() + Duration::from_secs(1);
        while dropped.load(Ordering::SeqCst) == 0 && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn transaction_and_sync_quiesce_prevents_concurrent_next_drawable_and_resumes_cleanly() {
        let live = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let active_calls = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let seq = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_first = Arc::new(AtomicBool::new(true));

        let live_w = Arc::clone(&live);
        let dropped_w = Arc::clone(&dropped);
        let active_w = Arc::clone(&active_calls);
        let max_w = Arc::clone(&max_concurrent);
        let seq_w = Arc::clone(&seq);
        let entered_w = Arc::clone(&entered);
        let gate_w = Arc::clone(&release_gate);
        let gate_first_w = Arc::clone(&gate_first);

        let prefetcher = DrawablePrefetcher::spawn(move || {
            let now = active_w.fetch_add(1, Ordering::SeqCst) + 1;
            max_w.fetch_max(now, Ordering::SeqCst);
            let n = seq_w.fetch_add(1, Ordering::SeqCst) + 1;
            if gate_first_w.swap(false, Ordering::SeqCst) {
                {
                    let mut e = entered_w.0.lock().expect("entered");
                    *e = true;
                    entered_w.1.notify_all();
                }
                let mut g = gate_w.0.lock().expect("gate");
                while !*g {
                    g = gate_w.1.wait(g).expect("wait gate");
                }
            }
            active_w.fetch_sub(1, Ordering::SeqCst);
            Some(MockDrawable::new(n, &live_w, &dropped_w))
        })
        .expect("spawn prefetcher");

        // Kick on-demand fetch and wait until worker is actively inside `nextDrawable()`.
        assert!(matches!(
            prefetcher.acquire_async(Duration::ZERO),
            DrawablePoll::Busy
        ));
        {
            let mut e = entered.0.lock().expect("entered");
            while !*e {
                e = entered.1.wait(e).expect("wait entered");
            }
        }
        assert!(prefetcher.is_in_flight());

        // Attempting transactional/sync transition MUST NOT overlap synchronous `nextDrawable()`.
        let t0 = Instant::now();
        assert!(
            prefetcher
                .invalidate_and_quiesce_guard(SYNC_QUIESCE_WAIT)
                .is_none(),
            "must report non-quiescent while worker is mid-nextDrawable()"
        );
        assert!(t0.elapsed() < Duration::from_millis(50));
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);

        // Release worker fetch; stale epoch-1 drawable is discarded and worker becomes quiescent.
        {
            let mut g = release_gate.0.lock().expect("gate");
            *g = true;
            release_gate.1.notify_all();
        }
        let sync_guard = prefetcher
            .invalidate_and_quiesce_guard(Duration::from_millis(200))
            .expect("must acquire exclusive layer guard once worker finishes");
        assert_eq!(
            active_calls.load(Ordering::SeqCst),
            0,
            "worker must have exited nextDrawable() before sync guard is granted"
        );
        let now = active_calls.fetch_add(1, Ordering::SeqCst) + 1;
        max_concurrent.fetch_max(now, Ordering::SeqCst);
        active_calls.fetch_sub(1, Ordering::SeqCst);
        drop(sync_guard);
        assert_eq!(
            max_concurrent.load(Ordering::SeqCst),
            1,
            "synchronous and background nextDrawable() must NEVER overlap"
        );

        // Resume steady-state on-demand async acquisition cleanly.
        match prefetcher.acquire_async(Duration::from_millis(200)) {
            DrawablePoll::Ready(d) => {
                assert_eq!(d.seq, 2);
                drop(d);
            }
            other => panic!("expected Ready(seq=2) after quiesce, got {other:?}"),
        }
        drop(prefetcher);
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn j08_detach_with_stalled_worker_and_reattach_same_layer_prevents_concurrent_access() {
        let registry = LayerQuiescenceRegistry::new();
        let layer_addr = 0xDEAD_BEEF_usize;

        let active_calls = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release_gate = Arc::new((Mutex::new(false), Condvar::new()));

        let active_w1 = Arc::clone(&active_calls);
        let max_w1 = Arc::clone(&max_concurrent);
        let entered_w1 = Arc::clone(&entered);
        let gate_w1 = Arc::clone(&release_gate);

        let token1 = registry.token(layer_addr);
        let pf1 = DrawablePrefetcher::spawn_for_layer(token1, move || {
            let now = active_w1.fetch_add(1, Ordering::SeqCst) + 1;
            max_w1.fetch_max(now, Ordering::SeqCst);
            {
                let mut e = entered_w1.0.lock().expect("entered");
                *e = true;
                entered_w1.1.notify_all();
            }
            let mut g = gate_w1.0.lock().expect("gate");
            while !*g {
                g = gate_w1.1.wait(g).expect("wait gate");
            }
            active_w1.fetch_sub(1, Ordering::SeqCst);
            Some(1u32)
        })
        .expect("spawn pf1");

        // Start fetch on session 1 and wait until wedged inside nextDrawable().
        assert!(matches!(
            pf1.acquire_async(Duration::ZERO),
            DrawablePoll::Busy
        ));
        {
            let mut e = entered.0.lock().expect("entered");
            while !*e {
                e = entered.1.wait(e).expect("wait entered");
            }
        }

        // Detach session 1 while its worker is STILL wedged in nextDrawable().
        drop(pf1);
        assert!(
            !registry.is_quiescent(layer_addr),
            "per-layer registry must stay non-quiescent while abandoned worker is mid-fetch"
        );

        // Reattaching the SAME layer address MUST refuse sync access (geometry/attach/nextDrawable).
        assert!(
            registry
                .try_acquire_sync(layer_addr, SYNC_QUIESCE_WAIT)
                .is_none(),
            "reattach sync access must be refused while abandoned worker holds same CAMetalLayer"
        );

        // Even a second prefetcher spawned for the same layer address MUST NOT overlap supplier().
        let active_w2 = Arc::clone(&active_calls);
        let max_w2 = Arc::clone(&max_concurrent);
        let token2 = registry.token(layer_addr);
        let pf2 = DrawablePrefetcher::spawn_for_layer(token2, move || {
            let now = active_w2.fetch_add(1, Ordering::SeqCst) + 1;
            max_w2.fetch_max(now, Ordering::SeqCst);
            active_w2.fetch_sub(1, Ordering::SeqCst);
            Some(2u32)
        })
        .expect("spawn pf2");

        assert!(
            matches!(pf2.acquire_async(ASYNC_ACQUIRE_WAIT), DrawablePoll::Busy),
            "reattached prefetcher must return Busy instead of overlapping abandoned worker"
        );
        assert!(
            pf2.invalidate_and_quiesce_guard(SYNC_QUIESCE_WAIT)
                .is_none(),
            "reattached prefetcher quiesce must stay blocked until abandoned worker exits"
        );
        assert_eq!(
            max_concurrent.load(Ordering::SeqCst),
            1,
            "zero concurrent nextDrawable() calls permitted across detach -> reattach"
        );

        // Unblock the abandoned session-1 worker; layer becomes quiescent and session 2 resumes.
        {
            let mut g = release_gate.0.lock().expect("gate");
            *g = true;
            release_gate.1.notify_all();
        }
        let guard = registry
            .try_acquire_sync(layer_addr, Duration::from_millis(200))
            .expect("sync access must succeed once abandoned worker finishes");
        drop(guard);

        assert_eq!(
            pf2.acquire_async(Duration::from_millis(200)),
            DrawablePoll::Ready(2)
        );
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);

        // Dropping pf2 drops the last Arc for `layer_addr` and prunes the registry entry.
        drop(pf2);
        let prune_deadline = Instant::now() + Duration::from_secs(1);
        while registry.tracked_layer_count() != 0 && Instant::now() < prune_deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            registry.tracked_layer_count(),
            0,
            "per-layer registry must automatically prune dead weak entries"
        );
    }

    #[test]
    fn slow_parked_drawable_and_supplier_drop_never_blocks_prefetcher_drop_past_grace() {
        struct GatedDrop {
            gate: Arc<(Mutex<bool>, Condvar)>,
            dropped: Arc<AtomicBool>,
        }

        impl Drop for GatedDrop {
            fn drop(&mut self) {
                let deadline = Instant::now() + Duration::from_secs(2);
                let mut g = self.gate.0.lock().expect("drop gate");
                while !*g {
                    let rem = deadline
                        .checked_duration_since(Instant::now())
                        .expect("GatedDrop gate timed out after 2s");
                    let (next_g, timeout) = self
                        .gate
                        .1
                        .wait_timeout(g, rem)
                        .expect("wait_timeout drop gate");
                    g = next_g;
                    assert!(
                        *g || !timeout.timed_out(),
                        "GatedDrop gate was not opened within 2s"
                    );
                }
                self.dropped.store(true, Ordering::SeqCst);
            }
        }

        let drawable_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let drawable_dropped = Arc::new(AtomicBool::new(false));
        let supplier_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let supplier_dropped = Arc::new(AtomicBool::new(false));

        let supplier_guard = GatedDrop {
            gate: Arc::clone(&supplier_gate),
            dropped: Arc::clone(&supplier_dropped),
        };
        let d_gate_w = Arc::clone(&drawable_gate);
        let d_dropped_w = Arc::clone(&drawable_dropped);

        // Long TTL ensures the parked drawable remains in `st.ready` until `drop(prefetcher)` runs.
        let prefetcher = DrawablePrefetcher::spawn_with_ttl(Duration::from_secs(5), move || {
            let _keep_supplier_guard = &supplier_guard;
            Some(GatedDrop {
                gate: Arc::clone(&d_gate_w),
                dropped: Arc::clone(&d_dropped_w),
            })
        })
        .expect("spawn prefetcher");

        // Kick a fetch and let the drawable park in `st.ready` (simulating a late arrival after a
        // prior `Busy` timeout, right before the editor closes).
        assert!(matches!(
            prefetcher.acquire_async(Duration::ZERO),
            DrawablePoll::Busy
        ));
        let park_deadline = Instant::now() + Duration::from_secs(1);
        while !prefetcher.has_ready() && Instant::now() < park_deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            prefetcher.has_ready(),
            "drawable must be parked in st.ready before Drop"
        );

        // J09: Drop MUST hand the parked drawable (and supplier) off to `worker_loop` instead of
        // dropping `st.ready` on the caller thread, so `drop(prefetcher)` returns within
        // `DROP_JOIN_GRACE` with zero self-deadlock even while BOTH drop gates are still closed.
        let t_drop = Instant::now();
        drop(prefetcher);
        let drop_elapsed = t_drop.elapsed();
        assert!(
            drop_elapsed < Duration::from_millis(50),
            "Drop blocked on parked drawable or slow supplier destructor: {drop_elapsed:?}"
        );
        assert!(
            !drawable_dropped.load(Ordering::SeqCst),
            "parked drawable must still be blocked on worker thread, proving caller did not drop it"
        );
        assert!(!supplier_dropped.load(Ordering::SeqCst));

        // Open both destructor gates and confirm the detached worker completes teardown cleanly.
        {
            let mut g = drawable_gate.0.lock().expect("drawable gate");
            *g = true;
            drawable_gate.1.notify_all();
        }
        {
            let mut g = supplier_gate.0.lock().expect("supplier gate");
            *g = true;
            supplier_gate.1.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while (!drawable_dropped.load(Ordering::SeqCst) || !supplier_dropped.load(Ordering::SeqCst))
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(drawable_dropped.load(Ordering::SeqCst));
        assert!(supplier_dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn j10_late_busy_drawable_auto_expires_without_further_calls() {
        let live = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let seq = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_first = Arc::new(AtomicBool::new(true));

        let live_w = Arc::clone(&live);
        let dropped_w = Arc::clone(&dropped);
        let seq_w = Arc::clone(&seq);
        let entered_w = Arc::clone(&entered);
        let gate_w = Arc::clone(&release_gate);
        let gate_first_w = Arc::clone(&gate_first);

        let prefetcher = DrawablePrefetcher::spawn_with_ttl(Duration::from_millis(20), move || {
            let n = seq_w.fetch_add(1, Ordering::SeqCst) + 1;
            if gate_first_w.swap(false, Ordering::SeqCst) {
                {
                    let mut e = entered_w.0.lock().expect("entered");
                    *e = true;
                    entered_w.1.notify_all();
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                let mut g = gate_w.0.lock().expect("gate");
                while !*g {
                    let rem = deadline
                        .checked_duration_since(Instant::now())
                        .expect("supplier gate timed out after 2s");
                    let (next_g, timeout) =
                        gate_w.1.wait_timeout(g, rem).expect("wait_timeout gate");
                    g = next_g;
                    assert!(
                        *g || !timeout.timed_out(),
                        "supplier gate was not opened within 2s"
                    );
                }
            }
            Some(MockDrawable::new(n, &live_w, &dropped_w))
        })
        .expect("spawn prefetcher");

        // Frame 1 hits a WindowServer stall longer than `ASYNC_ACQUIRE_WAIT` -> returns `Busy`.
        assert!(matches!(
            prefetcher.acquire_async(ASYNC_ACQUIRE_WAIT),
            DrawablePoll::Busy
        ));
        {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut e = entered.0.lock().expect("entered");
            while !*e {
                let rem = deadline
                    .checked_duration_since(Instant::now())
                    .expect("entered timed out");
                let (next_e, _) = entered.1.wait_timeout(e, rem).expect("wait entered");
                e = next_e;
            }
        }

        // Late drawable arrives after the main thread already returned `Busy` and parks in `ready`.
        {
            let mut g = release_gate.0.lock().expect("gate");
            *g = true;
            release_gate.1.notify_all();
        }
        let park_deadline = Instant::now() + Duration::from_secs(1);
        while !prefetcher.has_ready() && Instant::now() < park_deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(prefetcher.has_ready());
        assert_eq!(live.load(Ordering::SeqCst), 1);

        // Main thread makes ZERO further calls (simulating an idle/hidden editor whose host never
        // invokes another frame or visibility callback). Worker MUST auto-expire and drop the
        // unclaimed drawable within the short 20 ms TTL and return to idle sleep.
        let t_expire = Instant::now();
        let expire_deadline = t_expire + Duration::from_millis(500);
        while (live.load(Ordering::SeqCst) != 0 || prefetcher.has_ready())
            && Instant::now() < expire_deadline
        {
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            live.load(Ordering::SeqCst),
            0,
            "unclaimed parked drawable must auto-expire without any further main-thread calls"
        );
        assert!(!prefetcher.has_ready());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert!(
            t_expire.elapsed() < Duration::from_millis(500),
            "parked drawable TTL expiry took {:?}",
            t_expire.elapsed()
        );

        // Worker wakes cleanly from 0-Hz idle sleep when rendering resumes later.
        match prefetcher.acquire_async(Duration::from_millis(200)) {
            DrawablePoll::Ready(d) => {
                assert_eq!(d.seq, 2);
                drop(d);
            }
            other => panic!("expected Ready(seq=2) after TTL expiry, got {other:?}"),
        }
        drop(prefetcher);
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn idle_visibility_loss_releases_parked_drawable_without_another_frame() {
        let live = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let seq = Arc::new(AtomicUsize::new(0));

        let live_w = Arc::clone(&live);
        let dropped_w = Arc::clone(&dropped);
        let seq_w = Arc::clone(&seq);

        let prefetcher = DrawablePrefetcher::spawn(move || {
            let n = seq_w.fetch_add(1, Ordering::SeqCst) + 1;
            Some(MockDrawable::new(n, &live_w, &dropped_w))
        })
        .expect("spawn prefetcher");

        // Simulate an in-flight fetch that landed after a prior Busy return and parked in `ready`.
        assert!(matches!(
            prefetcher.acquire_async(Duration::ZERO),
            DrawablePoll::Busy
        ));
        let deadline = Instant::now() + Duration::from_secs(1);
        while !prefetcher.has_ready() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(prefetcher.has_ready());
        assert_eq!(live.load(Ordering::SeqCst), 1);

        // Visibility loss while idle MUST immediately drop the parked drawable without needing
        // another render submission.
        assert!(prefetcher.on_visibility_changed(false));
        assert!(!prefetcher.has_ready());
        assert_eq!(live.load(Ordering::SeqCst), 0);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);

        // Becoming visible again does not invalidate and cleanly fetches a fresh drawable on demand.
        assert!(!prefetcher.on_visibility_changed(true));
        match prefetcher.acquire_async(Duration::from_millis(200)) {
            DrawablePoll::Ready(d) => {
                assert_eq!(d.seq, 2);
                drop(d);
            }
            other => panic!("expected Ready(seq=2) after visibility restored, got {other:?}"),
        }
        drop(prefetcher);
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn epoch_bump_discards_stale_drawable_without_presenting() {
        let live = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let seq = Arc::new(AtomicUsize::new(0));
        let enter_bar = Arc::new(Barrier::new(2));
        let release_bar = Arc::new(Barrier::new(2));
        let gate_first = Arc::new(AtomicBool::new(true));

        let live_w = Arc::clone(&live);
        let dropped_w = Arc::clone(&dropped);
        let seq_w = Arc::clone(&seq);
        let enter_w = Arc::clone(&enter_bar);
        let release_w = Arc::clone(&release_bar);
        let gate_first_w = Arc::clone(&gate_first);

        let prefetcher = DrawablePrefetcher::spawn(move || {
            let n = seq_w.fetch_add(1, Ordering::SeqCst) + 1;
            if gate_first_w.swap(false, Ordering::SeqCst) {
                enter_w.wait();
                release_w.wait();
            }
            Some(MockDrawable::new(n, &live_w, &dropped_w))
        })
        .expect("spawn prefetcher");

        // Start epoch-1 fetch and wait until worker is inside supplier.
        assert!(matches!(
            prefetcher.acquire_async(Duration::ZERO),
            DrawablePoll::Busy
        ));
        enter_bar.wait();

        // Simulate resize -> epoch bumps to 2 while epoch-1 fetch is still in flight.
        let new_epoch = prefetcher.invalidate();
        assert_eq!(new_epoch, 2);

        // Allow epoch-1 fetch to finish; worker MUST discard seq=1 without storing it in `ready`.
        release_bar.wait();
        let wait_deadline = Instant::now() + Duration::from_secs(1);
        while dropped.load(Ordering::SeqCst) == 0 && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(live.load(Ordering::SeqCst), 0);

        // Next acquisition for epoch 2 receives fresh seq=2, never stale seq=1.
        match prefetcher.acquire_async(Duration::from_millis(200)) {
            DrawablePoll::Ready(d) => {
                assert_eq!(d.seq, 2);
                drop(d);
            }
            other => panic!("expected Ready(seq=2), got {other:?}"),
        }
        drop(prefetcher);
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn empty_result_surfaces_once_for_nil_drawable_escalation() {
        let return_none = Arc::new(AtomicBool::new(true));
        let flag_w = Arc::clone(&return_none);
        let prefetcher = DrawablePrefetcher::spawn(move || {
            if flag_w.load(Ordering::SeqCst) {
                None
            } else {
                Some(42u32)
            }
        })
        .expect("spawn");

        assert_eq!(
            prefetcher.acquire_async(Duration::from_millis(100)),
            DrawablePoll::Empty
        );

        return_none.store(false, Ordering::SeqCst);
        prefetcher.invalidate();
        assert_eq!(
            prefetcher.acquire_async(Duration::from_millis(100)),
            DrawablePoll::Ready(42)
        );
    }

    #[test]
    fn hundred_rapid_resize_detach_close_cycles_leak_zero_drawables() {
        let live = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));

        for cycle in 0..100usize {
            let live_w = Arc::clone(&live);
            let dropped_w = Arc::clone(&dropped);
            let seq = Arc::new(AtomicUsize::new(0));
            let seq_w = Arc::clone(&seq);

            let prefetcher = DrawablePrefetcher::spawn(move || {
                let n = seq_w.fetch_add(1, Ordering::SeqCst);
                Some(MockDrawable::new(n, &live_w, &dropped_w))
            })
            .expect("spawn cycle prefetcher");

            if let DrawablePoll::Ready(d) = prefetcher.acquire_async(Duration::from_millis(20)) {
                drop(d);
            }
            let _ = prefetcher.acquire_async(Duration::ZERO);
            if cycle % 2 == 0 {
                prefetcher.invalidate();
            }
            drop(prefetcher);
        }

        let wait_deadline = Instant::now() + Duration::from_secs(1);
        while live.load(Ordering::SeqCst) != 0 && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            live.load(Ordering::SeqCst),
            0,
            "all drawables across 100 rapid resize/detach/close cycles must be released"
        );
        assert!(dropped.load(Ordering::SeqCst) > 0);
    }
}
