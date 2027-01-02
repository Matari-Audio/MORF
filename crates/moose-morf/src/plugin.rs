#![forbid(unsafe_code)]
//! moose glue for MORF 2 plugin editors: [`Params`] binds controls to moose params (name, range,
//! default and value text come from the param), and [`PluginEditor`] is the whole moose `Editor`.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fmt::Debug;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Condvar, Mutex, TryLockError, mpsc};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use moose_core::editor::{Editor, PluginContext, RawWindowHandle, for_test_params};
use moose_core::local_params::LocalParams;
use moose_core::prefs::{Prefs, PrefsFile};
use moose_core::undo::{History, StatePart, Step};
use moose_params::{ParamFlags, ParamValueKind, Params as MooseParams};
pub use moose_params::{ParamHints, ParamInfo, ParamRange, ParamSnap, ParamUnit};
use morf::{Ui, host::View};
use morf_os::{
    Backdrop, DockOptions, MAX_PLUGIN_WINDOWS, NativeWindow, OpenedWindow, ParentWindow,
    PluginWindowEvent, UserIntent, WakeHandle, WindowCaps, WindowError, WindowId,
    WindowOpenOptions, WindowRefused, WindowRequest, clamp_size_to_bounds,
};

use moose_params::ParamIndex;

use crate::editor::{
    DiagSessionSlot, explicit_tls_diag_session, with_diag_session_slot,
    with_explicit_ui_health_session, with_opt_diag_session,
};
use crate::update_prompt::UpdatePrompt;
use crate::{GpuComputeHandle, MorfEditor, ParamEdit, TypedBridge};

/// A plugin's param enum: the moose-derived `<Params>ParamId` plus a dense [`ParamIndex`].
pub trait Param: ParamIndex + Into<u32> + Debug {
    /// The control id a param-bound widget uses: the variant name.
    fn id(self) -> String {
        format!("{self:?}")
    }
}
impl<P: ParamIndex + Into<u32> + Debug> Param for P {}

struct LocalCommitState {
    running: bool,
    pending: usize,
}

/// Re-entrant, panic-safe local-commit serializer: preserves `impl Fn() + Send + 'static` without
/// self-deadlocking when a `commit` callback synchronously finishes another gesture on the same
/// store, preserving an exact once-per-finished-gesture commit count with zero lost wakeups.
struct LocalCommit {
    state: Mutex<LocalCommitState>,
    callback: Mutex<Box<dyn Fn() + Send>>,
}

impl LocalCommit {
    fn new(commit: impl Fn() + Send + 'static) -> Self {
        Self {
            state: Mutex::new(LocalCommitState {
                running: false,
                pending: 0,
            }),
            callback: Mutex::new(Box::new(commit)),
        }
    }

    fn run(&self) {
        {
            let mut st = lock_unpoison(&self.state);
            st.pending = st.pending.saturating_add(1);
            if st.running {
                return;
            }
            st.running = true;
        }

        // Ensures `running` resets cleanly on panic unwind so subsequent commits are never stuck.
        struct RunningReset<'a> {
            state: &'a Mutex<LocalCommitState>,
            armed: bool,
        }
        impl Drop for RunningReset<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let mut st = lock_unpoison(self.state);
                    st.pending = st.pending.saturating_sub(1);
                    st.running = false;
                }
            }
        }

        let mut reset = RunningReset {
            state: &self.state,
            armed: true,
        };
        let mut first_panic: Option<Box<dyn std::any::Any + Send>> = None;
        loop {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let cb = lock_unpoison(&self.callback);
                (*cb)();
            }));
            if let Err(payload) = res
                && first_panic.is_none()
            {
                first_panic = Some(payload);
            }
            let mut st = lock_unpoison(&self.state);
            st.pending = st.pending.saturating_sub(1);
            if st.pending == 0 {
                st.running = false;
                reset.armed = false;
                break;
            }
        }
        if let Some(payload) = first_panic {
            std::panic::resume_unwind(payload);
        }
    }
}

type DeferredPostRelease = Box<dyn FnOnce() + Send>;

struct HostDeliveryState {
    owner: Option<ThreadId>,
    depth: usize,
    deferred: Vec<DeferredPostRelease>,
}

/// Re-entrant mutual-exclusion gate serializing host `PluginContext` delivery (`Begin -> Set ->
/// End`) across threads for one [`Params`] store while remaining deadlock-free when a host
/// callback re-enters on the same thread.
///
/// Post-delivery actions (`LocalCommit::run`, `History::push`) queued via
/// [`Self::defer_post_release`] execute in FIFO order only after the outermost
/// [`HostDeliveryGuard`] on the current thread releases the gate.
///
/// Lock ordering: ALWAYS acquire `HostDeliveryGate` BEFORE `ParamsCore` (never while holding
/// `ParamsCore`), and run `LocalCommit` / `History` / begin observers only outside the gate.
struct HostDeliveryGate {
    state: Mutex<HostDeliveryState>,
    cv: Condvar,
}

impl HostDeliveryGate {
    fn new() -> Self {
        Self {
            state: Mutex::new(HostDeliveryState {
                owner: None,
                depth: 0,
                deferred: Vec::new(),
            }),
            cv: Condvar::new(),
        }
    }

    fn enter(self: &Arc<Self>) -> HostDeliveryGuard {
        let me = std::thread::current().id();
        let mut st = lock_unpoison(&self.state);
        while let Some(owner) = st.owner {
            if owner == me {
                break;
            }
            st = self
                .cv
                .wait(st)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        st.owner = Some(me);
        st.depth += 1;
        HostDeliveryGuard {
            gate: Arc::clone(self),
        }
    }

    fn defer_post_release(&self, f: DeferredPostRelease) {
        lock_unpoison(&self.state).deferred.push(f);
    }
}

struct HostDeliveryGuard {
    gate: Arc<HostDeliveryGate>,
}

impl Drop for HostDeliveryGuard {
    fn drop(&mut self) {
        let to_run = {
            let mut st = lock_unpoison(&self.gate.state);
            st.depth = st.depth.saturating_sub(1);
            if st.depth == 0 {
                st.owner = None;
                let deferred = std::mem::take(&mut st.deferred);
                self.gate.cv.notify_one();
                deferred
            } else {
                Vec::new()
            }
        };
        let unwinding = std::thread::panicking();
        let mut first_panic: Option<Box<dyn std::any::Any + Send>> = None;
        for f in to_run {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            if let Err(payload) = res
                && !unwinding
                && first_panic.is_none()
            {
                first_panic = Some(payload);
            }
        }
        if let Some(payload) = first_panic {
            std::panic::resume_unwind(payload);
        }
    }
}

/// Where a [`Params`]' edits go.
enum Sink<P> {
    /// Host automation: gestures queue in the [`TypedBridge`] and reach the host's
    /// `PluginContext` (`None` in headless tests: edits stay in the bridge).
    Host {
        ctx: Option<PluginContext>,
        buf: Vec<ParamEdit<P>>,
    },
    /// Plugin state the host never sees (moose `LocalParams`, `Prefs`): each set writes the store,
    /// each finished gesture runs `commit`.
    Local {
        set: Arc<dyn Fn(u32, f64) + Send + Sync>,
        commit: Arc<LocalCommit>,
    },
}

/// A param that the open action moves.
struct Touched<P> {
    p: P,
    name: &'static str,
    before: f64,
    after: f64,
    /// Its host gesture is open.
    held: bool,
    /// Monotonic generation stamped each time `held` transitions `false -> true`, preventing stale
    /// closers from an earlier gesture from closing a later gesture on the same param.
    hold_gen: u64,
}

/// Interior mutable gesture & sink state shared between [`Params`] and its owner-backed
/// [`Params::gesture_closer`] closures.
///
/// Lock discipline:
/// - Strict lock order: `delivery` -> `core` -> `bridge.edits`.
/// - `core` is NEVER held while calling host `PluginContext` callbacks, `Sink::Local::{set,commit}`,
///   `History`, or begin observers.
/// - `delivery` is dropped before invoking `LocalCommit`, `History`, or begin observers.
struct ParamsCore<P> {
    sink: Sink<P>,
    /// The open action, in the order its params were first touched.
    touched: Vec<Touched<P>>,
    next_hold_gen: u64,
    /// Active [`Transaction`] nesting count; while `> 0`, external closers are no-ops and
    /// `touched` stays owned by the transaction until [`Transaction::commit`] or [`Transaction::cancel`].
    transaction_depth: usize,
    /// Per-parameter flag set when an external closer closes a held gesture out from under an
    /// active drag and cleared on the next `begin(p)` / `end(p)` / `cancel()`, preventing a
    /// racing `update(p, ..)` from emitting a post-`End` host `Set`.
    closed_by_closer: Box<[bool]>,
}

type ParamBeginEvent = (u64, usize, Box<dyn FnOnce()>);

thread_local! {
    static PARAM_BEGIN_OBSERVERS: RefCell<Vec<Vec<ParamBeginEvent>>> =
        const { RefCell::new(Vec::new()) };
}

/// Runs `f` while observing every [`Params::begin`] gesture transition (`held: false -> true`)
/// executed on the current thread within `f` outside an active [`Transaction`].
///
/// Each captured gesture delivers `(store_id, param_index, closer)` to `observer` in FIFO order
/// when the scope exits (including on panic unwind), where `closer` immediately closes that
/// gesture if it is still held. Nested scopes isolate their own events and restore the enclosing
/// observer via an RAII [`Drop`] guard (never double-panicking if `observer` panics during unwind).
pub fn with_param_begin_observer<R>(
    observer: &mut dyn FnMut(u64, usize, Box<dyn FnOnce()>),
    f: impl FnOnce() -> R,
) -> R {
    struct ObserverGuard<'a> {
        observer: &'a mut dyn FnMut(u64, usize, Box<dyn FnOnce()>),
        pushed: bool,
    }
    impl Drop for ObserverGuard<'_> {
        fn drop(&mut self) {
            if !self.pushed {
                return;
            }
            let events = PARAM_BEGIN_OBSERVERS
                .try_with(|stack| stack.try_borrow_mut().ok().and_then(|mut s| s.pop()))
                .ok()
                .flatten();
            if let Some(events) = events {
                for (store_id, param_index, closer) in events {
                    if std::thread::panicking() {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            (self.observer)(store_id, param_index, closer);
                        }));
                    } else {
                        (self.observer)(store_id, param_index, closer);
                    }
                }
            }
        }
    }

    let pushed = PARAM_BEGIN_OBSERVERS
        .try_with(|stack| {
            if let Ok(mut s) = stack.try_borrow_mut() {
                s.push(Vec::new());
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    let _guard = ObserverGuard { observer, pushed };
    f()
}

fn emit_param_begin_event(
    store_id: u64,
    param_index: usize,
    make_closer: impl FnOnce() -> Box<dyn FnOnce()>,
) {
    let has_observer = PARAM_BEGIN_OBSERVERS
        .try_with(|stack| stack.try_borrow().is_ok_and(|s| !s.is_empty()))
        .unwrap_or(false);
    if !has_observer {
        return;
    }
    let closer = make_closer();
    let _ = PARAM_BEGIN_OBSERVERS.try_with(|stack| {
        if let Ok(mut s) = stack.try_borrow_mut()
            && let Some(frame) = s.last_mut()
        {
            frame.push((store_id, param_index, closer));
        }
    });
}

fn deliver_flushed_edits<P: Param>(
    core: &Mutex<ParamsCore<P>>,
    ctx: &PluginContext,
    mut edits: Vec<ParamEdit<P>>,
) {
    if edits.is_empty() {
        return;
    }
    for edit in edits.drain(..) {
        match edit {
            ParamEdit::Begin(p) => ctx.begin_edit(p),
            ParamEdit::Set(p, v) => ctx.set_param(p, f64::from(v)),
            ParamEdit::End(p) => ctx.end_edit(p),
        }
    }
    let mut guard = lock_unpoison(core);
    if let Sink::Host { buf, .. } = &mut guard.sink
        && buf.capacity() < edits.capacity()
    {
        *buf = edits;
    }
}

fn flush_core<P: Param>(core: &Mutex<ParamsCore<P>>, bridge: &TypedBridge<P>) {
    let flushed = {
        let mut guard = lock_unpoison(core);
        let Sink::Host {
            ctx: Some(ctx),
            buf,
        } = &mut guard.sink
        else {
            return;
        };
        bridge.drain_edits(buf);
        if buf.is_empty() {
            return;
        }
        (ctx.clone(), std::mem::take(buf))
    };
    deliver_flushed_edits(core, &flushed.0, flushed.1);
}

fn release_param_core<P: Param>(
    core: &Mutex<ParamsCore<P>>,
    bridge: &TypedBridge<P>,
    owner: u64,
    p: P,
) {
    let host_release = {
        let mut guard = lock_unpoison(core);
        match &mut guard.sink {
            Sink::Host {
                ctx: Some(ctx),
                buf,
            } => {
                bridge.drain_edits(buf);
                let pre_flush = std::mem::take(buf);
                let emit_end = bridge.release_edit_holder(p, owner);
                Some((ctx.clone(), pre_flush, emit_end))
            }
            Sink::Host { ctx: None, .. } => {
                bridge.end_edit_owned(p, owner);
                None
            }
            Sink::Local { .. } => None,
        }
    };
    if let Some((ctx, pre_flush, emit_end)) = host_release {
        deliver_flushed_edits(core, &ctx, pre_flush);
        if emit_end {
            ctx.end_edit(p);
        }
    }
}

struct CloserHandle<P: Param> {
    delivery: Arc<HostDeliveryGate>,
    core: Arc<Mutex<ParamsCore<P>>>,
    bridge: TypedBridge<P>,
    history: Option<Arc<Mutex<History>>>,
    owner: u64,
}

impl<P: Param> CloserHandle<P> {
    fn close(&self, p: P, fallback_name: &'static str, expected_gen: Option<u64>) {
        let _delivery = self.delivery.enter();
        let (host_release, finished_action) = {
            let mut guard = lock_unpoison(&self.core);
            if expected_gen.is_none() {
                // Normal `Params::end(p)` concludes the caller's gesture tracking even if an
                // external closer already closed `p`.
                guard.closed_by_closer[p.index()] = false;
            } else if guard.transaction_depth > 0 {
                return;
            }
            let Some(t) = guard
                .touched
                .iter_mut()
                .find(|t| t.p == p && t.held && expected_gen.is_none_or(|g| t.hold_gen == g))
            else {
                return;
            };
            t.held = false;
            if expected_gen.is_some() {
                guard.closed_by_closer[p.index()] = true;
            }

            let host_release = match &mut guard.sink {
                Sink::Host {
                    ctx: Some(ctx),
                    buf,
                } => {
                    self.bridge.drain_edits(buf);
                    let pre_flush = std::mem::take(buf);
                    let emit_end = self.bridge.release_edit_holder(p, self.owner);
                    Some((ctx.clone(), pre_flush, emit_end))
                }
                Sink::Host { ctx: None, .. } => {
                    self.bridge.end_edit_owned(p, self.owner);
                    None
                }
                Sink::Local { .. } => None,
            };

            let finished_action =
                if guard.transaction_depth == 0 && !guard.touched.iter().any(|t| t.held) {
                    let label = guard.touched.first().map_or(fallback_name, |t| t.name);
                    let mut step = Step::new(label);
                    for t in guard.touched.drain(..) {
                        step.param(t.p.into(), t.before, t.after);
                    }
                    let local_commit = match &guard.sink {
                        Sink::Local { commit, .. } => Some(Arc::clone(commit)),
                        Sink::Host { .. } => None,
                    };
                    Some((step, local_commit))
                } else {
                    None
                };

            (host_release, finished_action)
        };

        if let Some((ctx, pre_flush, emit_end)) = host_release {
            deliver_flushed_edits(&self.core, &ctx, pre_flush);
            if emit_end {
                ctx.end_edit(p);
            }
        }

        if let Some((step, local_commit)) = finished_action {
            let history = self.history.clone();
            self.delivery.defer_post_release(Box::new(move || {
                if let Some(commit) = local_commit {
                    commit.run();
                }
                if let Some(history) = history {
                    lock_unpoison(&history).push(step);
                }
            }));
        }
    }
}

/// Monotonic non-zero owner ID generator so sibling [`Params`] instances sharing one
/// [`TypedBridge`] hold independent gesture claims per parameter.
static NEXT_PARAMS_GESTURE_OWNER: AtomicU64 = AtomicU64::new(1);

#[inline]
fn bump_param_action_epoch() {
    crate::ui_health::record_editor_action_ack();
}

fn next_gesture_owner() -> u64 {
    NEXT_PARAMS_GESTURE_OWNER
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
            cur.checked_add(1)
        })
        .expect("Params store_id space exhausted (u64::MAX)")
}

/// Param-bound control state. Reads the store's values and sends each UI change either to the
/// host as a complete `begin → set → end` gesture through the [`TypedBridge`] ([`Params::new`]),
/// or straight into a host-invisible store ([`Params::local`]). Kit bindings work on both.
///
/// Gestures that overlap are one action, and so is a [`Transaction`]. With a [`History`]
/// ([`Params::with_history`]) each finished action is one undo step.
pub struct Params<P: Param> {
    store: Arc<dyn moose_params::Params>,
    infos: Vec<ParamInfo>,
    bridge: TypedBridge<P>,
    gesture_owner: u64,
    is_local: bool,
    delivery: Arc<HostDeliveryGate>,
    core: Arc<Mutex<ParamsCore<P>>>,
    history: Option<Arc<Mutex<History>>>,
    /// Each param's interned [`Param::id`], made on first use.
    ids: Box<[std::sync::OnceLock<morf::Id>]>,
    /// Cached index into `infos` per param (O(1) lookup after first touch).
    info_idx: Box<[std::sync::OnceLock<Option<usize>>]>,
    /// Cached widest formatted text sample per param (probed once on first use).
    widest_texts: Box<[std::sync::OnceLock<String>]>,
    /// Cached normalized resting detents per param (0-alloc borrow on every subsequent frame).
    detents: Box<[std::sync::OnceLock<Box<[f32]>>]>,
}

impl<P: Param> Debug for Params<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Params")
            .field("params", &self.infos.len())
            .field("local", &self.is_local())
            .finish()
    }
}

impl<P: Param> Params<P> {
    /// Host params: every gesture becomes host automation.
    #[must_use]
    pub fn new(
        store: Arc<dyn moose_params::Params>,
        bridge: TypedBridge<P>,
        ctx: Option<PluginContext>,
    ) -> Self {
        Self {
            infos: store.param_infos(),
            store,
            bridge,
            gesture_owner: next_gesture_owner(),
            is_local: false,
            delivery: Arc::new(HostDeliveryGate::new()),
            core: Arc::new(Mutex::new(ParamsCore {
                sink: Sink::Host {
                    ctx,
                    buf: Vec::new(),
                },
                touched: Vec::new(),
                next_hold_gen: 1,
                transaction_depth: 0,
                closed_by_closer: vec![false; P::COUNT].into_boxed_slice(),
            })),
            history: None,
            ids: Self::no_locks(),
            info_idx: Self::no_locks(),
            widest_texts: Self::no_locks(),
            detents: Self::no_locks(),
        }
    }

    /// Plugin-state params (a project's `LocalParams`, or `Prefs::store`): no host gestures; each
    /// change writes `store` (bumping its revision) and `commit` runs once per finished gesture,
    /// e.g. `host.mark_dirty()` or `prefs.save()`. [`Self::bridge`] is a private bridge that
    /// never carries edits.
    #[must_use]
    pub fn local<S: moose_params::Params + 'static>(
        store: &LocalParams<S>,
        commit: impl Fn() + Send + 'static,
    ) -> Self {
        let params: Arc<dyn moose_params::Params> = store.params().clone();
        let writer = store.clone();
        let sink = Sink::Local {
            set: Arc::new(move |id, norm| writer.set_normalized(id, norm)),
            commit: Arc::new(LocalCommit::new(commit)),
        };
        Self {
            infos: params.param_infos(),
            store: params,
            bridge: TypedBridge::new(0),
            gesture_owner: next_gesture_owner(),
            is_local: true,
            delivery: Arc::new(HostDeliveryGate::new()),
            core: Arc::new(Mutex::new(ParamsCore {
                sink,
                touched: Vec::new(),
                next_hold_gen: 1,
                transaction_depth: 0,
                closed_by_closer: vec![false; P::COUNT].into_boxed_slice(),
            })),
            history: None,
            ids: Self::no_locks(),
            info_idx: Self::no_locks(),
            widest_texts: Self::no_locks(),
            detents: Self::no_locks(),
        }
    }

    /// Records each finished action in `history`. Keep the history with the plugin's params to
    /// have it outlive the editor window.
    ///
    /// # Re-entrancy
    /// [`StatePart::swap`] invoked during [`History::undo`] / [`History::redo`] replay runs while
    /// `history`'s mutex is locked; implementations must not synchronously invoke
    /// [`Self::gesture_closer`] (or [`Self::end`]) on a [`Params`] store sharing that same
    /// `history`.
    #[must_use]
    pub fn with_history(mut self, history: Arc<Mutex<History>>) -> Self {
        self.history = Some(history);
        self
    }

    fn no_locks<T>() -> Box<[std::sync::OnceLock<T>]> {
        (0..P::COUNT).map(|_| std::sync::OnceLock::new()).collect()
    }
    /// Stable monotonic non-zero identity of this [`Params`] store.
    ///
    /// Never changes when [`Params`] is moved in memory and is never reused after drop.
    #[must_use]
    pub const fn store_id(&self) -> u64 {
        self.gesture_owner
    }
    /// Returns an owned, thread-safe closer that immediately closes `p`'s currently held gesture
    /// on this [`Params`] instance.
    ///
    /// If `p` is not currently held (or a [`Transaction`] is active), returns a pure no-op closure
    /// that will never affect future gestures on `p`. Invoking the returned closure is idempotent
    /// (a no-op if `p` was already closed via [`Self::end`], [`Self::cancel`],
    /// [`Self::cancel_all_active_edits`], or [`Drop`]), safe to call from any thread and after
    /// moving this [`Params`] in memory, and commits local stores / records an undo step when `p`
    /// was the last held parameter of the action.
    ///
    /// # Re-entrancy
    /// Must not be invoked synchronously from inside a [`StatePart::swap`] callback running under
    /// [`History::undo`] / [`History::redo`] on a store sharing the same [`History`].
    pub fn gesture_closer(&self, p: P) -> Box<dyn FnOnce() + Send>
    where
        P: Send,
    {
        let expected_gen = {
            let guard = lock_unpoison(&self.core);
            if guard.transaction_depth > 0 {
                return Box::new(|| {});
            }
            guard
                .touched
                .iter()
                .find(|t| t.p == p && t.held)
                .map(|t| t.hold_gen)
        };
        let Some(hold_gen) = expected_gen else {
            return Box::new(|| {});
        };
        let handle = self.closer_handle();
        let name = self.name(p);
        Box::new(move || handle.close(p, name, Some(hold_gen)))
    }
    fn closer_handle(&self) -> CloserHandle<P> {
        CloserHandle {
            delivery: Arc::clone(&self.delivery),
            core: Arc::clone(&self.core),
            bridge: self.bridge.clone(),
            history: self.history.clone(),
            owner: self.gesture_owner,
        }
    }
    fn observer_closer_for_gen(&self, p: P, hold_gen: u64) -> Box<dyn FnOnce()> {
        let handle = self.closer_handle();
        let name = self.name(p);
        Box::new(move || handle.close(p, name, Some(hold_gen)))
    }
    /// `p`'s control id ([`Param::id`]) as an interned [`morf::Id`]: formatted once per param, then a copy.
    #[must_use]
    pub fn id(&self, p: P) -> morf::Id {
        *self.ids[p.index()].get_or_init(|| morf::Id::from(p.id()))
    }
    /// Whether edits go to a local store rather than the host.
    #[must_use]
    pub const fn is_local(&self) -> bool {
        self.is_local
    }
    #[must_use]
    pub const fn bridge(&self) -> &TypedBridge<P> {
        &self.bridge
    }
    /// Static descriptor for `p`, if present in the parameter store.
    #[must_use]
    pub fn info(&self, p: P) -> Option<&ParamInfo> {
        let idx = *self.info_idx[p.index()].get_or_init(|| {
            let id = p.into();
            self.infos.iter().position(|i| i.id == id)
        });
        idx.and_then(|i| self.infos.get(i))
    }
    /// Optional UI and interaction hints (description, resting detents, coarse snap grid) for `p`.
    #[must_use]
    pub fn hints(&self, p: P) -> ParamHints {
        self.store.param_hints(p.into())
    }
    /// Whether `p`'s plain range crosses zero symmetrically (`min < 0 && max > 0` with `0.0` at
    /// normalized center `0.5`). Asymmetric signed ranges (e.g. `-60..=+12 dB`) and skewed ranges
    /// return `false` so controls do not sweep from a bogus `0.5` midpoint.
    #[must_use]
    pub fn bipolar(&self, p: P) -> bool {
        self.info(p).is_some_and(|i| {
            i.range.min() < 0.0
                && i.range.max() > 0.0
                && (i.range.normalize(0.0) - 0.5).abs() <= 1e-4
        })
    }
    /// Formats an arbitrary normalized `0..=1` position for `p` without mutating the store.
    #[must_use]
    pub fn format_at(&self, p: P, norm: f64) -> String {
        let Some(info) = self.info(p) else {
            return String::new();
        };
        let n = if norm.is_finite() {
            norm.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let plain = info.range.denormalize(n);
        self.store.format_value(p.into(), plain).unwrap_or_default()
    }
    /// Lazily cached widest representative formatted text for `p` (computed once per param: probes
    /// every discrete step when `0 < steps <= 64`, otherwise `[0.0, 1.0, default, 0.5]`).
    #[must_use]
    pub fn widest_text(&self, p: P) -> &str {
        self.widest_texts[p.index()]
            .get_or_init(|| {
                if self.info(p).is_none() {
                    return String::new();
                }
                let mut widest = String::new();
                let mut widest_chars = 0usize;
                let mut consider = |norm: f64| {
                    let s = self.format_at(p, norm);
                    let len = s.chars().count();
                    if len > widest_chars {
                        widest_chars = len;
                        widest = s;
                    }
                };
                let steps = self.step_count(p);
                if steps > 0 && steps <= 64 {
                    for i in 0..=steps {
                        consider(i as f64 / steps as f64);
                    }
                } else {
                    consider(0.0);
                    consider(1.0);
                    let def = self.default_norm(p);
                    if def.is_finite() {
                        consider(def);
                    }
                    consider(0.5);
                }
                widest
            })
            .as_str()
    }
    /// Lazily caches and borrows `p`'s normalized resting detent slice so idle frames allocate
    /// zero heap memory.
    #[must_use]
    pub fn cached_detents(&self, p: P, compute: impl FnOnce() -> Vec<f32>) -> &[f32] {
        self.detents[p.index()]
            .get_or_init(|| compute().into_boxed_slice())
            .as_ref()
    }
    /// The host's normalized value.
    #[must_use]
    pub fn norm(&self, p: P) -> f64 {
        self.store.get_normalized(p.into()).unwrap_or(0.0)
    }
    /// A bool param's state.
    #[must_use]
    pub fn on(&self, p: P) -> bool {
        self.norm(p) >= 0.5
    }
    /// Discrete positions past the first; 0 for a continuous param.
    #[must_use]
    pub fn step_count(&self, p: P) -> usize {
        self.info(p)
            .and_then(|i| i.range.step_count())
            .map_or(0, |n| n.get() as usize)
    }
    #[must_use]
    pub fn name(&self, p: P) -> &'static str {
        self.info(p).map_or("", |i| i.name)
    }
    /// The default, normalized.
    #[must_use]
    pub fn default_norm(&self, p: P) -> f64 {
        self.info(p)
            .map_or(0.0, |i| i.range.normalize(i.default_plain))
    }
    /// The value as the param formats it, unit included.
    #[must_use]
    pub fn text(&self, p: P) -> String {
        let id = p.into();
        self.store
            .get_plain(id)
            .and_then(|v| self.store.format_value(id, v))
            .unwrap_or_default()
    }

    /// The normalized value typed `text` stands for, read as the param shows it.
    #[must_use]
    pub fn parse(&self, p: P, text: &str) -> Option<f64> {
        let id = p.into();
        let plain = self.store.parse_value(id, text)?;
        self.info(p).map(|i| i.range.normalize(plain))
    }

    fn host_ctx(&self) -> Option<PluginContext> {
        let guard = lock_unpoison(&self.core);
        match &guard.sink {
            Sink::Host { ctx: Some(ctx), .. } => Some(ctx.clone()),
            _ => None,
        }
    }

    /// Forwards queued gesture edits to the host, if one is attached.
    pub fn flush(&mut self) {
        let _delivery = self.delivery.enter();
        flush_core(&self.core, &self.bridge);
    }

    /// Opens a gesture on `p` (a host `begin_edit`; nothing for local params).
    pub fn begin(&self, p: P) {
        bump_param_action_epoch();
        let before = self.norm(p);
        let name = self.name(p);
        let (hold_gen, in_transaction) = {
            let _delivery = self.delivery.enter();
            let (hold_gen, was_existing, in_transaction, host_begin) = {
                let mut guard = lock_unpoison(&self.core);
                let hold_gen = guard.next_hold_gen;
                let next_gen = hold_gen
                    .checked_add(1)
                    .expect("Params hold_gen space exhausted (u64::MAX)");
                let was_existing = match guard.touched.iter_mut().find(|t| t.p == p) {
                    Some(t) if t.held => return,
                    Some(t) => {
                        t.held = true;
                        t.hold_gen = hold_gen;
                        true
                    }
                    None => {
                        guard.touched.push(Touched {
                            p,
                            name,
                            before,
                            after: before,
                            held: true,
                            hold_gen,
                        });
                        false
                    }
                };
                guard.next_hold_gen = next_gen;
                guard.closed_by_closer[p.index()] = false;
                let in_transaction = guard.transaction_depth > 0;
                let host_begin = match &mut guard.sink {
                    Sink::Host {
                        ctx: Some(ctx),
                        buf,
                    } => {
                        self.bridge.drain_edits(buf);
                        let pre_flush = std::mem::take(buf);
                        let emit_begin = self.bridge.acquire_edit_holder(p, self.gesture_owner);
                        Some((ctx.clone(), pre_flush, emit_begin, true))
                    }
                    Sink::Host { ctx: None, .. } => {
                        self.bridge.begin_edit_owned(p, self.gesture_owner);
                        None
                    }
                    Sink::Local { .. } => None,
                };
                (hold_gen, was_existing, in_transaction, host_begin)
            };
            if let Some((ctx, pre_flush, emit_begin, bridge_claimed)) = host_begin {
                // Roll back `touched` and this owner's bridge holder claim if a host callback
                // panics before `begin_edit` returns — including during `pre_flush` when a
                // sibling editor already held the param (`emit_begin == false`).
                struct BeginRollback<'a, P: Param> {
                    core: &'a Mutex<ParamsCore<P>>,
                    bridge: &'a TypedBridge<P>,
                    owner: u64,
                    p: P,
                    hold_gen: u64,
                    was_existing: bool,
                    bridge_claimed: bool,
                    armed: bool,
                }
                impl<P: Param> Drop for BeginRollback<'_, P> {
                    fn drop(&mut self) {
                        if !self.armed {
                            return;
                        }
                        let mut guard = lock_unpoison(self.core);
                        if self.bridge_claimed {
                            let _ = self.bridge.release_edit_holder(self.p, self.owner);
                        }
                        if let Some(pos) = guard
                            .touched
                            .iter()
                            .position(|t| t.p == self.p && t.hold_gen == self.hold_gen)
                        {
                            if self.was_existing {
                                guard.touched[pos].held = false;
                            } else {
                                guard.touched.remove(pos);
                            }
                        }
                    }
                }

                let mut rollback = BeginRollback {
                    core: &self.core,
                    bridge: &self.bridge,
                    owner: self.gesture_owner,
                    p,
                    hold_gen,
                    was_existing,
                    bridge_claimed,
                    armed: true,
                };
                deliver_flushed_edits(&self.core, &ctx, pre_flush);
                if emit_begin {
                    ctx.begin_edit(p);
                }
                rollback.armed = false;
            }
            (hold_gen, in_transaction)
        };
        if !in_transaction {
            emit_param_begin_event(self.gesture_owner, p.index(), || {
                self.observer_closer_for_gen(p, hold_gen)
            });
        }
    }

    /// Moves `p` to `norm` inside an open gesture. Compared with the host's current value, so a
    /// move back to the last value sent still reaches the host after automation moved the param.
    pub fn update(&self, p: P, norm: f64) {
        if !norm.is_finite() {
            return;
        }
        bump_param_action_epoch();
        let norm = norm.clamp(0.0, 1.0);
        let _delivery = self.delivery.enter();
        self.write_inner(p, norm, true);
    }

    fn write(&self, p: P, norm: f64) {
        self.write_inner(p, norm, false);
    }

    fn write_inner(&self, p: P, norm: f64, record_after: bool) {
        enum WriteTarget<P> {
            Local(Arc<dyn Fn(u32, f64) + Send + Sync>),
            HostCtx(PluginContext, Vec<ParamEdit<P>>),
            BridgeOnly,
        }
        let target = {
            let mut guard = lock_unpoison(&self.core);
            if record_after && guard.closed_by_closer[p.index()] {
                return;
            }
            match &mut guard.sink {
                Sink::Local { set, .. } => {
                    let set = Arc::clone(set);
                    if record_after && let Some(t) = guard.touched.iter_mut().find(|t| t.p == p) {
                        t.after = norm;
                    }
                    WriteTarget::Local(set)
                }
                Sink::Host {
                    ctx: Some(ctx),
                    buf,
                } => {
                    self.bridge.drain_edits(buf);
                    WriteTarget::HostCtx(ctx.clone(), std::mem::take(buf))
                }
                Sink::Host { ctx: None, .. } => {
                    if record_after && let Some(t) = guard.touched.iter_mut().find(|t| t.p == p) {
                        t.after = norm;
                    }
                    WriteTarget::BridgeOnly
                }
            }
        };
        match target {
            WriteTarget::Local(set) => set(p.into(), norm),
            WriteTarget::HostCtx(ctx, pre_flush) => {
                deliver_flushed_edits(&self.core, &ctx, pre_flush);
                if record_after {
                    let mut guard = lock_unpoison(&self.core);
                    if guard.closed_by_closer[p.index()] {
                        return;
                    }
                    if let Some(t) = guard.touched.iter_mut().find(|t| t.p == p) {
                        t.after = norm;
                    }
                }
                let now = self.norm(p);
                self.bridge.set_from_host(p, norm as f32);
                if now.to_bits() != norm.to_bits() {
                    ctx.set_param(p, norm);
                }
            }
            WriteTarget::BridgeOnly => {
                let now = self.norm(p);
                self.bridge.set_from_host(p, now as f32);
                self.bridge.set_param(p, norm as f32);
            }
        }
    }

    fn release(&self, p: P) {
        release_param_core(&self.core, &self.bridge, self.gesture_owner, p);
    }

    /// Closes the gesture on `p` (a host `end_edit`). The last open gesture ends the action: the
    /// commit for local params, and an undo step.
    pub fn end(&self, p: P) {
        bump_param_action_epoch();
        let name = self.name(p);
        self.closer_handle().close(p, name, None);
    }

    /// One whole gesture: begin, set, end.
    pub fn set(&self, p: P, norm: f64) {
        self.begin(p);
        self.update(p, norm);
        self.end(p);
    }

    /// Returns `true` if any parameter edit gesture is still held open.
    #[must_use]
    pub fn has_active_edits(&self) -> bool {
        lock_unpoison(&self.core).touched.iter().any(|t| t.held)
    }

    /// Closes every open gesture and keeps the values.
    pub fn finish(&mut self) {
        loop {
            let next = lock_unpoison(&self.core)
                .touched
                .iter()
                .find(|t| t.held)
                .map(|t| t.p);
            let Some(p) = next else { break };
            self.end(p);
        }
    }

    /// Releases every open or orphaned gesture owned by this [`Params`] instance without reverting
    /// current values and clears any residual touched-gesture state so undo/local commits cannot
    /// stay permanently jammed, while leaving any sibling editor's gestures on a shared bridge
    /// untouched.
    ///
    /// Called automatically on [`Drop`] (editor close/teardown) and safe to call on frame cleanup.
    pub fn cancel_all_active_edits(&mut self) {
        let _delivery = self.delivery.enter();
        let held_params: Vec<P> = {
            let mut guard = lock_unpoison(&self.core);
            guard.closed_by_closer.fill(false);
            guard
                .touched
                .drain(..)
                .rev()
                .filter_map(|t| t.held.then_some(t.p))
                .collect()
        };
        for p in held_params {
            self.release(p);
        }
        flush_core(&self.core, &self.bridge);
    }

    /// Takes the open action back, e.g. from [`View::cancel`]: its params return to their start
    /// values, its gestures end, and no undo step is left. Scoped strictly to gestures owned by
    /// this [`Params`] instance so sibling editors sharing a bridge are never disturbed.
    pub fn cancel(&mut self) {
        let _delivery = self.delivery.enter();
        let entries: Vec<(P, f64, bool)> = {
            let mut guard = lock_unpoison(&self.core);
            guard.closed_by_closer.fill(false);
            guard
                .touched
                .drain(..)
                .rev()
                .map(|t| (t.p, t.before, t.held))
                .collect()
        };
        for (p, before, was_held) in entries {
            self.write(p, before);
            if was_held {
                self.release(p);
            }
        }
        flush_core(&self.core, &self.bridge);
    }

    /// Starts one action that changes several things at once. Gestures that are still open finish
    /// first.
    pub fn transaction(&mut self, label: impl Into<Cow<'static, str>>) -> Transaction<'_, P> {
        self.finish();
        let label = label.into();
        {
            let _delivery = self.delivery.enter();
            if let Some(ctx) = self.host_ctx() {
                ctx.begin_group_named(&label);
            }
            lock_unpoison(&self.core).transaction_depth += 1;
        }
        Transaction {
            params: self,
            step: Some(Step::new(label)),
        }
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.history
            .as_ref()
            .is_some_and(|history| lock_unpoison(history).can_undo())
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.history
            .as_ref()
            .is_some_and(|history| lock_unpoison(history).can_redo())
    }

    /// Takes the last action back; the host sees one group of edits. An action that is still
    /// open is what gets taken back.
    pub fn undo(&mut self) -> bool {
        if lock_unpoison(&self.core).touched.is_empty() {
            self.replay("Undo", History::undo)
        } else {
            self.cancel();
            true
        }
    }

    /// Does the action again that was undone last.
    pub fn redo(&mut self) -> bool {
        self.cancel();
        self.replay("Redo", History::redo)
    }

    fn replay(
        &self,
        label: &str,
        step: impl FnOnce(&mut History) -> Option<Vec<(u32, f64)>>,
    ) -> bool {
        let Some(values) = self
            .history
            .as_ref()
            .and_then(|history| step(&mut lock_unpoison(history)))
        else {
            return false;
        };
        enum ReplayTarget {
            HostCtx(PluginContext),
            BridgeOnly,
            Local {
                set: Arc<dyn Fn(u32, f64) + Send + Sync>,
                commit: Arc<LocalCommit>,
            },
        }
        let _delivery = self.delivery.enter();
        let target = {
            let guard = lock_unpoison(&self.core);
            match &guard.sink {
                Sink::Host { ctx: Some(ctx), .. } => ReplayTarget::HostCtx(ctx.clone()),
                Sink::Host { ctx: None, .. } => ReplayTarget::BridgeOnly,
                Sink::Local { set, commit } => ReplayTarget::Local {
                    set: Arc::clone(set),
                    commit: Arc::clone(commit),
                },
            }
        };
        match target {
            ReplayTarget::HostCtx(ctx) => {
                ctx.begin_group_named(label);
                for (id, norm) in values {
                    self.store.set_normalized(id, norm);
                    ctx.automate(id, norm);
                }
                ctx.end_group_named(label);
                ctx.mark_dirty();
            }
            ReplayTarget::BridgeOnly => {
                for (id, norm) in values {
                    self.store.set_normalized(id, norm);
                }
            }
            ReplayTarget::Local { set, commit } => {
                for (id, norm) in values {
                    set(id, norm);
                }
                self.delivery.defer_post_release(Box::new(move || {
                    commit.run();
                }));
            }
        }
        true
    }
}

impl<P: Param> Drop for Params<P> {
    fn drop(&mut self) {
        self.cancel_all_active_edits();
    }
}

/// One action over several params and other state: one group of host edits and one undo step.
/// Nothing is kept unless [`Self::commit`] runs: a drop is a cancel.
#[must_use = "dropping a transaction takes its changes back"]
pub struct Transaction<'a, P: Param> {
    params: &'a mut Params<P>,
    /// The state parts; `None` once it is over.
    step: Option<Step>,
}

impl<P: Param> Debug for Transaction<'_, P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("step", &self.step)
            .finish_non_exhaustive()
    }
}

impl<P: Param> Transaction<'_, P> {
    /// Sets `p` to a plain value.
    pub fn set(&mut self, p: P, plain: f64) {
        let norm = self.params.info(p).map(|i| i.range.normalize(plain));
        if let Some(norm) = norm {
            self.set_norm(p, norm);
        }
    }

    /// Sets `p` to a normalized value.
    pub fn set_norm(&mut self, p: P, norm: f64) {
        self.params.begin(p);
        self.params.update(p, norm);
    }

    /// Swaps the state that `part` holds in. `false`: the state refused, and nothing changed.
    pub fn state(&mut self, mut part: Box<dyn StatePart>) -> bool {
        let swapped = part.swap();
        if swapped && let Some(step) = &mut self.step {
            step.part(part);
        }
        swapped
    }

    /// Keeps the changes as one undo step.
    pub fn commit(mut self) {
        let Some(mut step) = self.step.take() else {
            return;
        };
        let has_state_parts = !step.is_empty();
        let _delivery = self.params.delivery.enter();
        let (to_release, local_commit) = {
            let mut guard = lock_unpoison(&self.params.core);
            let mut to_release = Vec::new();
            for t in guard.touched.drain(..) {
                if t.held {
                    to_release.push(t.p);
                }
                step.param(t.p.into(), t.before, t.after);
            }
            guard.transaction_depth = guard.transaction_depth.saturating_sub(1);
            let local_commit = match &guard.sink {
                Sink::Local { commit, .. } => Some(Arc::clone(commit)),
                Sink::Host { .. } => None,
            };
            (to_release, local_commit)
        };
        for p in to_release {
            self.params.release(p);
        }
        if let Some(ctx) = self.params.host_ctx() {
            ctx.end_group_named(step.label());
            if has_state_parts {
                ctx.mark_dirty();
            }
        }
        let history = self.params.history.clone();
        self.params.delivery.defer_post_release(Box::new(move || {
            if let Some(commit) = local_commit {
                commit.run();
            }
            if let Some(history) = history {
                lock_unpoison(&history).push(step);
            }
        }));
    }

    /// Puts the start values back.
    pub fn cancel(self) {
        drop(self);
    }
}

impl<P: Param> Drop for Transaction<'_, P> {
    fn drop(&mut self) {
        let Some(mut step) = self.step.take() else {
            return;
        };
        let _delivery = self.params.delivery.enter();
        self.params.cancel();
        {
            let mut guard = lock_unpoison(&self.params.core);
            guard.transaction_depth = guard.transaction_depth.saturating_sub(1);
        }
        let _ = step.swap_parts(true);
        if let Some(ctx) = self.params.host_ctx() {
            ctx.end_group_named(step.label());
        }
    }
}

/// A host parent handle as the native window takes it; `None` for kinds MORF cannot embed in.
#[must_use]
pub fn parent_window(parent: RawWindowHandle) -> Option<ParentWindow> {
    Some(match parent {
        RawWindowHandle::X11(xid) => ParentWindow::X11(xid as u32), // XIDs are 29-bit.
        RawWindowHandle::Win32(hwnd) => ParentWindow::from_win32_hwnd(hwnd),
        RawWindowHandle::AppKit(view) => ParentWindow::from_ns_view(view),
        RawWindowHandle::WaylandSurface { display, surface } => {
            ParentWindow::from_wl_display_and_surface(display, surface)
        }
        _ => return None,
    })
}

fn pack_size(w: u32, h: u32) -> u64 {
    (u64::from(w) << 32) | u64::from(h)
}
fn unpack_size(v: u64) -> Option<(u32, u32)> {
    (v != 0).then_some(((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32))
}
pub(crate) fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
pub(crate) fn phys_size(size: (u32, u32), scale: f64) -> (u32, u32) {
    (
        ((f64::from(size.0) * scale).round().max(1.0)) as u32,
        ((f64::from(size.1) * scale).round().max(1.0)) as u32,
    )
}

#[derive(Debug)]
struct DynamicBoundsState {
    base_min: AtomicU64,
    min_override: AtomicU64,
    user_scale_bits: AtomicU32,
    revision: AtomicU32,
}

/// Lock-free handle (`Clone + Default + Send + Sync + 'static`) keeping [`PluginEditor`]'s
/// [`Editor::min_size`] and runtime `user_scale_override` synchronized across audio/UI/host threads.
#[derive(Clone, Debug)]
pub struct EditorBoundsHandle(Arc<DynamicBoundsState>);

impl Default for EditorBoundsHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorBoundsHandle {
    /// Creates a handle with base minimum `(1, 1)` and no scale override.
    #[must_use]
    pub fn new() -> Self {
        Self::with_min_size((1, 1))
    }

    /// Creates a handle initialized with `min` logical points as its `1.0x` base minimum size.
    #[must_use]
    pub fn with_min_size(min: (u32, u32)) -> Self {
        let clamped = (min.0.max(1), min.1.max(1));
        Self(Arc::new(DynamicBoundsState {
            base_min: AtomicU64::new(pack_size(clamped.0, clamped.1)),
            min_override: AtomicU64::new(0),
            user_scale_bits: AtomicU32::new(0),
            revision: AtomicU32::new(1),
        }))
    }

    /// Updates the `1.0x` base minimum logical `(width, height)`.
    pub fn set_base_min_size(&self, min: (u32, u32)) {
        let clamped = (min.0.max(1), min.1.max(1));
        let packed = pack_size(clamped.0, clamped.1);
        if self.0.base_min.swap(packed, Ordering::AcqRel) != packed {
            self.0.revision.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Current `1.0x` base minimum logical `(width, height)`.
    #[must_use]
    pub fn base_min_size(&self) -> (u32, u32) {
        unpack_size(self.0.base_min.load(Ordering::Acquire)).unwrap_or((1, 1))
    }

    /// Sets or clears an explicit already-scaled minimum logical `(width, height)` override.
    pub fn set_min_size_override(&self, min: Option<(u32, u32)>) {
        let packed = min.map_or(0, |(w, h)| pack_size(w.max(1), h.max(1)));
        if self.0.min_override.swap(packed, Ordering::AcqRel) != packed {
            self.0.revision.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Current explicit minimum logical `(width, height)` override, if any.
    #[must_use]
    pub fn min_size_override(&self) -> Option<(u32, u32)> {
        unpack_size(self.0.min_override.load(Ordering::Acquire))
    }

    /// Sets or clears (`None` = Auto) the runtime UI scale factor (`[0.25, 4.0]`), atomically
    /// updating [`Self::effective_min_size`] for host `Editor::min_size()` queries.
    pub fn set_user_scale_override(&self, scale: Option<f32>) {
        let bits = scale
            .filter(|s| s.is_finite() && *s > 0.0)
            .map_or(0, |s| s.clamp(0.25, 4.0).to_bits());
        if self.0.user_scale_bits.swap(bits, Ordering::AcqRel) != bits {
            self.0.revision.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Current runtime UI scale override (`None` = Auto).
    #[must_use]
    pub fn user_scale_override(&self) -> Option<f32> {
        let bits = self.0.user_scale_bits.load(Ordering::Acquire);
        (bits != 0)
            .then(|| f32::from_bits(bits))
            .filter(|s| s.is_finite() && *s > 0.0)
    }

    /// Effective minimum logical `(width, height)` incorporating `min_size_override` or
    /// `ceil(base_min * user_scale_override)`.
    #[must_use]
    pub fn effective_min_size(&self) -> (u32, u32) {
        if let Some(ov) = self.min_size_override() {
            return ov;
        }
        let base = self.base_min_size();
        if let Some(s) = self.user_scale_override() {
            let sf = f64::from(s);
            (
                (f64::from(base.0) * sf).ceil().max(1.0) as u32,
                (f64::from(base.1) * sf).ceil().max(1.0) as u32,
            )
        } else {
            base
        }
    }

    pub(crate) fn revision(&self) -> u32 {
        self.0.revision.load(Ordering::Acquire)
    }
}

pub(crate) struct DynView {
    inner: Box<dyn View>,
    fallback_bounds: Option<morf::HostBounds>,
    suppress_host_bounds: bool,
    host_resize: Option<Box<dyn FnMut(u32, u32) -> bool>>,
    updates: Option<UpdatePrompt>,
}

impl DynView {
    fn plain(inner: Box<dyn View>) -> Self {
        Self {
            inner,
            fallback_bounds: None,
            suppress_host_bounds: false,
            host_resize: None,
            updates: None,
        }
    }
}

impl View for DynView {
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        let root = self.inner.build(ui);
        match &mut self.updates {
            Some(updates) => updates.over(ui, root),
            None => root,
        }
    }
    fn changed(&mut self) -> bool {
        // Both, always: a view may do its polling in `changed`.
        let update = self.updates.as_ref().is_some_and(UpdatePrompt::changed);
        self.inner.changed() || update
    }
    fn host_bounds(&self) -> Option<morf::HostBounds> {
        if self.suppress_host_bounds {
            None
        } else {
            self.inner.host_bounds().or(self.fallback_bounds)
        }
    }
    fn request_resize(&mut self, w: u32, h: u32) -> bool {
        if self.inner.request_resize(w, h) {
            return true;
        }
        if let Some(cb) = self.host_resize.as_mut() {
            return cb(w, h);
        }
        false
    }
    fn still(&self, ui: &Ui) -> bool {
        self.inner.still(ui) && !self.updates.as_ref().is_some_and(UpdatePrompt::changed)
    }
    crate::delegate_view_methods!(direct inner:
        wants_frame, after_frame, cancel, on_close_requested, user_scale_override,
        rescaled, viewport_changed, claims_key, hover_only_on_target_change, min_size
    );
}

struct ChildWindow {
    id: WindowId,
    backdrop: Backdrop,
    editor: Box<MorfEditor<DynView>>,
    last_size: (u32, u32),
    embedded_wake_attached: bool,
    #[cfg(target_os = "macos")]
    main_waker_attached: bool,
}

/// Editor-thread owner of plugin-spawned floating windows (plain `T`, never `Send`).
pub struct PluginWindowManager {
    caps: WindowCaps,
    next_id: u32,
    host_visible: bool,
    windows: Vec<ChildWindow>,
    events: Vec<Result<PluginWindowEvent, WindowId>>,
    diag_session: Option<moose_core::diagnostics::SessionHandle>,
    diag_session_explicit: bool,
    diag_session_slot: Option<Rc<RefCell<DiagSessionSlot>>>,
    action_scope: Option<crate::ui_health::EditorActionScope>,
}

impl Debug for PluginWindowManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginWindowManager")
            .field("caps", &self.caps)
            .field("count", &self.windows.len())
            .finish()
    }
}

impl PluginWindowManager {
    #[must_use]
    pub const fn new(caps: WindowCaps) -> Self {
        Self {
            caps,
            next_id: 1,
            host_visible: true,
            windows: Vec::new(),
            events: Vec::new(),
            diag_session: None,
            diag_session_explicit: false,
            diag_session_slot: None,
            action_scope: None,
        }
    }

    pub(crate) fn attach_action_scope(&mut self, scope: crate::ui_health::EditorActionScope) {
        self.action_scope = Some(scope);
    }

    fn record_window_action(&self) {
        if let Some(scope) = &self.action_scope {
            scope.bump();
        } else {
            crate::ui_health::record_editor_action_ack();
        }
    }

    /// Binds this window manager and all currently open child windows to `session`.
    pub fn bind_diagnostics_session(&mut self, session: moose_core::diagnostics::SessionHandle) {
        if let Some(slot) = &self.diag_session_slot {
            slot.borrow_mut().set(session.clone());
        }
        self.diag_session = Some(session.clone());
        self.diag_session_explicit = true;
        for w in &mut self.windows {
            w.editor.bind_diagnostics_session(session.clone());
        }
    }

    pub(crate) fn attach_diag_session_slot(&mut self, slot: Rc<RefCell<DiagSessionSlot>>) {
        let already_same = self
            .diag_session_slot
            .as_ref()
            .is_some_and(|existing| Rc::ptr_eq(existing, &slot));
        {
            // Direct assignment (never sticky `|=`) from the incoming slot so reusing an
            // explicitly bound manager with an implicit or unbound `EditorWindows` slot never
            // promotes the implicit session into explicit `ui_health_v1` emission.
            let guard = slot.borrow();
            self.diag_session = guard.get();
            self.diag_session_explicit = guard.explicit_get().is_some();
        }
        if already_same {
            if !self.diag_session_explicit {
                for w in &mut self.windows {
                    w.editor.set_diag_session_slot(Rc::clone(&slot));
                }
            }
            return;
        }
        for w in &mut self.windows {
            w.editor.set_diag_session_slot(Rc::clone(&slot));
        }
        self.diag_session_slot = Some(slot);
    }

    fn effective_diag_session(&self) -> Option<moose_core::diagnostics::SessionHandle> {
        if let Some(slot) = &self.diag_session_slot {
            return slot.borrow().get();
        }
        self.diag_session.clone()
    }

    fn effective_explicit_ui_health_session(
        &self,
    ) -> Option<moose_core::diagnostics::SessionHandle> {
        if let Some(slot) = &self.diag_session_slot {
            return slot.borrow().explicit_get();
        }
        self.diag_session_explicit
            .then(|| self.diag_session.clone())
            .flatten()
    }
    fn find(&self, id: WindowId) -> Option<&ChildWindow> {
        self.windows.iter().find(|w| w.id == id)
    }
    fn find_mut(&mut self, id: WindowId) -> Option<&mut ChildWindow> {
        self.windows.iter_mut().find(|w| w.id == id)
    }
    #[must_use]
    pub const fn caps(&self) -> WindowCaps {
        self.caps
    }
    #[must_use]
    pub fn count(&self) -> usize {
        self.windows.len()
    }
    #[must_use]
    pub fn is_open(&self, id: WindowId) -> bool {
        self.find(id).is_some()
    }
    #[must_use]
    pub fn backdrop(&self, id: WindowId) -> Option<Backdrop> {
        self.find(id).map(|w| w.backdrop)
    }
    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<&NativeWindow> {
        self.find(id).map(|w| w.editor.window())
    }
    #[must_use]
    pub fn window_mut(&mut self, id: WindowId) -> Option<&mut NativeWindow> {
        self.find_mut(id).map(|w| w.editor.window_mut())
    }
    #[must_use]
    pub fn logical_size(&self, id: WindowId) -> Option<(u32, u32)> {
        self.find(id).map(|w| w.editor.logical_size())
    }
    #[must_use]
    pub fn declared_min_size(&self, id: WindowId) -> Option<(u32, u32)> {
        self.find(id).map(|w| w.editor.declared_min_size())
    }
    #[cfg(test)]
    pub(crate) fn child_ui_health_context(
        &self,
        id: WindowId,
    ) -> Option<crate::ui_health::UiHealthContext> {
        self.find(id).map(|w| w.editor.ui_health_context())
    }
    #[cfg(test)]
    pub(crate) fn with_child_editor_for_test<R>(
        &mut self,
        id: WindowId,
        f: impl FnOnce(&mut MorfEditor<DynView>) -> R,
    ) -> Option<R> {
        self.find_mut(id).map(|w| f(&mut w.editor))
    }

    /// Opens a plugin-owned top-level window hosting `view` on the editor thread with an explicit
    /// [`morf_os::FloatingWindowRole`] for diagnostics / `ui_health_v1` attribution (never
    /// inferred from localized title strings).
    pub fn open_with_view_role<V: View + 'static>(
        &mut self,
        owner: &NativeWindow,
        request: WindowRequest,
        role: morf_os::FloatingWindowRole,
        intent: UserIntent,
        view: V,
    ) -> Result<OpenedWindow, WindowRefused> {
        if !self.caps.windows {
            return Err(WindowRefused::Unsupported);
        }
        if self.windows.len() >= MAX_PLUGIN_WINDOWS {
            return Err(WindowRefused::Limit);
        }
        let (mut native, granted) = owner
            .open_top_level(&request, &intent)
            .map_err(|_| WindowRefused::Platform)?;
        if !self.host_visible {
            native.set_visible(false);
        }
        let scale = resolve_child_window_scale(native.scale_factor(), owner.scale_factor());
        let (pw, ph) = native.size();
        let lw = ((f64::from(pw) / scale).round().max(1.0)) as u32;
        let lh = ((f64::from(ph) / scale).round().max(1.0)) as u32;
        let effective_session = self.effective_diag_session();
        let explicit_ui_health = self.effective_explicit_ui_health_session();
        let mut editor = with_opt_diag_session(effective_session.as_ref(), || {
            with_explicit_ui_health_session(explicit_ui_health.as_ref(), || {
                build_child_editor(
                    native,
                    lw,
                    lh,
                    scale,
                    granted,
                    request.min_size,
                    Box::new(view),
                )
            })
        })?;
        editor.window_role = crate::editor::WindowRole::Child;
        if let Some(slot) = &self.diag_session_slot {
            editor.set_diag_session_slot(Rc::clone(slot));
        } else if let Some(session) = explicit_ui_health {
            editor.bind_diagnostics_session(session);
        } else if let Some(session) = effective_session {
            editor.bind_implicit_diagnostics_session(session);
        }
        let raw = self.next_id;
        self.next_id = self.next_id.checked_add(1).unwrap_or(1);
        let id = WindowId::new(raw).ok_or(WindowRefused::Platform)?;
        let ui_role = crate::ui_health::map_floating_window_role(role);
        let ordinal = u16::try_from(raw).unwrap_or(u16::MAX);
        editor.set_ui_health_identity(
            ui_role,
            moose_core::diagnostics::UiSurfaceRoute::NativeChild,
            ordinal,
        );
        self.record_window_action();
        self.windows.push(ChildWindow {
            id,
            backdrop: granted,
            editor,
            last_size: (lw, lh),
            embedded_wake_attached: false,
            #[cfg(target_os = "macos")]
            main_waker_attached: false,
        });
        Ok(OpenedWindow {
            id,
            backdrop: granted,
        })
    }

    /// Opens a plugin-owned top-level window hosting `view` on the editor thread (explicitly
    /// classified as [`morf_os::FloatingWindowRole::Popup`]).
    pub fn open_with_view<V: View + 'static>(
        &mut self,
        owner: &NativeWindow,
        request: WindowRequest,
        intent: UserIntent,
        view: V,
    ) -> Result<OpenedWindow, WindowRefused> {
        self.open_with_view_role(
            owner,
            request,
            morf_os::FloatingWindowRole::Popup,
            intent,
            view,
        )
    }

    pub fn close(&mut self, id: WindowId) {
        let before = self.windows.len();
        self.windows.retain(|w| w.id != id);
        if self.windows.len() != before {
            self.record_window_action();
        }
    }
    pub fn close_all(&mut self) {
        self.windows.clear();
    }
    pub fn focus(&mut self, id: WindowId, intent: UserIntent) -> bool {
        self.window_mut(id).is_some_and(|w| w.focus(&intent))
    }
    pub fn set_title(&mut self, id: WindowId, title: &str) {
        if let Some(w) = self.window_mut(id) {
            w.set_title(title);
        }
    }
    /// Live-updates a child window's backdrop, returning the platform-granted level if `id` is open.
    pub fn set_backdrop(&mut self, id: WindowId, backdrop: Backdrop) -> Option<Backdrop> {
        let w = self.find_mut(id)?;
        let granted = w.editor.set_backdrop(backdrop);
        w.backdrop = granted;
        Some(granted)
    }
    /// Live-resizes a child window to logical `size` and updates its declared minimum logical size.
    pub fn resize_window(&mut self, id: WindowId, size: (u32, u32), min_size: (u32, u32)) {
        let Some(w) = self.find_mut(id) else {
            return;
        };
        let min = (min_size.0.max(1), min_size.1.max(1));
        w.editor.set_declared_min_size(min);
        let scale = w.editor.scale();
        let wa = w
            .editor
            .window()
            .work_area_for_scale(scale)
            .map(|(_, _, ww, hh)| (ww, hh));
        let target = clamp_size_to_bounds(size, min, None, wa);
        w.editor.resize(target.0, target.1, scale);
        w.last_size = w.editor.logical_size();
    }

    /// Shows or hides all open plugin windows with the host editor without closing them.
    pub fn set_host_visibility(&mut self, visible: bool) {
        self.host_visible = visible;
        for w in &mut self.windows {
            w.editor.set_visible(visible);
        }
    }

    pub fn collect_fds(&self, out: &mut Vec<i32>) {
        for w in &self.windows {
            if let Some(fd) = w.editor.window().event_fd() {
                out.push(fd);
            }
        }
    }

    /// Flushes every open child window's OS display output buffer and reports whether any child
    /// already has buffered or queued events waiting to be pumped (e.g. Xlib userspace
    /// `XPending > 0` where polling the raw socket fd would sleep until timeout).
    pub fn has_pending_events(&mut self) -> bool {
        let mut pending = false;
        for w in &mut self.windows {
            // Visit every child window without short-circuiting so all display output buffers
            // flush before the host sleeps in `poll()`.
            if w.editor.window_mut().has_pending_events() {
                pending = true;
            }
        }
        pending
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn collect_fd_entries(&self, out: &mut Vec<(u64, i32)>) {
        for w in &self.windows {
            if let Some(fd) = w.editor.window().event_fd() {
                out.push((u64::from(w.id.get()), fd));
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn attach_main_thread_waker(&mut self, waker: &morf_os::MainThreadWaker) {
        for w in &mut self.windows {
            if !w.main_waker_attached {
                w.editor
                    .window_mut()
                    .set_main_thread_waker(Some(waker.clone()));
                w.main_waker_attached = true;
            }
        }
    }

    pub(crate) fn sync_embedded_wake(
        &mut self,
        mut make_cb: impl FnMut() -> Arc<dyn Fn() -> morf_os::EmbeddedWakeOutcome + Send + Sync>,
        wake_delay: Option<Duration>,
    ) {
        for w in &mut self.windows {
            if !w.embedded_wake_attached {
                w.editor
                    .window_mut()
                    .set_embedded_wake_callback(Some(make_cb()));
                w.embedded_wake_attached = true;
            }
            w.editor.window_mut().set_embedded_wake_delay(wake_delay);
        }
    }

    pub(crate) fn detach_embedded_wake(&mut self) {
        for w in &mut self.windows {
            w.editor.window_mut().set_embedded_wake_callback(None);
            w.editor.window_mut().set_main_thread_waker(None);
            w.embedded_wake_attached = false;
            #[cfg(target_os = "macos")]
            {
                w.main_waker_attached = false;
            }
        }
    }

    fn finish_child(&mut self, id: WindowId, result: Result<(), WindowError>) {
        self.close(id);
        self.events.push(
            result
                .map(|()| PluginWindowEvent::Closed(id))
                .map_err(|_| id),
        );
    }

    /// Pumps and ticks all open plugin windows; removes closed windows and queues lifecycle events.
    /// Returns `(any_ticked, wants_active)` so hosts can re-tick the main editor when a child mutated
    /// shared state without spinning once both windows have settled.
    pub(crate) fn tick_all_detailed(&mut self, dt: f64) -> (bool, bool) {
        let mut any_ticked = false;
        let mut active = false;
        let mut closed = Vec::new();
        for w in &mut self.windows {
            match w.editor.tick(dt) {
                Ok(ticked) => {
                    any_ticked |= ticked;
                    if w.editor.close_requested() {
                        closed.push((w.id, Ok(())));
                        continue;
                    }
                }
                Err(error) => {
                    closed.push((w.id, Err(error)));
                    continue;
                }
            }
            let sz = w.editor.logical_size();
            if sz != w.last_size {
                w.last_size = sz;
                self.events
                    .push(Ok(PluginWindowEvent::Resized(w.id, sz.0, sz.1)));
            }
            let has_pending = w.editor.window_mut().has_pending_events();
            let child_session = w.editor.current_diag_session();
            let child_wants_frame = with_opt_diag_session(child_session.as_ref(), || {
                w.editor.driver().ui().is_animating() || w.editor.driver().wants_frame()
            });
            if child_wants_frame || has_pending {
                active = true;
            }
        }
        for (id, result) in closed {
            self.finish_child(id, result);
        }
        (any_ticked, active)
    }

    /// Pumps and ticks all open plugin windows; removes closed windows and queues lifecycle events.
    /// Returns `true` when any child window rendered this tick or wants another frame.
    pub fn tick_all(&mut self, dt: f64) -> bool {
        let (any_ticked, active) = self.tick_all_detailed(dt);
        any_ticked || active
    }

    /// Returns the earliest autonomous wake delay across all open popup/child windows, including
    /// static windows waiting on `Busy`/`Hidden` retries, deferred resize pacing, async GPU error
    /// recovery, or caret-blink/tooltip deadlines.
    #[must_use]
    pub(crate) fn earliest_autonomous_wake_delay(
        &self,
        now: Instant,
        refresh_delay: Duration,
    ) -> Option<Duration> {
        let mut earliest: Option<Duration> = None;
        for w in &self.windows {
            if let Some(d) = w.editor.autonomous_wake_delay(now, refresh_delay) {
                earliest = Some(match earliest {
                    Some(cur) => cur.min(d),
                    None => d,
                });
            }
        }
        earliest
    }

    pub fn drain_events(&mut self) -> Vec<PluginWindowEvent> {
        self.events
            .drain(..)
            .map(|event| event.unwrap_or_else(PluginWindowEvent::Closed))
            .collect()
    }
}

enum WindowOp {
    Open {
        req: WindowRequest,
        role: morf_os::FloatingWindowRole,
        intent: UserIntent,
        view: Box<dyn View>,
        reply: Rc<RefCell<Option<Result<OpenedWindow, WindowRefused>>>>,
    },
    Close(WindowId),
    Focus(WindowId, UserIntent),
    SetTitle(WindowId, String),
    SetBackdrop(WindowId, Backdrop),
    Resize(WindowId, (u32, u32), (u32, u32)),
}

struct EditorWindowsInner {
    hosted_macos: bool,
    caps: WindowCaps,
    intent: Rc<RefCell<Option<UserIntent>>>,
    diag_session: Rc<RefCell<DiagSessionSlot>>,
    action_scope: Option<crate::ui_health::EditorActionScope>,
    compute: GpuComputeHandle,
    pending_self_resize: Rc<Cell<Option<(u32, u32)>>>,
    open_ids: Vec<WindowId>,
    ops: Vec<WindowOp>,
    events: Vec<Result<PluginWindowEvent, WindowId>>,
}

/// Editor-thread handle (`!Send`) handed to a [`View`] built with [`PluginEditor::new_with_windows`]
/// or [`PluginEditor::from_bounds_with_windows`].
#[derive(Clone)]
pub struct EditorWindows {
    inner: Rc<RefCell<EditorWindowsInner>>,
    dock: Option<crate::dock::EditorDock>,
}

impl Debug for EditorWindows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.inner.borrow();
        f.debug_struct("EditorWindows")
            .field("caps", &s.caps)
            .field("open", &s.open_ids.len())
            .field("has_dock", &self.dock.is_some())
            .finish()
    }
}

impl EditorWindows {
    #[cfg(test)]
    fn new(caps: WindowCaps) -> Self {
        Self::headless(caps)
    }
    /// Creates a standalone headless [`EditorWindows`] handle with the given [`WindowCaps`].
    ///
    /// Intended for headless integration tests and custom window hosts that flush operations into
    /// a [`PluginWindowManager`] via [`Self::flush_into`].
    #[must_use]
    pub fn headless(caps: WindowCaps) -> Self {
        Self::new_with_dock(caps, None)
    }
    /// Flushes queued window operations into `mgr` against `owner` and synchronizes lifecycle
    /// events back into this handle.
    pub fn flush_into(&self, mgr: &mut PluginWindowManager, owner: &NativeWindow) -> bool {
        self.flush_ops(mgr, owner)
    }
    /// Synchronizes open window IDs and lifecycle events from `mgr` into this handle without
    /// flushing new queued operations.
    pub fn sync_from(&self, mgr: &mut PluginWindowManager) -> bool {
        self.sync_events(mgr)
    }
    pub(crate) fn new_with_dock(caps: WindowCaps, dock: Option<crate::dock::EditorDock>) -> Self {
        Self {
            inner: Rc::new(RefCell::new(EditorWindowsInner {
                hosted_macos: false,
                caps,
                intent: Rc::new(RefCell::new(None)),
                diag_session: Rc::new(RefCell::new(
                    if let Some(explicit) = explicit_tls_diag_session() {
                        DiagSessionSlot::new_explicit(explicit)
                    } else {
                        DiagSessionSlot::new_implicit(moose_core::diagnostics::current_session())
                    },
                )),
                action_scope: None,
                compute: GpuComputeHandle::new_unavailable(),
                pending_self_resize: Rc::new(Cell::new(None)),
                open_ids: Vec::new(),
                ops: Vec::new(),
                events: Vec::new(),
            })),
            dock,
        }
    }
    /// True for an embedded macOS editor, including in-process hosts with native window support.
    #[must_use]
    pub fn is_hosted_macos(&self) -> bool {
        self.inner.borrow().hosted_macos
    }

    /// Binds this window handle (and any child popups opened through it) to `session`.
    pub fn bind_diagnostics_session(&self, session: moose_core::diagnostics::SessionHandle) {
        let slot = self.diag_session_slot();
        slot.borrow_mut().set(session);
    }
    /// Returns the diagnostics session currently bound to this window handle, if any.
    #[must_use]
    pub fn diagnostics_session(&self) -> Option<moose_core::diagnostics::SessionHandle> {
        self.inner.borrow().diag_session.borrow().get()
    }
    pub(crate) fn diag_session_slot(&self) -> Rc<RefCell<DiagSessionSlot>> {
        Rc::clone(&self.inner.borrow().diag_session)
    }
    pub(crate) fn with_diag_session<R>(&self, f: impl FnOnce() -> R) -> R {
        let slot = self.diag_session_slot();
        with_diag_session_slot(&slot, f)
    }
    /// Opt-in desktop docking controller when [`PluginEditor::with_docking`] is configured.
    #[inline]
    #[must_use]
    pub const fn dock(&self) -> Option<&crate::dock::EditorDock> {
        self.dock.as_ref()
    }
    #[must_use]
    pub fn caps(&self) -> WindowCaps {
        self.inner.borrow().caps
    }
    /// Editor-thread zero-readback GPU compute handle bound to the host [`MorfEditor`]'s [`GpuPresenter`](morf_hal_native::GpuPresenter).
    #[must_use]
    pub fn compute(&self) -> GpuComputeHandle {
        self.inner.borrow().compute.clone()
    }
    /// Consumes the single-use [`UserIntent`] from the triggering input event, if any.
    pub fn take_intent(&self) -> Option<UserIntent> {
        self.inner.borrow().intent.borrow_mut().take()
    }
    #[must_use]
    pub fn is_open(&self, id: WindowId) -> bool {
        self.inner.borrow().open_ids.contains(&id)
    }
    pub fn drain_events(&self) -> Vec<PluginWindowEvent> {
        self.drain_window_results()
            .into_iter()
            .map(|event| event.unwrap_or_else(PluginWindowEvent::Closed))
            .collect()
    }
    pub(crate) fn drain_window_results(&self) -> Vec<Result<PluginWindowEvent, WindowId>> {
        std::mem::take(&mut self.inner.borrow_mut().events)
    }
    pub(crate) fn attach_action_scope(&self, scope: crate::ui_health::EditorActionScope) {
        self.inner.borrow_mut().action_scope = Some(scope);
    }

    fn record_window_action(&self) {
        if let Some(scope) = self.inner.borrow().action_scope.as_ref() {
            scope.bump();
        } else {
            crate::ui_health::record_editor_action_ack();
        }
    }

    /// Queues a child window open with an explicit [`morf_os::FloatingWindowRole`] for
    /// diagnostics / `ui_health_v1` attribution (never inferred from localized title strings).
    pub fn queue_open_with_role<V: View + 'static>(
        &self,
        req: WindowRequest,
        role: morf_os::FloatingWindowRole,
        intent: UserIntent,
        view: V,
    ) -> Rc<RefCell<Option<Result<OpenedWindow, WindowRefused>>>> {
        self.record_window_action();
        let reply = Rc::new(RefCell::new(None));
        self.inner.borrow_mut().ops.push(WindowOp::Open {
            req,
            role,
            intent,
            view: Box::new(view),
            reply: Rc::clone(&reply),
        });
        reply
    }
    pub fn queue_open<V: View + 'static>(
        &self,
        req: WindowRequest,
        intent: UserIntent,
        view: V,
    ) -> Rc<RefCell<Option<Result<OpenedWindow, WindowRefused>>>> {
        self.queue_open_with_role(req, morf_os::FloatingWindowRole::Popup, intent, view)
    }
    pub fn close(&self, id: WindowId) {
        self.record_window_action();
        self.inner.borrow_mut().ops.push(WindowOp::Close(id));
    }
    pub fn focus(&self, id: WindowId, intent: UserIntent) {
        self.record_window_action();
        self.inner
            .borrow_mut()
            .ops
            .push(WindowOp::Focus(id, intent));
    }
    pub fn set_title(&self, id: WindowId, title: impl Into<String>) {
        self.inner
            .borrow_mut()
            .ops
            .push(WindowOp::SetTitle(id, title.into()));
    }
    pub fn set_backdrop(&self, id: WindowId, backdrop: Backdrop) {
        self.inner
            .borrow_mut()
            .ops
            .push(WindowOp::SetBackdrop(id, backdrop));
    }
    pub fn resize(&self, id: WindowId, size: (u32, u32), min_size: (u32, u32)) {
        self.inner
            .borrow_mut()
            .ops
            .push(WindowOp::Resize(id, size, min_size));
    }
    fn intent_cell(&self) -> Rc<RefCell<Option<UserIntent>>> {
        Rc::clone(&self.inner.borrow().intent)
    }
    fn self_resize_cell(&self) -> Rc<Cell<Option<(u32, u32)>>> {
        Rc::clone(&self.inner.borrow().pending_self_resize)
    }
    fn take_pending_self_resize(&self) -> Option<(u32, u32)> {
        self.inner.borrow().pending_self_resize.take()
    }
    fn flush_ops(&self, mgr: &mut PluginWindowManager, owner: &NativeWindow) -> bool {
        let slot = self.diag_session_slot();
        mgr.attach_diag_session_slot(Rc::clone(&slot));
        let ops = std::mem::take(&mut self.inner.borrow_mut().ops);
        let had_ops = !ops.is_empty();
        with_diag_session_slot(&slot, || {
            for op in ops {
                match op {
                    WindowOp::Open {
                        req,
                        role,
                        intent,
                        view,
                        reply,
                    } => {
                        *reply.borrow_mut() = Some(mgr.open_with_view_role(
                            owner,
                            req,
                            role,
                            intent,
                            DynView::plain(view),
                        ));
                    }
                    WindowOp::Close(id) => mgr.close(id),
                    WindowOp::Focus(id, intent) => {
                        let _ = mgr.focus(id, intent);
                    }
                    WindowOp::SetTitle(id, title) => mgr.set_title(id, &title),
                    WindowOp::SetBackdrop(id, backdrop) => {
                        let _ = mgr.set_backdrop(id, backdrop);
                    }
                    WindowOp::Resize(id, size, min_size) => {
                        mgr.resize_window(id, size, min_size);
                    }
                }
            }
        });
        self.sync_events(mgr) || had_ops
    }
    fn sync_events(&self, mgr: &mut PluginWindowManager) -> bool {
        let drained = std::mem::take(&mut mgr.events);
        let had_events = !drained.is_empty();
        let mut inner = self.inner.borrow_mut();
        inner.open_ids.clear();
        inner.open_ids.extend(mgr.windows.iter().map(|w| w.id));
        inner.events.extend(drained);
        had_events
    }
}

/// Resolves a newly opened child popup window's scale factor, distinguishing an unknown/invalid
/// scale (`!is_finite() || <= 0.0`, falling back to `owner_scale`) from an explicit native `1.0x`.
fn resolve_child_window_scale(native_scale: f64, owner_scale: f64) -> f64 {
    if native_scale.is_finite() && native_scale > 0.0 {
        native_scale
    } else if owner_scale.is_finite() && owner_scale > 0.0 {
        owner_scale
    } else {
        1.0
    }
    .clamp(0.25, 8.0)
}

pub(crate) fn backdrop_to_u8(b: Backdrop) -> u8 {
    match b {
        Backdrop::Opaque => 0,
        Backdrop::Translucent => 1,
        Backdrop::Frosted => 2,
    }
}
pub(crate) fn backdrop_from_u8(v: u8) -> Backdrop {
    match v {
        1 => Backdrop::Translucent,
        2 => Backdrop::Frosted,
        _ => Backdrop::Opaque,
    }
}

const HOST_KEY_PENDING: u8 = 0;
const HOST_KEY_CLAIMED: u8 = 1;
const HOST_KEY_TIMED_OUT: u8 = 2;
/// Bounded grace wait when a worker already claimed a host key right as the caller timed out.
const HOST_KEY_CLAIM_GRACE_TIMEOUT: Duration = Duration::from_millis(50);

#[derive(Default)]
struct ColdCommands {
    title: Option<String>,
    transient: Option<String>,
    activation_token: Option<String>,
    dock_thickness: Option<u32>,
    backdrop: Option<Backdrop>,
    focus: Option<bool>,
    request_close: bool,
    diag_session: Option<moose_core::diagnostics::SessionHandle>,
}

#[derive(Default)]
struct MailboxSizeState {
    live: (u32, u32),
    pending: PendingGeometry,
    host_gen: u64,
}

/// These values travel together under the existing size lock. A later
/// logical-only resize or scale change supersedes any older pixel extent.
#[derive(Default)]
pub(crate) struct PendingGeometry {
    pub(crate) logical: Option<(u32, u32)>,
    pub(crate) pixels: Option<(u32, u32)>,
    pub(crate) scale: Option<f64>,
}

struct PendingHostKey {
    event: moose_core::HostKeyEvent,
    reply: HostKeyReplyGuard,
    state: Arc<AtomicU8>,
}

/// Panic-safe guard stored inside [`PendingHostKey`] guaranteeing every queued or drained
/// host-key waiter wakes immediately with `false` even if an earlier item panics in `apply_to`.
struct HostKeyReplyGuard {
    reply: Option<Arc<(Mutex<Option<bool>>, Condvar)>>,
}

impl HostKeyReplyGuard {
    fn new(reply: Arc<(Mutex<Option<bool>>, Condvar)>) -> Self {
        Self { reply: Some(reply) }
    }

    fn finish(mut self, consumed: bool) {
        if let Some(reply) = self.reply.take() {
            *lock_unpoison(&reply.0) = Some(consumed);
            reply.1.notify_all();
        }
    }
}

impl Drop for HostKeyReplyGuard {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            *lock_unpoison(&reply.0) = Some(false);
            reply.1.notify_all();
        }
    }
}

#[derive(Clone, Copy, Default)]
struct EditorFitSpec {
    base_min: (u32, u32),
    max: Option<(u32, u32)>,
    aspect_ratio: Option<(u32, u32)>,
}

fn fit_editor_size(
    size: (u32, u32),
    min: (u32, u32),
    max: Option<(u32, u32)>,
    aspect_ratio: Option<(u32, u32)>,
) -> (u32, u32) {
    let eff_min = (min.0.max(1), min.1.max(1));
    let eff_max = max.map_or((u32::MAX, u32::MAX), |(mw, mh)| {
        (mw.max(eff_min.0), mh.max(eff_min.1))
    });
    let aspect = aspect_ratio.filter(|&(aw, ah)| aw > 0 && ah > 0);
    if aspect.is_some() {
        moose_core::editor::fit_size(size.0, size.1, eff_min, eff_max, aspect)
    } else {
        clamp_size_to_bounds(size, eff_min, max.map(|_| eff_max), None)
    }
}

#[derive(Default)]
pub(crate) struct EditorMailbox {
    stop: AtomicBool,
    size_state: Mutex<MailboxSizeState>,
    editor_host_size_gen: AtomicU64,
    live_scale: AtomicU64,
    live_min_size: AtomicU64,
    live_min_rev: AtomicU32,
    applied_bounds_rev: AtomicU32,
    bounds_handle: Option<EditorBoundsHandle>,
    fit_spec: EditorFitSpec,
    persisted_size: Option<Arc<PersistedEditorSize>>,
    host_visible: AtomicBool,
    visibility_dirty: AtomicBool,
    dock_reserved: AtomicBool,
    granted_backdrop: AtomicU8,
    plugin_window_count: AtomicUsize,
    cold: Mutex<ColdCommands>,
    host_keys: Mutex<VecDeque<PendingHostKey>>,
}

fn compute_effective_min(
    base_min: (u32, u32),
    bounds_handle: Option<&EditorBoundsHandle>,
    mailbox: Option<&EditorMailbox>,
) -> (u32, u32) {
    let dyn_min = bounds_handle.map_or((0, 0), EditorBoundsHandle::effective_min_size);
    let base_eff = (base_min.0.max(dyn_min.0), base_min.1.max(dyn_min.1));
    let cur_rev = bounds_handle.map_or(0, EditorBoundsHandle::revision);
    if let Some(mb) = mailbox
        && !mb.dock_reserved.load(Ordering::Acquire)
        && mb.live_min_rev.load(Ordering::Acquire) == cur_rev
        && let Some((lw, lh)) = unpack_size(mb.live_min_size.load(Ordering::Acquire))
    {
        return (base_eff.0.max(lw), base_eff.1.max(lh));
    }
    base_eff
}

impl EditorMailbox {
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn new(size: (u32, u32)) -> Self {
        Self::new_with_bounds(size, None, EditorFitSpec::default(), None)
    }

    fn new_with_bounds(
        size: (u32, u32),
        bounds_handle: Option<EditorBoundsHandle>,
        fit_spec: EditorFitSpec,
        persisted_size: Option<Arc<PersistedEditorSize>>,
    ) -> Self {
        let init_rev = bounds_handle
            .as_ref()
            .map_or(0, EditorBoundsHandle::revision);
        Self {
            size_state: Mutex::new(MailboxSizeState {
                live: size,
                ..Default::default()
            }),
            live_min_rev: AtomicU32::new(init_rev),
            applied_bounds_rev: AtomicU32::new(init_rev),
            bounds_handle,
            fit_spec,
            persisted_size,
            host_visible: AtomicBool::new(true),
            ..Self::default()
        }
    }

    fn effective_min_size(&self) -> (u32, u32) {
        compute_effective_min(
            self.fit_spec.base_min,
            self.bounds_handle.as_ref(),
            Some(self),
        )
    }

    fn fit_size(&self, size: (u32, u32)) -> (u32, u32) {
        fit_editor_size(
            size,
            self.effective_min_size(),
            self.fit_spec.max,
            self.fit_spec.aspect_ratio,
        )
    }

    fn pending_persist_delay(&self, now: Instant) -> Option<Duration> {
        self.persisted_size
            .as_deref()
            .and_then(|prefs| prefs.pending_delay(now))
    }

    fn flush_persisted_size_if_due(&self, now: Instant) -> bool {
        let Some(prefs) = &self.persisted_size else {
            return false;
        };
        if !prefs.is_flush_due(now) {
            return false;
        }
        let latest = self.live_size().map(|sz| self.fit_size(sz));
        prefs.flush_if_due(now, latest)
    }

    /// Records a host `set_size()` request, atomically advancing `host_gen` so an in-flight
    /// editor frame or shutdown cannot overwrite it with a stale logical size.
    fn set_host_size(&self, size: (u32, u32), pixels: Option<(u32, u32)>) {
        let mut s = lock_unpoison(&self.size_state);
        s.host_gen = s.host_gen.wrapping_add(1);
        s.live = size;
        s.pending.logical = Some(size);
        s.pending.pixels = pixels;
    }

    fn set_host_scale(&self, scale: f64) {
        let mut s = lock_unpoison(&self.size_state);
        s.pending.scale = Some(scale);
        s.pending.pixels = None;
    }

    /// Current live logical size (preferring any host `set_size()` that has not yet been applied).
    pub(crate) fn live_size(&self) -> Option<(u32, u32)> {
        let (w, h) = lock_unpoison(&self.size_state).live;
        (w != 0 && h != 0).then_some((w, h))
    }

    fn update_live_size_if_current(
        &self,
        size: (u32, u32),
        observed_host_gen: u64,
    ) -> (bool, bool) {
        let mut s = lock_unpoison(&self.size_state);
        if s.host_gen != observed_host_gen {
            return (false, false);
        }
        let changed = s.live != size;
        s.live = size;
        (true, changed)
    }

    /// Atomically publishes the editor's logical size only if no newer host `set_size()` arrived
    /// since `observed_host_gen`, scheduling a debounced persist when the fitted size changes.
    pub(crate) fn publish_size_if_current(&self, size: (u32, u32), observed_host_gen: u64) -> bool {
        let (accepted, changed) = self.update_live_size_if_current(size, observed_host_gen);
        if accepted
            && changed
            && let Some(prefs) = &self.persisted_size
        {
            prefs.note_resized(self.fit_size(size), Instant::now());
        }
        accepted
    }

    fn take_pending_size(&self) -> (PendingGeometry, u64) {
        let mut s = lock_unpoison(&self.size_state);
        let raw = std::mem::take(&mut s.pending);
        (raw, s.host_gen)
    }

    fn publish_live<V: View>(&self, ed: &MorfEditor<V>, win_count: usize) {
        if ed.has_shown_first_frame()
            && let Some(prefs) = &self.persisted_size
        {
            prefs.note_first_visible(self.fit_size(ed.logical_size()));
        }
        let observed = self.editor_host_size_gen.load(Ordering::Acquire);
        let _ = self.publish_size_if_current(ed.logical_size(), observed);
        self.live_scale
            .store(ed.window_scale().map_or(0, f64::to_bits), Ordering::Release);
        if ed.window().dock_edge().is_none() {
            let (mw, mh) = ed.bounded_min_size();
            self.live_min_size
                .store(pack_size(mw, mh), Ordering::Release);
            if let Some(bh) = &self.bounds_handle {
                self.live_min_rev.store(bh.revision(), Ordering::Release);
            }
        }
        self.granted_backdrop
            .store(backdrop_to_u8(ed.backdrop()), Ordering::Release);
        self.plugin_window_count.store(win_count, Ordering::Release);
    }

    fn apply_to<V: View>(&self, ed: &mut MorfEditor<V>, mgr: &mut PluginWindowManager) {
        let cold = std::mem::take(&mut *lock_unpoison(&self.cold));
        if let Some(session) = cold.diag_session {
            ed.bind_diagnostics_session(session.clone());
            mgr.bind_diagnostics_session(session);
        }
        if let Some(bh) = &self.bounds_handle {
            let rev = bh.revision();
            if self.applied_bounds_rev.swap(rev, Ordering::AcqRel) != rev {
                if ed.window().dock_edge().is_none() {
                    ed.set_declared_min_size(bh.effective_min_size());
                }
                ed.set_user_scale_override(bh.user_scale_override());
            }
        }
        let (geometry, host_gen) = self.take_pending_size();
        self.editor_host_size_gen.store(host_gen, Ordering::Release);
        if geometry.logical.is_some() {
            ed.window_mut().set_host_sized();
        }
        ed.apply_host_geometry(geometry);
        if self.visibility_dirty.swap(false, Ordering::AcqRel) {
            let visible = self.host_visible.load(Ordering::Acquire);
            ed.set_visible(visible);
            mgr.set_host_visibility(visible);
        }
        if let Some(title) = cold.title {
            ed.window_mut().set_title(&title);
        }
        if let Some(handle) = cold.transient {
            let _ = ed.window_mut().set_wayland_transient(&handle);
        }
        if let Some(token) = cold.activation_token {
            let _ = ed.window_mut().set_wayland_activation_token(&token);
        }
        if let Some(thickness) = cold.dock_thickness {
            ed.window_mut().set_dock_thickness(thickness);
        }
        if let Some(backdrop) = cold.backdrop {
            self.granted_backdrop
                .store(backdrop_to_u8(ed.set_backdrop(backdrop)), Ordering::Release);
        }
        if let Some(focused) = cold.focus {
            let _ = ed.handle_event(morf_os::NativeEvent::FocusChanged(focused));
        }
        if cold.request_close {
            let _ = ed.handle_event(morf_os::NativeEvent::CloseRequested);
        }
        let host_keys: Vec<PendingHostKey> = {
            let mut q = lock_unpoison(&self.host_keys);
            q.drain(..).collect()
        };
        for req in host_keys {
            // Atomically claim Pending -> Claimed BEFORE mutating UI state so a concurrent caller
            // timeout (`Pending -> TimedOut`) can never execute both DAW and plugin UI shortcuts.
            if req
                .state
                .compare_exchange(
                    HOST_KEY_PENDING,
                    HOST_KEY_CLAIMED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                req.reply.finish(false);
                continue;
            }
            let consumed = ed.handle_host_key(req.event);
            req.reply.finish(consumed);
        }
    }

    /// Synchronously routes a host-dispatched key event to a threaded editor with a bounded wait
    /// so Linux X11 VST3 `IPlugView::onKeyDown`/`onKeyUp` works without risking a host deadlock
    /// if the editor thread is exiting.
    fn send_host_key(&self, event: moose_core::HostKeyEvent, wake: &WakeHandle) -> bool {
        self.send_host_key_inner(
            event,
            wake,
            HOST_KEY_REPLY_TIMEOUT,
            HOST_KEY_CLAIM_GRACE_TIMEOUT,
            || {},
        )
    }

    fn send_host_key_inner(
        &self,
        event: moose_core::HostKeyEvent,
        wake: &WakeHandle,
        reply_timeout: Duration,
        claim_grace: Duration,
        before_wait: impl FnOnce(),
    ) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return false;
        }
        let reply = Arc::new((Mutex::new(None), Condvar::new()));
        let state = Arc::new(AtomicU8::new(HOST_KEY_PENDING));
        {
            let mut q = lock_unpoison(&self.host_keys);
            if self.stop.load(Ordering::Acquire) {
                return false;
            }
            q.push_back(PendingHostKey {
                event,
                reply: HostKeyReplyGuard::new(Arc::clone(&reply)),
                state: Arc::clone(&state),
            });
        }
        wake.wake();
        before_wait();

        let wait_reply = |deadline: Instant, stop_breaks: bool| -> Option<bool> {
            let mut slot = lock_unpoison(&reply.0);
            loop {
                if let Some(consumed) = *slot {
                    return Some(consumed);
                }
                if stop_breaks && self.stop.load(Ordering::Acquire) {
                    return None;
                }
                let rem = deadline.checked_duration_since(Instant::now())?;
                if rem.is_zero() {
                    return None;
                }
                let (guard, res) = reply
                    .1
                    .wait_timeout(slot, rem)
                    .unwrap_or_else(|e| e.into_inner());
                slot = guard;
                if res.timed_out() {
                    return *slot;
                }
            }
        };

        if let Some(consumed) = wait_reply(Instant::now() + reply_timeout, true) {
            return consumed;
        }
        // Atomically transition Pending -> TimedOut. Only if we win this transition can we safely
        // return `false` to the DAW; if the worker already claimed the key (`Claimed`), wait
        // briefly for its in-flight reply and, if it is still stalled inside UI dispatch, report
        // `true` so ownership stays strictly 1:1 (the DAW never double-fires a claimed shortcut).
        if state
            .compare_exchange(
                HOST_KEY_PENDING,
                HOST_KEY_TIMED_OUT,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            let mut q = lock_unpoison(&self.host_keys);
            q.retain(|item| !Arc::ptr_eq(&item.state, &state));
            false
        } else {
            wait_reply(Instant::now() + claim_grace, false).unwrap_or(true)
        }
    }

    /// Unblocks any host thread waiting on [`Self::send_host_key`] during close or thread exit.
    fn cancel_pending_host_keys(&self) {
        let pending: Vec<PendingHostKey> = {
            let mut q = lock_unpoison(&self.host_keys);
            q.drain(..).collect()
        };
        drop(pending);
    }
}

pub(crate) fn step_windows<V: View>(
    ed: &mut MorfEditor<V>,
    mgr: &mut PluginWindowManager,
    win_handle: &EditorWindows,
    mailbox: &EditorMailbox,
    dt: f64,
    fds: Option<&mut Vec<i32>>,
) -> bool {
    let mut self_resized = false;
    if let Some((rw, rh)) = win_handle.take_pending_self_resize() {
        ed.resize(rw, rh, ed.scale());
        self_resized = true;
    }
    let opened_before = mgr.count();
    let _ = win_handle.flush_ops(mgr, ed.window());
    let (child_ticked, mut active) = mgr.tick_all_detailed(dt);
    active |= self_resized;
    let had_events = win_handle.sync_events(mgr);
    if self_resized || child_ticked || had_events || mgr.count() != opened_before {
        if let Ok(main_ticked) = ed.tick(0.0)
            && main_ticked
        {
            let _ = ed.take_user_intent();
            if win_handle.flush_ops(mgr, ed.window()) {
                let (child_ticked_after, child_active_after) = mgr.tick_all_detailed(0.0);
                let had_events_after = win_handle.sync_events(mgr);
                active |= child_ticked_after || child_active_after || had_events_after;
            }
        }
        if ed.resize_owed() {
            active = true;
        }
    }
    if let Some(fds) = fds {
        mgr.collect_fds(fds);
    }
    if mgr.has_pending_events() {
        active = true;
    }
    mailbox.publish_live(ed, mgr.count());
    active
}

/// Unified wake-deadline computation for an editor + child popup window family + persisted-size
/// debounce timer, shared identically by embedded, threaded, and macOS dock loops so static
/// popups with pending present retries or blink timers never sleep forever.
pub(crate) fn family_wake_delay<V: View>(
    ed: &MorfEditor<V>,
    mgr: &PluginWindowManager,
    mailbox: &EditorMailbox,
    child_active: bool,
    now: Instant,
) -> Option<Duration> {
    let refresh_ms = (ed.refresh_interval() * 1000.0).ceil().clamp(4.0, 50.0) as u64;
    let refresh_delay = Duration::from_millis(refresh_ms);
    let main_delay = ed.autonomous_wake_delay(now, refresh_delay);
    let child_delay = if child_active {
        Some(refresh_delay)
    } else {
        mgr.earliest_autonomous_wake_delay(now, refresh_delay)
    };
    let persist_delay = mailbox.pending_persist_delay(now);
    [main_delay, child_delay, persist_delay]
        .into_iter()
        .flatten()
        .min()
}

#[inline(never)]
fn build_child_editor(
    native: NativeWindow,
    lw: u32,
    lh: u32,
    scale: f64,
    granted: Backdrop,
    min_size: (u32, u32),
    view: Box<dyn View>,
) -> Result<Box<MorfEditor<DynView>>, WindowRefused> {
    let mut editor = Box::new(
        MorfEditor::from_window(native, lw, lh, scale, granted, DynView::plain(view))
            .map_err(|_| WindowRefused::Platform)?,
    );
    editor.set_declared_min_size(min_size);
    Ok(editor)
}

pub(crate) type BuiltEditorState = (
    Box<MorfEditor<DynView>>,
    PluginWindowManager,
    EditorWindows,
    (u32, u32),
);

/// Editor geometry, scaling, and docking configuration for [`build_editor_state`].
pub(crate) struct EditorOpenConfig {
    pub(crate) size: (u32, u32),
    pub(crate) min: (u32, u32),
    pub(crate) max: Option<(u32, u32)>,
    pub(crate) scale: f64,
    pub(crate) host_scale_override: Option<f64>,
    pub(crate) host_bounds: Option<morf::HostBounds>,
    pub(crate) bounds_handle: EditorBoundsHandle,
    pub(crate) dock: Option<crate::dock::EditorDock>,
    pub(crate) is_top_level: bool,
    pub(crate) embedded_dock_stub: bool,
    pub(crate) present_counter: Option<Arc<AtomicU64>>,
}

pub(crate) fn build_editor_state(
    win: NativeWindow,
    cfg: &EditorOpenConfig,
    context: PluginContext,
    build: &BuildView,
) -> Result<BuiltEditorState, WindowError> {
    let is_docked = win.dock_edge().is_some();
    let caps = win.window_caps();
    let eff_scale = cfg.host_scale_override.unwrap_or(cfg.scale);
    let dyn_min = cfg.bounds_handle.effective_min_size();
    let eff_min = (cfg.min.0.max(dyn_min.0), cfg.min.1.max(dyn_min.1));
    let eff_max = cfg
        .max
        .map(|(mw, mh)| (mw.max(eff_min.0), mh.max(eff_min.1)));
    let wa = win
        .work_area_for_scale(eff_scale)
        .map(|(_, _, w, h)| (w, h));
    let init_size = if is_docked {
        cfg.size
    } else {
        clamp_size_to_bounds(cfg.size, eff_min, eff_max, wa)
    };
    let win_handle = EditorWindows::new_with_dock(caps, cfg.dock.clone());
    win_handle.inner.borrow_mut().hosted_macos = cfg!(target_os = "macos") && !cfg.is_top_level;
    let granted = win.granted_backdrop();
    let wh_for_build = win_handle.clone();
    let host_for_xkb = context.clone();
    let host_for_scale = context.clone();
    let host_for_resize = context.clone();
    let self_resize_cell = win_handle.self_resize_cell();
    let user_scale = cfg.bounds_handle.user_scale_override();
    let (host_bounds, is_top_level, embedded_dock_stub) =
        (cfg.host_bounds, cfg.is_top_level, cfg.embedded_dock_stub);
    let dock = cfg.dock.clone();
    // A docked strip is too thin for the card; the embedded editor shows it.
    let updates = (!is_docked)
        .then(UpdatePrompt::for_current_plugin)
        .flatten();
    let update_checker = updates
        .as_ref()
        .map(|prompt| (prompt.checker(), prompt.wake_slot()));
    let mut ed = Box::new(MorfEditor::from_window_with_compute_and_host_scale(
        win,
        init_size.0,
        init_size.1,
        eff_scale,
        cfg.host_scale_override,
        granted,
        win_handle.compute(),
        move |_| {
            let built = build(context, wh_for_build);
            let wrapped = match (embedded_dock_stub, dock) {
                (true, Some(d)) => crate::dock::wrap_embedded_view(built, d),
                _ => built,
            };
            let host_resize: Option<Box<dyn FnMut(u32, u32) -> bool>> = if is_docked {
                None
            } else if is_top_level {
                Some(Box::new(move |w, h| {
                    self_resize_cell.set(Some((w, h)));
                    true
                }))
            } else {
                Some(Box::new(move |w, h| host_for_resize.request_resize(w, h)))
            };
            DynView {
                inner: wrapped,
                fallback_bounds: host_bounds,
                suppress_host_bounds: is_docked,
                host_resize,
                updates,
            }
        },
    )?);
    if let Some((checker, slot)) = update_checker {
        let wake = ed.wake_handle();
        let _ = slot.set(Box::new(move || wake.wake()));
        let wake = ed.wake_handle();
        checker.check_if_due(move || wake.wake());
    }
    if let Some(us) = user_scale {
        ed.set_user_scale_override(Some(us));
    }
    if is_top_level {
        ed.window_role = crate::editor::WindowRole::TopLevel;
    }
    let route = if is_top_level {
        moose_core::diagnostics::UiSurfaceRoute::Standalone
    } else {
        moose_core::diagnostics::UiSurfaceRoute::Embedded
    };
    ed.set_ui_health_identity(moose_core::diagnostics::UiWindowRole::Main, route, 0);
    ed.set_intent_cell(win_handle.intent_cell());
    let diag_slot = win_handle.diag_session_slot();
    ed.set_diag_session_slot(Rc::clone(&diag_slot));
    let action_scope = ed.action_scope();
    win_handle.attach_action_scope(action_scope.clone());
    ed.on_passed_xkb_key(move |[keycode, keysym, mods], pressed| {
        let _ = host_for_xkb.forward_xkb_key(keycode, keysym, mods, pressed);
    });
    if !is_top_level && !is_docked {
        ed.on_unsolicited_scale_changed_checked(move |prev_scale, new_scale, (lw, lh)| {
            host_for_scale.window_rescaled(new_scale);
            let accepted = host_for_scale.request_resize(lw, lh);
            if !accepted {
                host_for_scale.window_rescaled(prev_scale);
            }
            accepted
        });
    }
    ed.set_declared_min_size(if is_docked { (1, 1) } else { eff_min });
    ed.set_max_size(if is_docked { None } else { eff_max });
    ed.set_present_counter(cfg.present_counter.clone());
    let mut mgr = PluginWindowManager::new(caps);
    mgr.attach_diag_session_slot(diag_slot);
    mgr.attach_action_scope(action_scope);
    Ok((ed, mgr, win_handle, init_size))
}

fn emit_open_error_ui_health(
    session: &moose_core::diagnostics::SessionHandle,
    record: moose_core::diagnostics::UiHealthRecord,
) {
    #[cfg(test)]
    if OPEN_ERROR_UI_HEALTH_TEST_SINK.with(|slot| {
        if let Some(sink) = slot.borrow().as_ref() {
            sink.borrow_mut().push(record.clone());
            true
        } else {
            false
        }
    }) {
        return;
    }
    let _ = session.record_ui_health(record);
}

#[cfg(test)]
thread_local! {
    static OPEN_ERROR_UI_HEALTH_TEST_SINK: std::cell::RefCell<
        Option<std::rc::Rc<std::cell::RefCell<Vec<moose_core::diagnostics::UiHealthRecord>>>>,
    > = const { std::cell::RefCell::new(None) };
}

struct EmbeddedEditor {
    slot_key: u64,
    alive: Arc<AtomicBool>,
    ed: Box<MorfEditor<DynView>>,
    mgr: PluginWindowManager,
    win_handle: EditorWindows,
    last: Instant,
    on_native_close: Option<Arc<dyn Fn() + Send + Sync>>,
    main_embedded_wake_attached: bool,
    #[cfg(target_os = "linux")]
    fd_mux: Option<morf_os::EventFdMux>,
    #[cfg(target_os = "macos")]
    mac_child_pump: Option<morf_os::MainThreadPump>,
}

fn pump_embedded_slot_by_key(
    key: u64,
    alive: &AtomicBool,
    mailbox: &Arc<EditorMailbox>,
) -> morf_os::EmbeddedWakeOutcome {
    if !alive.load(Ordering::Acquire) {
        return morf_os::EmbeddedWakeOutcome::Idle;
    }
    let Some(mut host) = edit_table(|t| t.windows.remove(&key)).flatten() else {
        return if alive.load(Ordering::Acquire) {
            morf_os::EmbeddedWakeOutcome::Reentrant
        } else {
            morf_os::EmbeddedWakeOutcome::Idle
        };
    };
    let wake_delay = host.pump(mailbox);
    if !alive.load(Ordering::Acquire) {
        host.close_all(mailbox);
        return morf_os::EmbeddedWakeOutcome::Idle;
    }
    // If a reentrant `show()`/`hide()` arrived while `host` was checked out of `EMBEDDED_TABLE`,
    // deliver the pending visibility update immediately on unwind before reinserting `host`.
    let pending_vis_follow_up = if mailbox.visibility_dirty.swap(false, Ordering::AcqRel) {
        let visible = mailbox.host_visible.load(Ordering::Acquire);
        host.ed.set_visible(visible);
        host.mgr.set_host_visibility(visible);
        true
    } else {
        false
    };
    let _ = edit_table(|t| {
        t.windows.insert(key, host);
    });
    if pending_vis_follow_up {
        return morf_os::EmbeddedWakeOutcome::ActiveAfter(Duration::ZERO);
    }
    match wake_delay {
        Some(delay) => morf_os::EmbeddedWakeOutcome::ActiveAfter(delay),
        None => morf_os::EmbeddedWakeOutcome::Idle,
    }
}

impl EmbeddedEditor {
    #[cfg(target_os = "macos")]
    fn wake_delay(&self) -> Duration {
        let ms = (self.ed.refresh_interval() * 1000.0)
            .ceil()
            .clamp(4.0, 50.0) as u64;
        Duration::from_millis(ms)
    }

    fn pump(&mut self, mailbox: &Arc<EditorMailbox>) -> Option<Duration> {
        #[cfg(target_os = "linux")]
        if let Some(mux) = &mut self.fd_mux {
            mux.drain_timer();
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        mailbox.apply_to(&mut self.ed, &mut self.mgr);
        let ticked = self.ed.tick(dt).unwrap_or(false);
        let child_active = step_windows(
            &mut self.ed,
            &mut self.mgr,
            &self.win_handle,
            mailbox,
            dt,
            None,
        );
        if ticked {
            let _ = self.ed.take_user_intent();
        }
        let now_wake = Instant::now();
        let _ = mailbox.flush_persisted_size_if_due(now_wake);
        let wake_delay = family_wake_delay(&self.ed, &self.mgr, mailbox, child_active, now_wake);
        self.sync_child_wake(mailbox, wake_delay);
        if self.ed.close_requested()
            && let Some(cb) = self.on_native_close.take()
        {
            cb();
        }
        wake_delay
    }

    fn sync_child_wake(&mut self, mailbox: &Arc<EditorMailbox>, wake_delay: Option<Duration>) {
        #[cfg(target_os = "linux")]
        if let Some(mux) = &mut self.fd_mux {
            let mut entries = Vec::with_capacity(self.mgr.count());
            self.mgr.collect_fd_entries(&mut entries);
            mux.sync_children(&entries);
            mux.set_wake_after(wake_delay);
        }

        #[cfg(target_os = "macos")]
        {
            // Keep an event-driven `CFRunLoopSource` waker attached to `MorfNativeView` for the
            // embedded editor's entire open lifetime even when `mgr.count() == 0` and
            // `wake_delay.is_none()` (detached AUv2 open). When idle, `set_next_fire(None)` disarms
            // the `CFRunLoopTimer` to `FAR_FUTURE_CFA` (0 Hz CPU) while guaranteeing that
            // `viewDidMoveToWindow`, `Expose`, `Resize`, and input events ALWAYS wake the pump.
            if !self
                .mac_child_pump
                .as_ref()
                .is_some_and(morf_os::MainThreadPump::is_active)
                && morf_os::MainThreadPump::is_supported()
            {
                let key = self.slot_key;
                let alive = Arc::clone(&self.alive);
                let mb = Arc::clone(mailbox);
                let step_delay = self.wake_delay();
                self.mac_child_pump = morf_os::MainThreadPump::spawn(
                    |_waker| (),
                    move |()| {
                        if !alive.load(Ordering::Acquire) {
                            return morf_os::MainThreadStep::Close;
                        }
                        match pump_embedded_slot_by_key(key, &alive, &mb) {
                            morf_os::EmbeddedWakeOutcome::Active => {
                                morf_os::MainThreadStep::After(step_delay)
                            }
                            morf_os::EmbeddedWakeOutcome::ActiveAfter(delay) => {
                                morf_os::MainThreadStep::After(delay)
                            }
                            morf_os::EmbeddedWakeOutcome::Idle
                            | morf_os::EmbeddedWakeOutcome::Reentrant => {
                                morf_os::MainThreadStep::Idle
                            }
                        }
                    },
                )
                .ok();
            }
            if let Some(pump) = &self.mac_child_pump {
                let waker = pump.waker();
                // Attach the shared pump waker to the main embedded editor view too so
                // `viewDidMoveToWindow` / `Expose` / `Resize` / input events always wake the pump
                // and occlusion tracking sees the main editor's visibility.
                self.ed
                    .window_mut()
                    .set_main_thread_waker(Some(waker.clone()));
                if self.mgr.count() > 0 {
                    self.mgr.attach_main_thread_waker(&waker);
                }
                pump.set_next_fire(wake_delay);
            }
        }

        if !self.main_embedded_wake_attached {
            let key = self.slot_key;
            let alive = Arc::clone(&self.alive);
            let mb = Arc::clone(mailbox);
            self.ed
                .window_mut()
                .set_embedded_wake_callback(Some(Arc::new(move || {
                    pump_embedded_slot_by_key(key, &alive, &mb)
                })));
            self.main_embedded_wake_attached = true;
        }
        self.ed.window_mut().set_embedded_wake_delay(wake_delay);

        if self.mgr.count() > 0 {
            let key = self.slot_key;
            let alive = Arc::clone(&self.alive);
            let mb = Arc::clone(mailbox);
            self.mgr.sync_embedded_wake(
                move || {
                    let alive = Arc::clone(&alive);
                    let mb = Arc::clone(&mb);
                    Arc::new(move || pump_embedded_slot_by_key(key, &alive, &mb))
                },
                wake_delay,
            );
        }
    }

    fn final_size(&self) -> (u32, u32) {
        self.ed.clamp_logical_size(self.ed.logical_size())
    }
    fn close_all(&mut self, mailbox: &EditorMailbox) {
        self.alive.store(false, Ordering::Release);
        #[cfg(target_os = "linux")]
        if let Some(mux) = &mut self.fd_mux {
            mux.set_wake_after(None);
            mux.sync_children(&[]);
        }
        #[cfg(target_os = "macos")]
        {
            self.ed.window_mut().set_main_thread_waker(None);
            self.mac_child_pump = None;
        }
        self.ed.window_mut().set_embedded_wake_callback(None);
        self.main_embedded_wake_attached = false;
        self.mgr.detach_embedded_wake();
        self.mgr.close_all();
        mailbox.plugin_window_count.store(0, Ordering::Release);
    }
}

#[derive(Default)]
struct OwnerTable {
    windows: HashMap<u64, EmbeddedEditor>,
    retired: Arc<Mutex<Vec<u64>>>,
}
impl OwnerTable {
    fn take_retired(&mut self) -> Vec<EmbeddedEditor> {
        let keys = {
            let mut r = lock_unpoison(&self.retired);
            if r.is_empty() {
                return Vec::new();
            }
            std::mem::take(&mut *r)
        };
        keys.into_iter()
            .filter_map(|k| self.windows.remove(&k))
            .collect()
    }
}

thread_local! { static EMBEDDED_TABLE: RefCell<OwnerTable> = RefCell::default(); }
static NEXT_EMBEDDED_KEY: AtomicU64 = AtomicU64::new(1);

fn edit_table<R>(f: impl FnOnce(&mut OwnerTable) -> R) -> Option<R> {
    let (out, stale) = EMBEDDED_TABLE
        .try_with(|t| {
            let mut t = t.borrow_mut();
            let out = f(&mut t);
            (out, t.take_retired())
        })
        .ok()?;
    drop(stale);
    Some(out)
}

struct EmbeddedSlot {
    key: u64,
    alive: Arc<AtomicBool>,
    /// The host polls it via `Editor::event_fd`, which exists on unix only.
    #[cfg_attr(not(unix), allow(dead_code))]
    fd: Option<i32>,
    owner: ThreadId,
    retired: Arc<Mutex<Vec<u64>>>,
    mailbox: Arc<EditorMailbox>,
}

impl EmbeddedSlot {
    fn adopt(mut host: EmbeddedEditor, mailbox: Arc<EditorMailbox>) -> Self {
        let key = NEXT_EMBEDDED_KEY.fetch_add(1, Ordering::Relaxed);
        let owner = std::thread::current().id();
        host.slot_key = key;
        let alive = Arc::clone(&host.alive);
        #[cfg(target_os = "linux")]
        let fd = match host.ed.window().event_fd() {
            Some(raw) => match morf_os::EventFdMux::new(Some(raw)) {
                Some(mux) => {
                    let mux_fd = mux.raw_fd();
                    host.fd_mux = Some(mux);
                    Some(mux_fd)
                }
                None => Some(raw),
            },
            None => None,
        };
        #[cfg(not(target_os = "linux"))]
        let fd = host.ed.window().event_fd();
        let initial_wake = family_wake_delay(&host.ed, &host.mgr, &mailbox, false, Instant::now());
        host.sync_child_wake(&mailbox, initial_wake);
        let retired = edit_table(|t| {
            t.windows.insert(key, host);
            Arc::clone(&t.retired)
        })
        .unwrap_or_default();
        Self {
            key,
            alive,
            fd,
            owner,
            retired,
            mailbox,
        }
    }
    fn with<R>(&self, f: impl FnOnce(&mut EmbeddedEditor) -> R) -> Option<R> {
        let mut host = edit_table(|t| t.windows.remove(&self.key))??;
        let out = f(&mut host);
        // Drain any reentrant `show()`/`hide()` latched while `host` was checked out.
        while self.mailbox.visibility_dirty.swap(false, Ordering::AcqRel) {
            let visible = self.mailbox.host_visible.load(Ordering::Acquire);
            host.ed.set_visible(visible);
            host.mgr.set_host_visibility(visible);
        }
        let _ = edit_table(|t| {
            t.windows.insert(self.key, host);
        });
        Some(out)
    }
}

impl Drop for EmbeddedSlot {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if std::thread::current().id() == self.owner {
            if let Some(Some(mut h)) = edit_table(|t| t.windows.remove(&self.key)) {
                h.close_all(&self.mailbox);
            }
        } else {
            lock_unpoison(&self.retired).push(self.key);
        }
    }
}

struct OpenOpts {
    title: String,
    editor: EditorOpenConfig,
    dock: Option<DockOptions>,
    backdrop: Backdrop,
    headless_work_area: Option<(i32, i32, u32, u32)>,
    headless_caps: Option<WindowCaps>,
    on_native_close: Option<Arc<dyn Fn() + Send + Sync>>,
}

pub(crate) type BuildView = dyn Fn(PluginContext, EditorWindows) -> Box<dyn View> + Send + Sync;
type WakeHook = dyn Fn(Option<WakeHandle>) + Send + Sync;
type CloseSizeHook = dyn Fn((u32, u32)) + Send + Sync;
type CloseHook = dyn Fn() + Send + Sync;
type ScaleSyncHook = dyn Fn() -> Option<f32> + Send + Sync;
type BackdropHook = dyn Fn() -> Backdrop + Send + Sync;
type TopLevelBackdropHook = dyn Fn(Option<Backdrop>) + Send + Sync;

#[derive(Clone)]
pub(crate) struct DetachedSpec {
    pub(crate) title: &'static str,
    pub(crate) size: (u32, u32),
    pub(crate) min: (u32, u32),
    pub(crate) max: Option<(u32, u32)>,
    pub(crate) aspect_ratio: Option<(u32, u32)>,
    pub(crate) host_bounds: Option<morf::HostBounds>,
    pub(crate) bounds_handle: EditorBoundsHandle,
    pub(crate) backdrop: Backdrop,
    pub(crate) build: Arc<BuildView>,
    pub(crate) wake_slot: WakeSlot,
    pub(crate) diag_session: Option<moose_core::diagnostics::SessionHandle>,
    pub(crate) diag_session_explicit: bool,
    pub(crate) present_counter: Option<Arc<AtomicU64>>,
}

/// Bounded stack size (8 MiB) for background editor threads (Linux X11 / floating Wayland / headless).
const EDITOR_THREAD_STACK_SIZE: usize = 8 * 1024 * 1024;
/// Bounded wait for background editor thread startup so a stuck open never wedges the host UI thread.
const EDITOR_THREAD_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Bounded wait for background editor thread teardown so close never deadlocks the host UI thread.
const EDITOR_THREAD_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// Bounded wait for a threaded editor to answer a synchronous host `on_host_key` query
/// without risking a deadlock if the editor thread is exiting or blocked.
const HOST_KEY_REPLY_TIMEOUT: Duration = Duration::from_millis(250);

struct ThreadExitSignal {
    done: Arc<(Mutex<bool>, Condvar)>,
    mailbox: Arc<EditorMailbox>,
}

impl Drop for ThreadExitSignal {
    fn drop(&mut self) {
        self.mailbox.stop.store(true, Ordering::Release);
        self.mailbox.cancel_pending_host_keys();
        *lock_unpoison(&self.done.0) = true;
        self.done.1.notify_all();
    }
}

fn wait_thread_done(done: &(Mutex<bool>, Condvar), timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut finished = lock_unpoison(&done.0);
    while !*finished {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if rem.is_zero() {
            return false;
        }
        let (guard, res) = done
            .1
            .wait_timeout(finished, rem)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        finished = guard;
        if res.timed_out() {
            return *finished;
        }
    }
    true
}

/// Maps a host [`RawWindowHandle`] to host-thread [`ParentWindow`] embedding when the target OS
/// requires host-thread UI ownership (macOS AppKit main thread, Win32 embedded child HWND to avoid
/// cross-thread `WS_CHILD` AB-BA deadlocks, and Wayland shared/nested surfaces).
fn embedded_parent(parent: RawWindowHandle) -> Option<ParentWindow> {
    match parent {
        RawWindowHandle::WaylandSurface { display, surface } => {
            Some(ParentWindow::from_wl_display_and_surface(display, surface))
        }
        RawWindowHandle::WaylandNested { socket, token } => {
            Some(ParentWindow::from_wayland_nested(socket, token))
        }
        RawWindowHandle::AppKit(view) => Some(ParentWindow::from_ns_view(view)),
        RawWindowHandle::Win32(hwnd) if !hwnd.is_null() => {
            Some(ParentWindow::from_win32_hwnd(hwnd))
        }
        _ => None,
    }
}

enum ActiveEditor {
    Threaded {
        mailbox: Arc<EditorMailbox>,
        wake: WakeHandle,
        thread: JoinHandle<()>,
        done: Arc<(Mutex<bool>, Condvar)>,
    },
    Embedded(EmbeddedSlot),
}

impl ActiveEditor {
    fn mailbox(&self) -> &EditorMailbox {
        match self {
            Self::Threaded { mailbox, .. } => mailbox,
            Self::Embedded(slot) => &slot.mailbox,
        }
    }
}

const EDITOR_SIZE_WIDTH_ID: u32 = 0;
const EDITOR_SIZE_HEIGHT_ID: u32 = 1;
const EDITOR_SIZE_WIDTH_KEY: &str = "editor_width";
const EDITOR_SIZE_HEIGHT_KEY: &str = "editor_height";
const MAX_PERSISTED_LOGICAL_PX: u32 = 16_384;

#[derive(Default)]
struct EditorSizePrefs {
    width: AtomicU32,
    height: AtomicU32,
}

impl EditorSizePrefs {
    fn sanitize_px(value: f64) -> u32 {
        if !value.is_finite() || value <= 0.0 {
            0
        } else {
            value
                .round()
                .clamp(1.0, f64::from(MAX_PERSISTED_LOGICAL_PX)) as u32
        }
    }

    fn size(&self) -> Option<(u32, u32)> {
        let w = self.width.load(Ordering::Acquire);
        let h = self.height.load(Ordering::Acquire);
        (w > 0 && h > 0).then_some((w, h))
    }

    fn info(id: u32, name: &'static str) -> ParamInfo {
        ParamInfo {
            id,
            name,
            short_name: name,
            group: "",
            range: ParamRange::Linear {
                min: 0.0,
                max: f64::from(MAX_PERSISTED_LOGICAL_PX),
            },
            default_plain: 0.0,
            flags: ParamFlags::empty(),
            unit: ParamUnit::None,
            kind: ParamValueKind::Int,
            midi_map: None,
            midi_channel: None,
        }
    }
}

impl moose_params::__private::Sealed for EditorSizePrefs {}

impl MooseParams for EditorSizePrefs {
    fn param_infos(&self) -> Vec<ParamInfo> {
        vec![
            Self::info(EDITOR_SIZE_WIDTH_ID, EDITOR_SIZE_WIDTH_KEY),
            Self::info(EDITOR_SIZE_HEIGHT_ID, EDITOR_SIZE_HEIGHT_KEY),
        ]
    }

    fn param_string_ids(&self) -> Vec<(u32, String)> {
        vec![
            (EDITOR_SIZE_WIDTH_ID, "editor_width".to_owned()),
            (EDITOR_SIZE_HEIGHT_ID, "editor_height".to_owned()),
        ]
    }

    fn count(&self) -> usize {
        2
    }

    fn get_normalized(&self, id: u32) -> Option<f64> {
        Some(self.get_plain(id)? / f64::from(MAX_PERSISTED_LOGICAL_PX))
    }

    fn set_normalized(&self, id: u32, value: f64) {
        self.set_plain(id, value * f64::from(MAX_PERSISTED_LOGICAL_PX));
    }

    fn get_plain(&self, id: u32) -> Option<f64> {
        match id {
            EDITOR_SIZE_WIDTH_ID => Some(f64::from(self.width.load(Ordering::Acquire))),
            EDITOR_SIZE_HEIGHT_ID => Some(f64::from(self.height.load(Ordering::Acquire))),
            _ => None,
        }
    }

    fn set_plain(&self, id: u32, value: f64) {
        let px = Self::sanitize_px(value);
        match id {
            EDITOR_SIZE_WIDTH_ID => self.width.store(px, Ordering::Release),
            EDITOR_SIZE_HEIGHT_ID => self.height.store(px, Ordering::Release),
            _ => {}
        }
    }

    fn format_value(&self, id: u32, value: f64) -> Option<String> {
        matches!(id, EDITOR_SIZE_WIDTH_ID | EDITOR_SIZE_HEIGHT_ID)
            .then(|| format!("{}", Self::sanitize_px(value)))
    }

    fn parse_value(&self, id: u32, text: &str) -> Option<f64> {
        matches!(id, EDITOR_SIZE_WIDTH_ID | EDITOR_SIZE_HEIGHT_ID)
            .then(|| text.trim().parse::<f64>().ok())
            .flatten()
            .filter(|v| v.is_finite())
            .map(|v| f64::from(Self::sanitize_px(v)))
    }

    fn snap_smoothers(&self) {}
    fn set_sample_rate(&self, _sample_rate: f64) {}
    fn serialize_persist(&self) -> Vec<u8> {
        Vec::new()
    }

    fn collect_values(&self) -> (Vec<u32>, Vec<f64>) {
        (
            vec![EDITOR_SIZE_WIDTH_ID, EDITOR_SIZE_HEIGHT_ID],
            vec![
                f64::from(self.width.load(Ordering::Acquire)),
                f64::from(self.height.load(Ordering::Acquire)),
            ],
        )
    }

    fn restore_values(&self, entries: &[(u32, f64)]) {
        for &(id, value) in entries {
            self.set_plain(id, value);
        }
    }
}

const PERSISTED_SIZE_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Default)]
struct PersistedSizeState {
    last_saved: Option<(u32, u32)>,
    opened_size: Option<(u32, u32)>,
    first_visible_shown: bool,
    resized_since_open: bool,
    pending: Option<(u32, u32)>,
    flush_at: Option<Instant>,
}

struct PersistedEditorSize {
    prefs: Prefs<EditorSizePrefs>,
    state: Mutex<PersistedSizeState>,
    io_lock: Mutex<()>,
}

impl PersistedEditorSize {
    fn from_prefs(prefs: Prefs<EditorSizePrefs>) -> Self {
        let loaded = prefs.store().params().size();
        Self {
            prefs,
            state: Mutex::new(PersistedSizeState {
                last_saved: loaded,
                ..PersistedSizeState::default()
            }),
            io_lock: Mutex::new(()),
        }
    }

    fn open(vendor: &str, plugin: &str) -> Option<Self> {
        Prefs::<EditorSizePrefs>::open(vendor, plugin)
            .ok()
            .map(Self::from_prefs)
    }

    fn at(path: PathBuf) -> Option<Self> {
        Prefs::<EditorSizePrefs>::at(path)
            .ok()
            .map(Self::from_prefs)
    }

    fn loaded_size(&self) -> Option<(u32, u32)> {
        self.prefs.store().params().size()
    }

    fn note_opened(&self, opened_fitted: (u32, u32)) {
        if opened_fitted.0 == 0 || opened_fitted.1 == 0 {
            return;
        }
        let mut state = lock_unpoison(&self.state);
        state.opened_size = Some(opened_fitted);
        state.first_visible_shown = false;
        state.resized_since_open = false;
        state.pending = None;
        state.flush_at = None;
    }

    fn note_first_visible(&self, visible_fitted: (u32, u32)) {
        let mut state = lock_unpoison(&self.state);
        if state.first_visible_shown {
            return;
        }
        state.first_visible_shown = true;
        if visible_fitted.0 > 0 && visible_fitted.1 > 0 {
            state.opened_size = Some(visible_fitted);
        }
        state.resized_since_open = false;
        state.pending = None;
        state.flush_at = None;
    }

    fn note_resized(&self, fitted: (u32, u32), now: Instant) -> bool {
        if fitted.0 == 0 || fitted.1 == 0 {
            return false;
        }
        let mut state = lock_unpoison(&self.state);
        // Gate pre-first-visible host-attach size echoes so transient DAW attach bounds cannot
        // overwrite the user's persisted size before the editor has shown its first visible frame.
        if !state.first_visible_shown {
            return false;
        }
        if !state.resized_since_open && state.opened_size == Some(fitted) {
            return false;
        }
        state.resized_since_open = true;
        if state.last_saved == Some(fitted) {
            state.pending = None;
            state.flush_at = None;
            return false;
        }
        state.pending = Some(fitted);
        state.flush_at = Some(now + PERSISTED_SIZE_DEBOUNCE);
        true
    }

    fn pending_delay(&self, now: Instant) -> Option<Duration> {
        lock_unpoison(&self.state)
            .flush_at
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    fn is_flush_due(&self, now: Instant) -> bool {
        lock_unpoison(&self.state)
            .flush_at
            .is_some_and(|deadline| now >= deadline)
    }

    fn flush_if_due(&self, now: Instant, latest_fitted: Option<(u32, u32)>) -> bool {
        let target = {
            let mut state = lock_unpoison(&self.state);
            let Some(deadline) = state.flush_at else {
                return false;
            };
            if now < deadline {
                return false;
            }
            let target = latest_fitted
                .filter(|&(w, h)| w > 0 && h > 0)
                .or(state.pending);
            state.pending = None;
            state.flush_at = None;
            match target {
                Some(sz) if state.last_saved != Some(sz) => sz,
                _ => return false,
            }
        };
        self.write_pair_to_disk(target)
    }

    fn flush_on_close(&self, final_fitted: (u32, u32), explicit_initial_size: bool) -> bool {
        if final_fitted.0 == 0 || final_fitted.1 == 0 {
            return false;
        }
        let should_write = {
            let mut state = lock_unpoison(&self.state);
            state.pending = None;
            state.flush_at = None;
            state.first_visible_shown
                && (state.resized_since_open
                    || (!explicit_initial_size && state.last_saved.is_none()))
                && state.last_saved != Some(final_fitted)
        };
        if !should_write {
            return false;
        }
        self.write_pair_to_disk(final_fitted)
    }

    fn write_pair_to_disk(&self, size: (u32, u32)) -> bool {
        if size.0 == 0 || size.1 == 0 {
            return false;
        }
        let _io = lock_unpoison(&self.io_lock);
        if lock_unpoison(&self.state).last_saved == Some(size) {
            return false;
        }
        let Ok(mut file) = PrefsFile::at(self.prefs.path()) else {
            return false;
        };
        // Force both keys into `PrefsFile::changed` so `PrefsFile::save` always replaces
        // `(editor_width, editor_height)` as an atomic pair rather than merging one unchanged
        // axis with another instance's newer write on disk.
        file.set(EDITOR_SIZE_WIDTH_KEY, 0.0_f64);
        file.set(EDITOR_SIZE_WIDTH_KEY, f64::from(size.0));
        file.set(EDITOR_SIZE_HEIGHT_KEY, 0.0_f64);
        file.set(EDITOR_SIZE_HEIGHT_KEY, f64::from(size.1));
        if file.save().is_ok() {
            lock_unpoison(&self.state).last_saved = Some(size);
            true
        } else {
            false
        }
    }
}

/// A complete resizable moose [`Editor`]: host-thread driven (`Embedded`) on macOS AppKit,
/// embedded Win32 child HWNDs, and embedded Wayland, and threaded (8 MiB stack, 0 Hz sleep) on
/// Linux X11, floating Wayland, and headless tests.
pub struct PluginEditor {
    title: &'static str,
    size: (u32, u32),
    explicit_initial_size: bool,
    persisted_size: Option<Arc<PersistedEditorSize>>,
    min: (u32, u32),
    max: Option<(u32, u32)>,
    aspect_ratio: Option<(u32, u32)>,
    scale: f64,
    host_scale_override: Option<f64>,
    host_bounds: Option<morf::HostBounds>,
    bounds_handle: EditorBoundsHandle,
    docking: Option<crate::dock::DockAttachment>,
    detached_dock_ctrl: Option<crate::dock::EditorDock>,
    build: Arc<BuildView>,
    wake_slot: WakeSlot,
    wake_token: Option<WakeToken>,
    on_wake: Option<Arc<WakeHook>>,
    on_close_size: Option<Arc<CloseSizeHook>>,
    on_close: Option<Arc<CloseHook>>,
    can_maximize_override: Option<bool>,
    scale_sync: Option<Arc<ScaleSyncHook>>,
    dynamic_backdrop: Option<Arc<BackdropHook>>,
    on_top_level_backdrop: Option<Arc<TopLevelBackdropHook>>,
    backdrop: Backdrop,
    is_top_level: bool,
    last_transient: Option<String>,
    last_activation_token: Option<String>,
    active_ctx: Option<PluginContext>,
    active: Option<ActiveEditor>,
    diag_session: Option<moose_core::diagnostics::SessionHandle>,
    diag_session_explicit: bool,
    present_counter: Option<Arc<AtomicU64>>,
    lifecycle: moose_core::EditorLifecycle,
}

impl Debug for PluginEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginEditor")
            .field("title", &self.title)
            .field("size", &self.size)
            .field("can_resize", &self.can_resize())
            .field("open", &self.is_open())
            .finish()
    }
}

impl PluginEditor {
    /// `view` builds the editor's view on the editor thread from the host context.
    pub fn new<V: View + 'static>(
        title: &'static str,
        size: (u32, u32),
        min: (u32, u32),
        view: impl Fn(PluginContext) -> V + Send + Sync + 'static,
    ) -> Self {
        Self::new_with_windows(title, size, min, move |ctx, _| view(ctx))
    }

    /// Like [`Self::new`], also passing an editor-thread [`EditorWindows`] handle so the view can open
    /// plugin-owned floating windows or control docking from user input events.
    pub fn new_with_windows<V: View + 'static>(
        title: &'static str,
        size: (u32, u32),
        min: (u32, u32),
        view: impl Fn(PluginContext, EditorWindows) -> V + Send + Sync + 'static,
    ) -> Self {
        moose_core::editor::register_standalone_window_host(
            crate::standalone::standalone_window_host,
        );
        let min = (min.0.max(1), min.1.max(1));
        let size = (size.0.max(min.0), size.1.max(min.1));
        let build = move |ctx: PluginContext, wins: EditorWindows| -> Box<dyn View> {
            Box::new(view(ctx, wins))
        };
        Self {
            title,
            size,
            explicit_initial_size: false,
            persisted_size: None,
            min,
            max: None,
            aspect_ratio: None,
            scale: 1.0,
            host_scale_override: None,
            host_bounds: None,
            bounds_handle: EditorBoundsHandle::with_min_size(min),
            docking: None,
            detached_dock_ctrl: None,
            build: Arc::new(build),
            wake_slot: WakeSlot::new(),
            wake_token: None,
            on_wake: None,
            on_close_size: None,
            on_close: None,
            can_maximize_override: None,
            scale_sync: None,
            dynamic_backdrop: None,
            on_top_level_backdrop: None,
            backdrop: Backdrop::Opaque,
            is_top_level: false,
            last_transient: None,
            last_activation_token: None,
            active_ctx: None,
            active: None,
            diag_session: None,
            diag_session_explicit: false,
            present_counter: None,
            lifecycle: moose_core::EditorLifecycle::new(),
        }
    }

    /// Explicitly binds this editor (and any open main/popup views and `EditorWindows`) to
    /// `session`, ensuring `moose_core::diagnostics::current_session()` resolves strictly to the
    /// owning plugin instance across main and child popup frames.
    pub fn bind_diagnostics_session(&mut self, session: moose_core::diagnostics::SessionHandle) {
        self.diag_session = Some(session.clone());
        self.diag_session_explicit = true;
        self.sync_docking_spec();
        match &self.active {
            Some(ActiveEditor::Embedded(slot)) => {
                let _ = slot.with(|h| {
                    h.ed.bind_diagnostics_session(session.clone());
                    h.win_handle.bind_diagnostics_session(session.clone());
                    h.mgr.bind_diagnostics_session(session.clone());
                });
            }
            Some(ActiveEditor::Threaded { mailbox, wake, .. }) => {
                lock_unpoison(&mailbox.cold).diag_session = Some(session);
                wake.wake();
            }
            None => {}
        }
    }

    /// Constructs a [`PluginEditor`] directly from a declarative [`morf::HostBounds`] contract
    /// (wiring `min`, `default`, `max`, `policy`, auto-derived `Proportional` aspect ratio,
    /// `can_resize()`, and the built-in MORF window resize grip).
    pub fn from_bounds<V: View + 'static>(
        title: &'static str,
        bounds: morf::HostBounds,
        view: impl Fn(PluginContext) -> V + Send + Sync + 'static,
    ) -> Self {
        Self::from_bounds_with_windows(title, bounds, move |ctx, _| view(ctx))
    }

    /// Like [`Self::from_bounds`], also passing an editor-thread [`EditorWindows`] handle.
    pub fn from_bounds_with_windows<V: View + 'static>(
        title: &'static str,
        bounds: morf::HostBounds,
        view: impl Fn(PluginContext, EditorWindows) -> V + Send + Sync + 'static,
    ) -> Self {
        Self::new_with_windows(title, bounds.default, bounds.min, view).with_bounds(bounds)
    }

    /// Applies a declarative [`morf::HostBounds`] contract (`min`, `default`, `max`,
    /// `aspect_ratio`, fit scale, and built-in resize grip) to this [`PluginEditor`].
    #[must_use]
    pub fn with_bounds(mut self, bounds: morf::HostBounds) -> Self {
        let min = (bounds.min.0.max(1), bounds.min.1.max(1));
        let max = bounds
            .max
            .filter(|(w, h)| *w > 0 && *h > 0)
            .map(|(w, h)| (w.max(min.0), h.max(min.1)));
        let default_clamped = bounds.clamp_size(bounds.default.0 as f32, bounds.default.1 as f32);
        self.min = min;
        self.size = if self.explicit_initial_size {
            bounds.clamp_size(self.size.0 as f32, self.size.1 as f32)
        } else {
            default_clamped
        };
        self.max = max;
        self.aspect_ratio = bounds.aspect_ratio.filter(|(w, h)| *w > 0 && *h > 0);
        self.host_bounds = Some(bounds);
        self.bounds_handle.set_base_min_size(min);
        if !self.explicit_initial_size
            && let Some((pw, ph)) = self
                .persisted_size
                .as_deref()
                .and_then(PersistedEditorSize::loaded_size)
        {
            let (cw, ch) = self.clamp_initial_logical_size(pw, ph);
            let _ = Editor::set_size(&mut self, cw, ch);
        }
        self
    }

    fn clamp_initial_logical_size(&self, w: u32, h: u32) -> (u32, u32) {
        if let Some(bounds) = self.host_bounds {
            bounds.clamp_size(w as f32, h as f32)
        } else {
            self.fit_size((w, h))
        }
    }

    /// Applies a persisted initial logical `(width, height)` before the editor opens, ignoring
    /// zero dimensions and clamping via [`morf::HostBounds`] when present (or `[min, max]`
    /// otherwise).
    ///
    /// Explicit non-zero sizes take precedence over [`Self::with_persisted_size`] defaults so
    /// DAW project-saved window dimensions are respected while still saving on close.
    #[must_use]
    pub fn with_initial_size(mut self, w: u32, h: u32) -> Self {
        if w == 0 || h == 0 {
            return self;
        }
        self.explicit_initial_size = true;
        let (cw, ch) = self.clamp_initial_logical_size(w, h);
        let _ = Editor::set_size(&mut self, cw, ch);
        self
    }

    /// Enables per-user default window-size persistence in
    /// `<user_config_dir>/<vendor>/<plugin>/prefs.txt` via [`moose_core::prefs::Prefs`].
    ///
    /// Restores `editor_width` / `editor_height` (clamped through [`morf::HostBounds`] /
    /// [`clamp_size_to_bounds`]) whenever no explicit non-zero [`Self::with_initial_size`] was
    /// provided, debounces live resize commits while open so newly added instances inherit the
    /// settled size without fsyncing per drag pixel, writes `(width, height)` as an atomic pair,
    /// and flushes any pending/changed size on close (chaining any [`Self::on_close_size`] hook).
    #[must_use]
    pub fn with_persisted_size(self, vendor: &'static str, plugin: &'static str) -> Self {
        self.attach_persisted_size(PersistedEditorSize::open(vendor, plugin))
    }

    /// Like [`Self::with_persisted_size`], backed by an explicit preferences file `path`.
    #[must_use]
    pub fn with_persisted_size_at(self, path: impl Into<PathBuf>) -> Self {
        self.attach_persisted_size(PersistedEditorSize::at(path.into()))
    }

    fn attach_persisted_size(mut self, persisted: Option<PersistedEditorSize>) -> Self {
        if !self.explicit_initial_size
            && let Some((w, h)) = persisted
                .as_ref()
                .and_then(PersistedEditorSize::loaded_size)
        {
            let (cw, ch) = self.clamp_initial_logical_size(w, h);
            let _ = Editor::set_size(&mut self, cw, ch);
        }
        self.persisted_size = persisted.map(Arc::new);
        self
    }

    /// Returns the configured [`morf::HostBounds`], if any.
    #[inline]
    #[must_use]
    pub const fn bounds(&self) -> Option<morf::HostBounds> {
        self.host_bounds
    }

    /// Binds a shared lock-free [`EditorBoundsHandle`] so runtime UI scale or dynamic `min_size`
    /// updates stay synchronized with [`Editor::min_size`] even across editor re-creations.
    #[must_use]
    pub fn with_bounds_handle(mut self, handle: EditorBoundsHandle) -> Self {
        handle.set_base_min_size(self.min);
        self.bounds_handle = handle;
        self
    }

    /// Returns a clone of this editor's lock-free [`EditorBoundsHandle`].
    #[must_use]
    pub fn bounds_handle(&self) -> EditorBoundsHandle {
        self.bounds_handle.clone()
    }

    /// Live-updates the runtime UI scale override (`None` = Auto), keeping [`Editor::min_size`]
    /// and any open [`MorfEditor`] synchronized lock-free.
    pub fn set_user_scale_override(&mut self, scale: Option<f32>) {
        self.bounds_handle.set_user_scale_override(scale);
        self.notify_mailbox(|_| {});
    }

    /// Current runtime UI scale override (`None` = Auto).
    #[must_use]
    pub fn user_scale_override(&self) -> Option<f32> {
        self.bounds_handle.user_scale_override()
    }

    /// Live-updates the `1.0x` base minimum logical `(width, height)`.
    pub fn set_min_size(&mut self, min: (u32, u32)) {
        let clamped = (min.0.max(1), min.1.max(1));
        self.min = clamped;
        if let Some(b) = &mut self.host_bounds {
            b.min = clamped;
        }
        self.bounds_handle.set_base_min_size(clamped);
        self.notify_mailbox(|_| {});
    }

    /// Opts into universal desktop edge-docking & floating window detachment backed by a
    /// plugin-instance-lifetime [`crate::dock::DockSlot`].
    #[must_use]
    pub fn with_docking(mut self, config: crate::dock::DockConfig) -> Self {
        let spec = self.detached_spec();
        config.shared.configure(&config, spec);
        self.docking = Some(crate::dock::DockAttachment {
            shared: config.shared,
        });
        self
    }

    pub(crate) fn from_detached_spec(
        spec: &DetachedSpec,
        dock: crate::dock::EditorDock,
        mode: crate::dock::EditorMode,
        thickness_pt: u32,
        floating_size: (u32, u32),
    ) -> Self {
        let (init_sz, init_min) =
            crate::dock::detached_initial_geometry(spec, mode, thickness_pt, floating_size);
        let is_docked = mode.is_docked();
        Self {
            title: spec.title,
            size: init_sz,
            explicit_initial_size: false,
            persisted_size: None,
            min: init_min,
            max: if is_docked { None } else { spec.max },
            aspect_ratio: if is_docked { None } else { spec.aspect_ratio },
            scale: 1.0,
            host_scale_override: None,
            host_bounds: if is_docked { None } else { spec.host_bounds },
            bounds_handle: spec.bounds_handle.clone(),
            docking: None,
            detached_dock_ctrl: Some(dock),
            build: Arc::clone(&spec.build),
            wake_slot: spec.wake_slot.clone(),
            wake_token: None,
            on_wake: None,
            on_close_size: None,
            on_close: None,
            can_maximize_override: None,
            scale_sync: None,
            dynamic_backdrop: None,
            on_top_level_backdrop: None,
            backdrop: spec.backdrop,
            is_top_level: false,
            last_transient: None,
            last_activation_token: None,
            active_ctx: None,
            active: None,
            diag_session: spec.diag_session.clone(),
            diag_session_explicit: spec.diag_session_explicit,
            present_counter: spec.present_counter.clone(),
            lifecycle: moose_core::EditorLifecycle::new(),
        }
    }

    fn detached_spec(&self) -> DetachedSpec {
        DetachedSpec {
            title: self.title,
            size: self.size,
            min: self.min,
            max: self.max,
            aspect_ratio: self.aspect_ratio,
            host_bounds: self.host_bounds,
            bounds_handle: self.bounds_handle.clone(),
            backdrop: self.backdrop,
            build: Arc::clone(&self.build),
            wake_slot: self.wake_slot.clone(),
            diag_session: self
                .diag_session
                .clone()
                .or_else(moose_core::diagnostics::current_session),
            diag_session_explicit: self.diag_session_explicit,
            present_counter: self.present_counter.clone(),
        }
    }

    pub(crate) fn bind_implicit_diagnostics_session(
        &mut self,
        session: moose_core::diagnostics::SessionHandle,
    ) {
        if self.diag_session_explicit {
            return;
        }
        self.diag_session = Some(session.clone());
        if let Some(ActiveEditor::Embedded(slot)) = &self.active {
            let _ = slot.with(|h| {
                h.ed.bind_implicit_diagnostics_session(session.clone());
            });
        }
    }

    fn capture_diag_session_if_unbound(&mut self) {
        if self.diag_session.is_none() {
            // Capture legacy diagnostics context for existing milestone/docking tests without
            // setting `diag_session_explicit`, so `ui_health_v1` NEVER inherits
            // `PROCESS_ACTIVE_SESSION` unless `bind_diagnostics_session` was called explicitly.
            self.diag_session = moose_core::diagnostics::current_session();
            self.diag_session_explicit = false;
        }
    }

    fn sync_docking_spec(&self) {
        if let Some(d) = &self.docking {
            d.shared.update_spec(self.detached_spec());
        }
    }

    fn active_dock_controller(&self) -> Option<crate::dock::EditorDock> {
        self.docking
            .as_ref()
            .map(crate::dock::DockAttachment::controller)
            .or_else(|| self.detached_dock_ctrl.clone())
    }

    pub(crate) fn request_active_close(&self) {
        if let Some(ActiveEditor::Embedded(slot)) = &self.active
            && std::thread::current().id() == slot.owner
        {
            let _ = slot.with(|h| {
                let _ = h.ed.handle_event(morf_os::NativeEvent::CloseRequested);
                h.pump(&slot.mailbox);
            });
            return;
        }
        self.notify_mailbox(|mb| {
            lock_unpoison(&mb.cold).request_close = true;
        });
    }

    /// Called on the host thread with the open window's wake handle, and with `None` on close:
    /// attach it to the plugin's bridges and any other thread that must wake the editor.
    #[must_use]
    pub fn on_wake(mut self, hook: impl Fn(Option<WakeHandle>) + Send + Sync + 'static) -> Self {
        self.on_wake = Some(Arc::new(hook));
        self
    }

    /// Binds a shared [`WakeSlot`] to this editor's open/close lifecycle so any background or
    /// host thread can wake the open UI without manually managing `Arc<Mutex<Option<WakeHandle>>>`.
    /// [`PluginEditor`] automatically wires `PluginContext::set_editor_waker` to this slot on open
    /// and clears it on close, and composes independently with [`Self::on_wake`].
    #[must_use]
    pub fn with_wake_slot(mut self, slot: WakeSlot) -> Self {
        self.wake_slot = slot;
        self
    }

    /// Attaches a shared monotonic counter incremented on every real visible frame presentation
    /// (swapchain/compositor confirmed GPU present or completed CPU blit, never mere `View::build`).
    #[must_use]
    pub fn with_present_counter(mut self, counter: Arc<AtomicU64>) -> Self {
        self.present_counter = Some(counter);
        self
    }
}

/// Thread-safe, poison-tolerant multi-target fan-out holding active editors' [`WakeHandle`]s
/// under independently revocable [`WakeToken`] registrations.
///
/// Multiple editors (such as an embedded DAW view and a detached/docked window) can share one
/// `WakeSlot` without closing one editor silencing the surviving editor.
#[derive(Clone)]
pub struct WakeSlot {
    inner: Arc<WakeSlotInner>,
}

impl Default for WakeSlot {
    fn default() -> Self {
        Self {
            inner: Arc::new(WakeSlotInner {
                targets: Mutex::new(Vec::new()),
                target_count: AtomicUsize::new(0),
                pending: AtomicBool::new(false),
                next_token: AtomicU64::new(1),
            }),
        }
    }
}

struct WakeSlotInner {
    targets: Mutex<Vec<(u64, WakeHandle)>>,
    target_count: AtomicUsize,
    /// A wake that nobody has delivered yet.
    pending: AtomicBool,
    next_token: AtomicU64,
}

/// Independently revocable wake target registration returned by [`WakeSlot::register`].
///
/// Dropping a `WakeToken` removes only its own target from the [`WakeSlot`], leaving all other
/// registered editors active.
pub struct WakeToken {
    slot: WakeSlot,
    id: u64,
}

impl Debug for WakeToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeToken").field("id", &self.id).finish()
    }
}

impl Drop for WakeToken {
    fn drop(&mut self) {
        self.slot.unregister(self.id);
    }
}

impl std::fmt::Debug for WakeSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeSlot")
            .field("active", &self.has_targets())
            .finish()
    }
}

impl WakeSlot {
    /// Creates an empty wake slot (no editor currently open).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Mutates the target list under lock, keeps `target_count` synchronized, and ALWAYS flushes
    /// any deferred `pending` wake after releasing the lock so concurrent `wake()` calls that hit
    /// `try_lock` contention can never stay stranded.
    fn with_targets_lock<R>(&self, f: impl FnOnce(&mut Vec<(u64, WakeHandle)>) -> R) -> R {
        let out = {
            let mut targets = lock_unpoison(&self.inner.targets);
            let out = f(&mut targets);
            self.inner
                .target_count
                .store(targets.len(), Ordering::Release);
            out
        };
        self.deliver();
        out
    }

    /// Registers `handle` as an independently revocable target in this slot.
    ///
    /// Dropping the returned [`WakeToken`] unregisters only this handle without disturbing any
    /// sibling editor sharing the slot.
    #[must_use]
    pub fn register(&self, handle: WakeHandle) -> WakeToken {
        let id = self.inner.next_token.fetch_add(1, Ordering::Relaxed);
        self.with_targets_lock(|targets| targets.push((id, handle)));
        WakeToken {
            slot: self.clone(),
            id,
        }
    }

    fn unregister(&self, id: u64) {
        let removed = self.with_targets_lock(|targets| {
            targets
                .iter()
                .position(|(tid, _)| *tid == id)
                .map(|pos| targets.swap_remove(pos))
        });
        drop(removed);
    }

    /// Updates the legacy default target slot (`id = 0`) without disturbing any [`Self::register`]
    /// tokens held by other editors.
    pub fn set(&self, handle: Option<WakeHandle>) {
        let old = self.with_targets_lock(|targets| {
            if let Some(pos) = targets.iter().position(|(id, _)| *id == 0) {
                if let Some(h) = handle {
                    Some(std::mem::replace(&mut targets[pos].1, h))
                } else {
                    Some(targets.swap_remove(pos).1)
                }
            } else {
                if let Some(h) = handle {
                    targets.push((0, h));
                }
                None
            }
        });
        drop(old);
    }

    /// Returns `true` when at least one wake target is currently registered (lock-free).
    #[must_use]
    pub fn has_targets(&self) -> bool {
        self.inner.target_count.load(Ordering::Acquire) > 0
    }

    /// Signals every registered open editor to render a frame. No-op when no editor is open.
    ///
    /// Safe on the audio thread: it never waits. If another thread holds the slot, that thread
    /// delivers this wake when it lets go.
    pub fn wake(&self) {
        self.inner.pending.store(true, Ordering::SeqCst);
        self.deliver();
    }

    fn deliver(&self) {
        // Orders this check after the caller's store or unlock: either this thread sees the wake,
        // or the thread that holds the slot does.
        fence(Ordering::SeqCst);
        while self.inner.pending.load(Ordering::SeqCst) {
            let targets = match self.inner.targets.try_lock() {
                Ok(targets) => targets,
                Err(TryLockError::Poisoned(targets)) => targets.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            if self.inner.pending.swap(false, Ordering::SeqCst) {
                for (_, handle) in targets.iter() {
                    handle.wake();
                }
            }
            drop(targets);
            fence(Ordering::SeqCst);
        }
    }

    /// Returns a host-compatible waker closure for `PluginContext::set_editor_waker`.
    #[must_use]
    pub fn waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let slot = self.clone();
        Arc::new(move || slot.wake())
    }
}

impl PluginEditor {
    /// Called once when an open editor closes, with the final clamped logical `(width, height)`.
    /// Never called per frame or per intermediate host resize.
    #[must_use]
    pub fn on_close_size(mut self, hook: impl Fn((u32, u32)) + Send + Sync + 'static) -> Self {
        self.on_close_size = Some(Arc::new(hook));
        self
    }

    /// Called on every [`Editor::close`] and [`Drop`] (even if the editor was never opened) so
    /// plugins can detach host-side wake handles or release per-editor resources without a
    /// custom `Editor` wrapper.
    #[must_use]
    pub fn on_close(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_close = Some(Arc::new(hook));
        self
    }

    /// Explicitly overrides [`Editor::can_maximize`] instead of deriving it from resize/max/aspect
    /// constraints.
    #[must_use]
    pub const fn with_can_maximize(mut self, allow: bool) -> Self {
        self.can_maximize_override = Some(allow);
        self
    }

    /// Synchronizes [`EditorBoundsHandle::set_user_scale_override`] immediately, on open, on
    /// [`Editor::state_changed`], and before headless screenshots.
    #[must_use]
    pub fn with_scale_sync(mut self, f: impl Fn() -> Option<f32> + Send + Sync + 'static) -> Self {
        self.bounds_handle.set_user_scale_override(f());
        self.scale_sync = Some(Arc::new(f));
        self
    }

    /// Dynamically resolves the desired OS [`Backdrop`] on top-level open and on [`Editor::idle`],
    /// calling [`Self::set_backdrop`] automatically whenever the desired backdrop changes.
    #[must_use]
    pub fn with_dynamic_backdrop(
        mut self,
        f: impl Fn() -> Backdrop + Send + Sync + 'static,
    ) -> Self {
        self.backdrop = f();
        self.dynamic_backdrop = Some(Arc::new(f));
        self
    }

    /// Notifies the plugin whenever the editor opens embedded (`None`), opens top-level
    /// (`Some(granted_backdrop)`), or live-updates its top-level backdrop via
    /// [`Self::with_dynamic_backdrop`].
    #[must_use]
    pub fn on_top_level_backdrop(
        mut self,
        f: impl Fn(Option<Backdrop>) + Send + Sync + 'static,
    ) -> Self {
        self.on_top_level_backdrop = Some(Arc::new(f));
        self
    }

    fn sync_user_scale(&mut self) {
        if let Some(hook) = &self.scale_sync {
            let scale = hook();
            if self.bounds_handle.user_scale_override() != scale {
                self.bounds_handle.set_user_scale_override(scale);
                self.notify_mailbox(|_| {});
            }
        }
    }

    fn sync_dynamic_backdrop(&mut self) {
        let Some(hook) = self.dynamic_backdrop.as_ref().map(Arc::clone) else {
            return;
        };
        let want = hook();
        if want != self.backdrop {
            self.set_backdrop(want);
            if self.is_top_level
                && let Some(cb) = &self.on_top_level_backdrop
            {
                cb(Some(self.granted_backdrop()));
            }
        }
    }

    fn notify_top_level_open(&mut self, opened: bool) {
        self.is_top_level = opened;
        if opened && let Some(cb) = &self.on_top_level_backdrop {
            cb(Some(self.granted_backdrop()));
        }
    }

    /// Sets an optional maximum logical `(width, height)` for resize clamping.
    #[must_use]
    pub fn max_size_limit(mut self, max: (u32, u32)) -> Self {
        self.max = (max.0 > 0 && max.1 > 0).then_some(max);
        if let Some(b) = &mut self.host_bounds
            && max.0 > 0
            && max.1 > 0
        {
            *b = b.with_max(max);
        }
        if self.persisted_size.is_some() {
            let (cw, ch) = self.clamp_initial_logical_size(self.size.0, self.size.1);
            let _ = Editor::set_size(&mut self, cw, ch);
        }
        self
    }

    /// Locks interactive host resizing to a fixed `(width, height)` aspect ratio.
    #[must_use]
    pub fn with_aspect_ratio(mut self, width: u32, height: u32) -> Self {
        self.aspect_ratio = (width > 0 && height > 0).then_some((width, height));
        if let Some(b) = &mut self.host_bounds {
            *b = b.with_aspect_ratio(width, height);
        }
        if self.persisted_size.is_some() {
            let (cw, ch) = self.clamp_initial_logical_size(self.size.0, self.size.1);
            let _ = Editor::set_size(&mut self, cw, ch);
        }
        self
    }

    /// Sets the requested OS window backdrop (applied when opening detached or docked windows).
    #[must_use]
    pub fn with_backdrop(mut self, backdrop: Backdrop) -> Self {
        self.backdrop = backdrop;
        self
    }

    /// Live-updates the window backdrop (clamped to platform capabilities).
    pub fn set_backdrop(&mut self, backdrop: Backdrop) {
        self.backdrop = backdrop;
        if let Some(d) = &self.docking {
            d.shared.set_backdrop(backdrop);
        }
        if self.with_embedded_owner(|slot, h| {
            slot.mailbox.granted_backdrop.store(
                backdrop_to_u8(h.ed.set_backdrop(backdrop)),
                Ordering::Release,
            );
        }) {
            return;
        }
        self.notify_mailbox(|mb| {
            lock_unpoison(&mb.cold).backdrop = Some(backdrop);
        });
    }

    fn with_embedded_owner(&self, f: impl FnOnce(&EmbeddedSlot, &mut EmbeddedEditor)) -> bool {
        if let Some(ActiveEditor::Embedded(slot)) = &self.active
            && std::thread::current().id() == slot.owner
        {
            let _ = slot.with(|h| f(slot, h));
            return true;
        }
        false
    }

    /// Returns the [`Backdrop`] granted by the platform for the currently open editor window.
    #[must_use]
    pub fn granted_backdrop(&self) -> Backdrop {
        self.mailbox().map_or(Backdrop::Opaque, |mb| {
            backdrop_from_u8(mb.granted_backdrop.load(Ordering::Acquire))
        })
    }

    fn mailbox(&self) -> Option<&EditorMailbox> {
        self.active.as_ref().map(ActiveEditor::mailbox)
    }

    fn commit_size(&mut self, width: u32, height: u32, pixels: Option<(u32, u32)>) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        // Commit-time host size: clamp to [min, max] without re-fitting aspect ratio so
        // host-negotiated sizes (e.g. VST3 checkSizeConstraint 882x313) fill the frame exactly.
        let min = self.min_size();
        let max = self.max.map(|(mw, mh)| (mw.max(min.0), mh.max(min.1)));
        let (w, h) = clamp_size_to_bounds((width, height), min, max, None);
        self.size = (w, h);
        if let Some(d) = &self.docking {
            d.shared.note_host_logical_size((w, h));
        }
        if self.is_open()
            && let Some(prefs) = &self.persisted_size
        {
            prefs.note_resized(self.fit_size((w, h)), Instant::now());
        }
        self.notify_mailbox(|mb| {
            mb.set_host_size((w, h), pixels.filter(|_| (w, h) == (width, height)));
        });
        true
    }

    fn notify_mailbox(&self, f: impl FnOnce(&EditorMailbox)) {
        match &self.active {
            Some(ActiveEditor::Threaded { mailbox, wake, .. }) => {
                f(mailbox);
                wake.wake();
            }
            Some(ActiveEditor::Embedded(slot)) => {
                f(&slot.mailbox);
                slot.with(|h| h.pump(&slot.mailbox));
            }
            None => {}
        }
    }

    fn editor_open_config(&self, is_top_level: bool) -> EditorOpenConfig {
        // Never leak DAW host_scale_override into top-level floating or docked OS windows:
        // top-level windows adopt their target monitor's native OS DPI.
        let (scale, host_scale_override) = if is_top_level {
            (
                if self.host_scale_override.is_some() {
                    1.0
                } else {
                    self.scale
                },
                None,
            )
        } else {
            (self.scale, self.host_scale_override)
        };
        EditorOpenConfig {
            size: self.size,
            min: self.min,
            max: self.max,
            scale,
            host_scale_override,
            host_bounds: self.host_bounds,
            bounds_handle: self.bounds_handle.clone(),
            dock: self.active_dock_controller(),
            is_top_level,
            embedded_dock_stub: !is_top_level && self.docking.is_some(),
            present_counter: self.present_counter.clone(),
        }
    }

    fn open_opts(&self, title: String, is_top_level: bool) -> OpenOpts {
        OpenOpts {
            title,
            editor: self.editor_open_config(is_top_level),
            dock: None,
            backdrop: self.backdrop,
            headless_work_area: None,
            headless_caps: None,
            on_native_close: None,
        }
    }

    fn activate(&mut self, editor: ActiveEditor, wake: WakeHandle, context: PluginContext) {
        self.wake_token = Some(self.wake_slot.register(wake.clone()));
        self.active_ctx = Some(context);
        if let Some(hook) = &self.on_wake {
            hook(Some(wake));
        }
        self.active = Some(editor);
        let _ = self.lifecycle.mark_created();
        let _ = self.lifecycle.mark_attached();
        let _ = self.lifecycle.set_visible(true);
    }

    /// Explicit host view lifecycle state (`created`, `attached`, `visible`, `destroyed`,
    /// and callback-invalidation generation token).
    #[must_use]
    pub const fn lifecycle(&self) -> moose_core::EditorLifecycle {
        self.lifecycle
    }

    /// The host showed (`true`) or hid (`false`) the editor without destroying it.
    /// Plugin floating windows hide and return with it without changing [`Self::plugin_window_count`].
    pub fn host_visibility(&mut self, visible: bool) {
        let _ = self.lifecycle.set_visible(visible);
        self.notify_mailbox(|mb| {
            mb.host_visible.store(visible, Ordering::Release);
            mb.visibility_dirty.store(true, Ordering::Release);
        });
    }

    /// Number of plugin-owned floating windows open right now. Always `0` after [`Editor::close`] returns.
    #[must_use]
    pub fn plugin_window_count(&self) -> usize {
        self.mailbox()
            .map_or(0, |mb| mb.plugin_window_count.load(Ordering::Acquire))
    }

    /// Opens a headless threaded editor for integration tests (drives the exact same mailbox and lifecycle).
    pub fn open_headless(&mut self, context: PluginContext) {
        self.open_headless_with(context, None, None);
    }

    /// Opens a headless threaded editor with custom logical work area and [`WindowCaps`].
    pub fn open_headless_with(
        &mut self,
        context: PluginContext,
        work_area: Option<(i32, i32, u32, u32)>,
        caps: Option<WindowCaps>,
    ) {
        self.close();
        self.capture_diag_session_if_unbound();
        self.sync_docking_spec();
        self.open_threaded(
            ParentWindow::Headless,
            context,
            OpenOpts {
                headless_work_area: work_area,
                headless_caps: caps,
                ..self.open_opts(self.title.to_owned(), false)
            },
            Some(crate::dock::HostDisplayBackend::Headless),
        );
    }

    fn open_threaded(
        &mut self,
        parent: ParentWindow,
        context: PluginContext,
        opts: OpenOpts,
        dock_backend: Option<crate::dock::HostDisplayBackend>,
    ) {
        let ctx_for_close = context.clone();
        context.set_editor_waker(Some(self.wake_slot.waker()));
        if let Some(prefs) = &self.persisted_size {
            prefs.note_opened(self.fit_size(opts.editor.size));
        }
        let mailbox = Arc::new(EditorMailbox::new_with_bounds(
            opts.editor.size,
            Some(opts.editor.bounds_handle.clone()),
            self.fit_spec(),
            self.persisted_size.clone(),
        ));
        {
            let mut c = lock_unpoison(&mailbox.cold);
            c.transient = self.last_transient.clone();
            c.activation_token = self.last_activation_token.clone();
        }
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let (build, mb, done_worker) = (
            Arc::clone(&self.build),
            Arc::clone(&mailbox),
            Arc::clone(&done),
        );
        let (tx, rx) = mpsc::sync_channel::<WakeHandle>(1);
        self.capture_diag_session_if_unbound();
        let diag_session = self.diag_session.clone();
        let explicit_ui_health = self
            .diag_session_explicit
            .then(|| diag_session.clone())
            .flatten();
        let thread = std::thread::Builder::new()
            .name(format!("{}-editor", self.title.to_lowercase()))
            .stack_size(EDITOR_THREAD_STACK_SIZE)
            .spawn(move || {
                let _exit = ThreadExitSignal {
                    done: done_worker,
                    mailbox: Arc::clone(&mb),
                };
                let run_editor = || {
                    let (pw, ph) = phys_size(opts.editor.size, opts.editor.scale);
                    let win_opts = WindowOpenOptions {
                        dock: opts.dock.clone(),
                        backdrop: opts.backdrop,
                        ..WindowOpenOptions::default()
                    };
                    let open_res =
                        NativeWindow::open_with_options(parent, pw, ph, &opts.title, win_opts)
                            .and_then(|mut win| {
                                if let Some(wa) = opts.headless_work_area {
                                    win.set_work_area(Some(wa));
                                }
                                if let Some(c) = opts.headless_caps {
                                    win.set_window_caps(c);
                                }
                                mb.dock_reserved
                                    .store(win.is_dock_reserved(), Ordering::Release);
                                let (mut ed, mut mgr, win_handle, _) =
                                    build_editor_state(win, &opts.editor, context, &*build)?;
                                mb.apply_to(&mut ed, &mut mgr);
                                mb.publish_live(&ed, mgr.count());
                                let _ = tx.send(ed.wake_handle());
                                let res = ed.run_with_hooks(
                                    &mb.stop,
                                    &mut mgr,
                                    |ed, mgr| {
                                        let _ = mb.flush_persisted_size_if_due(Instant::now());
                                        mb.apply_to(ed, mgr);
                                    },
                                    |ed, mgr, dt, fds| {
                                        let active =
                                            step_windows(ed, mgr, &win_handle, &mb, dt, Some(fds));
                                        let _ = mb.flush_persisted_size_if_due(Instant::now());
                                        active
                                    },
                                    |ed, mgr| {
                                        family_wake_delay(ed, mgr, &mb, false, Instant::now())
                                    },
                                );
                                let final_sz = ed.clamp_logical_size(ed.logical_size());
                                let observed_gen = mb.editor_host_size_gen.load(Ordering::Acquire);
                                let _ = mb.publish_size_if_current(final_sz, observed_gen);
                                mgr.close_all();
                                mb.plugin_window_count.store(0, Ordering::Release);
                                if ed.close_requested()
                                    && let Some(cb) = &opts.on_native_close
                                {
                                    cb();
                                }
                                res
                            });
                    if let Err(error) = open_res {
                        crate::diagnostics::log_event(
                            "error",
                            "editor.threaded_open_failed",
                            &format!("{}: {error}", opts.title),
                        );
                        eprintln!("{} editor: {error}", opts.title);
                    }
                };
                if let Some(session) = explicit_ui_health {
                    with_explicit_ui_health_session(Some(&session), run_editor);
                } else if let Some(session) = diag_session {
                    moose_core::diagnostics::with_active_session(&session, run_editor);
                } else {
                    run_editor();
                }
            });
        let thread = match thread {
            Ok(t) => t,
            Err(e) => {
                ctx_for_close.set_editor_waker(None);
                crate::diagnostics::log_event(
                    "error",
                    "editor.thread_spawn_failed",
                    &format!("{}: {e}", self.title),
                );
                return eprintln!("{} editor: {e}", self.title);
            }
        };
        let wake = match rx.recv_timeout(EDITOR_THREAD_STARTUP_TIMEOUT) {
            Ok(wake) => wake,
            Err(err) => {
                ctx_for_close.set_editor_waker(None);
                mailbox.stop.store(true, Ordering::Release);
                crate::diagnostics::log_event(
                    "error",
                    "editor.thread_startup_failed",
                    &format!("{}: {err}", self.title),
                );
                if wait_thread_done(&done, EDITOR_THREAD_SHUTDOWN_TIMEOUT) {
                    let _ = thread.join();
                }
                return;
            }
        };
        let wake_for_dock = wake.clone();
        self.activate(
            ActiveEditor::Threaded {
                mailbox,
                wake: wake.clone(),
                thread,
                done,
            },
            wake,
            ctx_for_close.clone(),
        );
        if let (Some(dock), Some(backend)) = (&self.docking, dock_backend) {
            dock.shared
                .on_embedded_open(&ctx_for_close, backend, self.size, wake_for_dock);
        }
    }

    #[cfg(test)]
    pub(crate) fn open_embedded_window(
        &mut self,
        win: Result<NativeWindow, WindowError>,
        context: PluginContext,
    ) {
        self.open_embedded_window_full(
            win,
            context,
            false,
            crate::dock::HostDisplayBackend::DefaultOs,
            None,
        );
    }

    #[cfg(test)]
    pub(crate) fn with_active_embedded_editor_for_test<R>(
        &self,
        f: impl FnOnce(&mut MorfEditor<DynView>) -> R,
    ) -> Option<R> {
        let ActiveEditor::Embedded(slot) = self.active.as_ref()? else {
            return None;
        };
        slot.with(|host| f(&mut host.ed))
    }

    fn open_embedded_window_full(
        &mut self,
        win: Result<NativeWindow, WindowError>,
        context: PluginContext,
        is_top_level: bool,
        host_backend: crate::dock::HostDisplayBackend,
        on_native_close: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        self.capture_diag_session_if_unbound();
        if !is_top_level {
            self.sync_docking_spec();
        }
        let ctx_for_dock = context.clone();
        context.set_editor_waker(Some(self.wake_slot.waker()));
        let cfg = self.editor_open_config(is_top_level);
        let diag_session = self.diag_session.clone();
        let explicit_ui_health = self
            .diag_session_explicit
            .then(|| diag_session.clone())
            .flatten();
        let state = with_opt_diag_session(diag_session.as_ref(), || {
            with_explicit_ui_health_session(explicit_ui_health.as_ref(), || {
                win.and_then(|w| build_editor_state(w, &cfg, context, &*self.build))
            })
        });
        let (mut ed, mgr, win_handle, init_size) = match state {
            Ok(s) => s,
            Err(e) => {
                ctx_for_dock.set_editor_waker(None);
                let detail = format!(
                    "blocker=open_error title={} top_level={} size={}x{} err={e}",
                    self.title, is_top_level, cfg.size.0, cfg.size.1
                );
                crate::diagnostics::log_event("error", "editor.embedded_open_failed", &detail);
                if let Some(session) = &diag_session {
                    session.record_error("ui.embedded_open_failed", &detail);
                    if let Some(ui_health_session) = &explicit_ui_health {
                        let route = if is_top_level {
                            moose_core::diagnostics::UiSurfaceRoute::Standalone
                        } else {
                            moose_core::diagnostics::UiSurfaceRoute::Embedded
                        };
                        let rec = crate::ui_health::build_open_error_record(
                            moose_core::diagnostics::UiWindowRole::Main,
                            route,
                            [cfg.size.0, cfg.size.1],
                        );
                        emit_open_error_ui_health(ui_health_session, rec);
                    }
                } else {
                    moose_core::diagnostics::record_error("ui.embedded_open_failed", &detail);
                }
                return eprintln!("{} editor: {e}", self.title);
            }
        };
        if let Some(prefs) = &self.persisted_size {
            prefs.note_opened(self.fit_size(init_size));
        }
        let (wake, mailbox) = (
            ed.wake_handle(),
            Arc::new(EditorMailbox::new_with_bounds(
                init_size,
                Some(self.bounds_handle.clone()),
                self.fit_spec(),
                self.persisted_size.clone(),
            )),
        );
        mailbox
            .dock_reserved
            .store(ed.window().is_dock_reserved(), Ordering::Release);
        if let Some(h) = &self.last_transient {
            let _ = ed.window_mut().set_wayland_transient(h);
        }
        if let Some(t) = &self.last_activation_token {
            let _ = ed.window_mut().set_wayland_activation_token(t);
        }
        let os_scale = ed.window().scale_factor();
        if let Err(err) = ed.tick(0.0) {
            ed.record_initial_tick_error(&err);
        }
        mailbox.publish_live(&ed, 0);
        let slot = EmbeddedSlot::adopt(
            EmbeddedEditor {
                slot_key: 0,
                alive: Arc::new(AtomicBool::new(true)),
                ed,
                mgr,
                win_handle,
                last: Instant::now(),
                on_native_close,
                main_embedded_wake_attached: false,
                #[cfg(target_os = "linux")]
                fd_mux: None,
                #[cfg(target_os = "macos")]
                mac_child_pump: None,
            },
            mailbox,
        );
        self.activate(
            ActiveEditor::Embedded(slot),
            wake.clone(),
            ctx_for_dock.clone(),
        );
        if !is_top_level && let Some(dock) = &self.docking {
            dock.shared.set_display_scale(os_scale);
            dock.shared
                .on_embedded_open(&ctx_for_dock, host_backend, self.size, wake);
        }
    }

    pub(crate) fn open_top_level_parent(
        &mut self,
        parent: ParentWindow,
        context: PluginContext,
        title: &str,
        dock: Option<DockOptions>,
        work_area: Option<(i32, i32, u32, u32)>,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        self.close();
        self.sync_user_scale();
        if let Some(hook) = &self.dynamic_backdrop {
            self.backdrop = hook();
        }
        if matches!(parent, ParentWindow::AppKit(_)) {
            let win = NativeWindow::open_with_options(
                parent,
                self.size.0,
                self.size.1,
                title,
                WindowOpenOptions {
                    dock,
                    backdrop: self.backdrop,
                    ..WindowOpenOptions::default()
                },
            );
            self.open_embedded_window_full(
                win,
                context,
                true,
                crate::dock::HostDisplayBackend::DefaultOs,
                Some(closed),
            );
        } else {
            self.open_threaded(
                parent,
                context,
                OpenOpts {
                    dock,
                    headless_work_area: work_area,
                    on_native_close: Some(closed),
                    ..self.open_opts(title.to_owned(), true)
                },
                None,
            );
        }
        let ok = self.is_open();
        self.notify_top_level_open(ok);
        ok
    }

    pub(crate) fn open_top_level(
        &mut self,
        context: PluginContext,
        title: &str,
        dock: Option<DockOptions>,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        for &parent in crate::standalone::native_top_level_parents() {
            if self.open_top_level_parent(
                parent,
                context.clone(),
                title,
                dock.clone(),
                None,
                Arc::clone(&closed),
            ) {
                return true;
            }
        }
        false
    }

    /// Opens a headless top-level floating editor (never inheriting DAW `host_scale_override`).
    pub fn open_floating_headless(
        &mut self,
        context: PluginContext,
        title: &str,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        self.open_top_level_parent(ParentWindow::Headless, context, title, None, None, closed)
    }

    /// Opens a top-level docked editor strip using the native backend for the current OS.
    /// On Linux, tries Wayland first when `WAYLAND_DISPLAY` is non-empty and falls back to X11.
    pub fn open_docked(
        &mut self,
        context: PluginContext,
        title: &str,
        dock: DockOptions,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        self.open_top_level(context, title, Some(dock), closed)
    }

    /// Opens a headless docked editor strip (for integration testing with optional custom work area).
    pub fn open_docked_headless(
        &mut self,
        context: PluginContext,
        title: &str,
        dock: DockOptions,
        work_area: Option<(i32, i32, u32, u32)>,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        self.open_top_level_parent(
            ParentWindow::Headless,
            context,
            title,
            Some(dock),
            work_area,
            closed,
        )
    }

    /// Live-updates the docked strip thickness (clamped to `MIN_DOCK_THICKNESS_PX..=MAX_DOCK_THICKNESS_PX`).
    pub fn set_dock_thickness(&mut self, thickness_px: u32) {
        if self.with_embedded_owner(|_, h| {
            h.ed.window_mut().set_dock_thickness(thickness_px);
        }) {
            return;
        }
        self.notify_mailbox(|mb| {
            lock_unpoison(&mb.cold).dock_thickness = Some(thickness_px);
        });
    }

    /// True when the active docked editor succeeded in reserving native OS desktop work area.
    #[must_use]
    pub fn is_dock_reserved(&self) -> bool {
        self.mailbox()
            .is_some_and(|mb| mb.dock_reserved.load(Ordering::Acquire))
    }

    fn fit_spec(&self) -> EditorFitSpec {
        EditorFitSpec {
            base_min: self.min,
            max: self.max,
            aspect_ratio: self.aspect_ratio(),
        }
    }

    fn fit_size(&self, size: (u32, u32)) -> (u32, u32) {
        fit_editor_size(size, self.min_size(), self.max, self.aspect_ratio())
    }

    #[cfg(test)]
    fn flush_persisted_size_if_due_at(&self, now: Instant) -> bool {
        self.mailbox()
            .is_some_and(|mb| mb.flush_persisted_size_if_due(now))
    }

    #[cfg(test)]
    fn pending_persisted_size_delay_at(&self, now: Instant) -> Option<Duration> {
        self.mailbox().and_then(|mb| mb.pending_persist_delay(now))
    }

    fn send_wayland_prop(
        &self,
        set_cold: impl FnOnce(&mut ColdCommands),
        set_emb: impl FnOnce(&mut EmbeddedEditor) -> bool,
    ) -> bool {
        match &self.active {
            Some(ActiveEditor::Threaded { mailbox, wake, .. }) => {
                set_cold(&mut lock_unpoison(&mailbox.cold));
                wake.wake();
                true
            }
            Some(ActiveEditor::Embedded(slot)) => slot.with(set_emb).unwrap_or(false),
            None => true,
        }
    }
}

impl Editor for PluginEditor {
    fn size(&self) -> (u32, u32) {
        self.mailbox()
            .and_then(EditorMailbox::live_size)
            .unwrap_or(self.size)
    }
    fn can_resize(&self) -> bool {
        let min = self.min_size();
        let max = self.max_size();
        min.0 < max.0 || min.1 < max.1
    }
    fn can_maximize(&self) -> bool {
        self.can_maximize_override.unwrap_or_else(|| {
            self.can_resize() && self.max.is_none() && self.aspect_ratio().is_none()
        })
    }
    fn min_size(&self) -> (u32, u32) {
        compute_effective_min(self.min, Some(&self.bounds_handle), self.mailbox())
    }
    fn max_size(&self) -> (u32, u32) {
        let min = self.min_size();
        self.max.map_or((u32::MAX, u32::MAX), |(mw, mh)| {
            (mw.max(min.0), mh.max(min.1))
        })
    }
    fn aspect_ratio(&self) -> Option<(u32, u32)> {
        if let Some((aw, ah)) = self.aspect_ratio
            && aw > 0
            && ah > 0
        {
            return Some((aw, ah));
        }
        self.host_bounds.and_then(|b| b.aspect_ratio)
    }

    fn set_size(&mut self, width: u32, height: u32) -> bool {
        self.commit_size(width, height, None)
    }

    fn set_view_size(&mut self, logical: (u32, u32), pixels: (u32, u32)) -> bool {
        if pixels.0 == 0 || pixels.1 == 0 {
            return false;
        }
        self.commit_size(
            logical.0,
            logical.1,
            (!cfg!(target_os = "macos")).then_some(pixels),
        )
    }

    fn set_scale_factor(&mut self, factor: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let clamped = factor.clamp(0.25, 8.0);
        self.scale = clamped;
        self.host_scale_override = Some(clamped);
        self.notify_mailbox(|mb| mb.set_host_scale(clamped));
    }

    fn window_scale(&self) -> Option<f64> {
        if cfg!(target_os = "macos") || !self.is_open() {
            return None;
        }
        let bits = self
            .mailbox()
            .map_or(0, |mb| mb.live_scale.load(Ordering::Acquire));
        (bits != 0)
            .then(|| f64::from_bits(bits))
            .filter(|s| s.is_finite() && *s > 0.0)
    }

    fn is_open(&self) -> bool {
        match &self.active {
            Some(ActiveEditor::Threaded { thread, .. }) => !thread.is_finished(),
            Some(ActiveEditor::Embedded(_)) => true,
            None => false,
        }
    }

    fn supports_floating_x11(&self) -> bool {
        cfg!(target_os = "linux")
    }
    fn open_floating_x11(
        &mut self,
        context: PluginContext,
        title: &str,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        self.open_top_level_parent(ParentWindow::X11(0), context, title, None, None, closed)
    }
    fn supports_floating_wayland(&self) -> bool {
        cfg!(target_os = "linux")
    }
    fn open_floating_wayland(
        &mut self,
        context: PluginContext,
        title: &str,
        closed: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        self.open_top_level_parent(ParentWindow::Wayland(0), context, title, None, None, closed)
    }
    fn set_floating_title(&mut self, title: &str) {
        if let Some(ActiveEditor::Threaded { mailbox, wake, .. }) = &self.active {
            lock_unpoison(&mailbox.cold).title = Some(title.to_owned());
            wake.wake();
        }
    }

    fn supports_wayland_embedding(&self) -> bool {
        cfg!(target_os = "linux")
    }
    #[cfg(unix)]
    fn event_fd(&self) -> Option<std::os::fd::RawFd> {
        match &self.active {
            Some(ActiveEditor::Embedded(slot)) => slot.fd,
            _ => None,
        }
    }
    fn on_fd(&mut self) {
        if let Some(ActiveEditor::Embedded(slot)) = &self.active {
            slot.with(|h| h.pump(&slot.mailbox));
        }
    }
    fn on_timer(&mut self) {
        self.on_fd();
    }
    fn idle(&mut self) {
        if self.is_top_level {
            self.sync_dynamic_backdrop();
        }
        self.on_timer();
    }
    fn state_changed(&mut self) {
        self.sync_user_scale();
    }
    fn on_host_key(&mut self, event: moose_core::HostKeyEvent) -> bool {
        match &self.active {
            Some(ActiveEditor::Embedded(slot)) => slot
                .with(|h| {
                    let consumed = h.ed.handle_host_key(event);
                    if consumed {
                        h.pump(&slot.mailbox);
                    }
                    consumed
                })
                .unwrap_or(false),
            Some(ActiveEditor::Threaded { mailbox, wake, .. }) => {
                mailbox.send_host_key(event, wake)
            }
            None => false,
        }
    }
    fn set_visible(&mut self, visible: bool) -> bool {
        if !self.is_open() || !self.lifecycle.set_visible(visible) {
            return false;
        }
        match &self.active {
            Some(ActiveEditor::Embedded(slot)) => {
                slot.mailbox.host_visible.store(visible, Ordering::Release);
                slot.mailbox.visibility_dirty.store(true, Ordering::Release);
                let delivered = slot
                    .with(|h| {
                        slot.mailbox
                            .visibility_dirty
                            .store(false, Ordering::Release);
                        h.ed.set_visible(visible);
                        h.mgr.set_host_visibility(visible);
                    })
                    .is_some();
                if !delivered {
                    self.wake_slot.wake();
                }
                true
            }
            Some(ActiveEditor::Threaded { mailbox, wake, .. }) => {
                mailbox.host_visible.store(visible, Ordering::Release);
                mailbox.visibility_dirty.store(true, Ordering::Release);
                wake.wake();
                true
            }
            None => false,
        }
    }
    fn on_host_view_event(&mut self, event: moose_core::HostViewEvent) -> bool {
        match event {
            moose_core::HostViewEvent::Visibility(visible) => self.set_visible(visible),
            moose_core::HostViewEvent::ScaleFactor(scale) => {
                if !scale.is_finite() || scale <= 0.0 {
                    return false;
                }
                self.set_scale_factor(scale);
                true
            }
            moose_core::HostViewEvent::ParentAttached(attached) => {
                if attached {
                    self.lifecycle.mark_attached()
                } else {
                    self.lifecycle.mark_detached()
                }
            }
            moose_core::HostViewEvent::Focus(focused) => match &self.active {
                Some(ActiveEditor::Embedded(slot)) => slot
                    .with(|h| {
                        let _ =
                            h.ed.handle_event(morf_os::NativeEvent::FocusChanged(focused));
                        h.pump(&slot.mailbox);
                        true
                    })
                    .unwrap_or(false),
                Some(ActiveEditor::Threaded {
                    mailbox,
                    wake,
                    thread,
                    ..
                }) => {
                    if thread.is_finished() {
                        return false;
                    }
                    lock_unpoison(&mailbox.cold).focus = Some(focused);
                    wake.wake();
                    true
                }
                None => false,
            },
            moose_core::HostViewEvent::Wheel(_) | _ => false,
        }
    }
    fn wants_write(&self) -> bool {
        match &self.active {
            Some(ActiveEditor::Embedded(slot)) => {
                slot.with(|h| h.ed.window().wants_write()).unwrap_or(false)
            }
            _ => false,
        }
    }
    fn set_wayland_sync(&mut self, sync: bool) {
        if let Some(ActiveEditor::Embedded(slot)) = &self.active {
            slot.with(|h| h.ed.window_mut().set_wayland_sync(sync));
        }
    }
    fn set_wayland_transient(&mut self, handle: &str) -> bool {
        self.last_transient = Some(handle.to_owned());
        self.send_wayland_prop(
            |c| c.transient = Some(handle.to_owned()),
            |h| h.ed.window_mut().set_wayland_transient(handle),
        )
    }
    fn set_wayland_activation_token(&mut self, token: &str) -> bool {
        self.last_activation_token = Some(token.to_owned());
        self.send_wayland_prop(
            |c| c.activation_token = Some(token.to_owned()),
            |h| h.ed.window_mut().set_wayland_activation_token(token),
        )
    }

    fn open(&mut self, parent: RawWindowHandle, context: PluginContext) {
        self.close();
        self.is_top_level = false;
        if let Some(cb) = &self.on_top_level_backdrop {
            cb(None);
        }
        self.sync_user_scale();
        self.capture_diag_session_if_unbound();
        self.sync_docking_spec();
        let host_backend = crate::dock::HostDisplayBackend::from_raw_parent(&parent);
        let (pw, ph) = phys_size(self.size, self.scale);
        if let Some(p) = embedded_parent(parent) {
            self.open_embedded_window_full(
                NativeWindow::open(p, pw, ph, self.title),
                context,
                false,
                host_backend,
                None,
            );
            return;
        }
        let Some(parent) = parent_window(parent) else {
            return eprintln!("{}: unsupported parent window handle", self.title);
        };
        let opts = self.open_opts(self.title.to_owned(), false);
        self.open_threaded(parent, context, opts, Some(host_backend));
    }

    fn close(&mut self) {
        let close_start = Instant::now();
        self.is_top_level = false;
        let _ = self.lifecycle.mark_destroyed();
        let Some(active) = self.active.take() else {
            if let Some(hook) = &self.on_close {
                hook();
            }
            return;
        };
        if let Some(dock) = &self.docking {
            dock.shared.on_embedded_close();
        }
        self.wake_token = None;
        if let Some(ctx) = self.active_ctx.take()
            && !self.wake_slot.has_targets()
        {
            ctx.set_editor_waker(None);
        }
        if let Some(hook) = &self.on_wake {
            hook(None);
        }
        let mut mode_label = "embedded";
        let mut children_close_ms = 0u64;
        let mut slot_drop_ms = 0u64;
        let mut thread_wait_ms = 0u64;
        let mut thread_join_ms = 0u64;
        let mut thread_timed_out = false;
        let final_size = match active {
            ActiveEditor::Threaded {
                mailbox,
                wake,
                thread,
                done,
            } => {
                mode_label = "threaded";
                mailbox.stop.store(true, Ordering::Release);
                mailbox.cancel_pending_host_keys();
                wake.wake();
                let wait_start = Instant::now();
                let signaled = wait_thread_done(&done, EDITOR_THREAD_SHUTDOWN_TIMEOUT);
                thread_wait_ms =
                    u64::try_from(wait_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                if signaled {
                    let join_start = Instant::now();
                    let _ = thread.join();
                    thread_join_ms =
                        u64::try_from(join_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                } else {
                    thread_timed_out = true;
                    crate::diagnostics::log_event(
                        "warn",
                        "editor.thread_shutdown_timeout",
                        self.title,
                    );
                }
                mailbox.plugin_window_count.store(0, Ordering::Release);
                mailbox.live_size().unwrap_or(self.size)
            }
            ActiveEditor::Embedded(slot) => {
                let observed_gen = slot.mailbox.editor_host_size_gen.load(Ordering::Acquire);
                let children_start = Instant::now();
                let sz = slot
                    .with(|h| {
                        let s = h.final_size();
                        h.close_all(&slot.mailbox);
                        let _ = slot.mailbox.publish_size_if_current(s, observed_gen);
                        slot.mailbox.live_size().unwrap_or(s)
                    })
                    .unwrap_or_else(|| slot.mailbox.live_size().unwrap_or(self.size));
                children_close_ms =
                    u64::try_from(children_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                let drop_start = Instant::now();
                drop(slot);
                slot_drop_ms = u64::try_from(drop_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                sz
            }
        };
        let final_size = self.fit_size(final_size);
        self.size = final_size;
        let prefs_start = Instant::now();
        if let Some(prefs) = &self.persisted_size {
            prefs.flush_on_close(final_size, self.explicit_initial_size);
        }
        let prefs_flush_ms = u64::try_from(prefs_start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let total_ms = u64::try_from(close_start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let teardown_detail = if mode_label == "threaded" {
            format!(
                "mode=threaded total_ms={total_ms} thread_wait_ms={thread_wait_ms} thread_join_ms={thread_join_ms} timed_out={thread_timed_out} prefs_flush_ms={prefs_flush_ms}"
            )
        } else {
            format!(
                "mode=embedded total_ms={total_ms} children_close_ms={children_close_ms} slot_drop_ms={slot_drop_ms} prefs_flush_ms={prefs_flush_ms}"
            )
        };
        let level = if thread_timed_out || total_ms >= 50 {
            "warn"
        } else {
            "info"
        };
        crate::diagnostics::log_event(level, "editor.close_teardown", &teardown_detail);
        if let Some(session) = &self.diag_session {
            session.record_milestone(
                moose_core::diagnostics::Milestone::EditorCloseOk,
                &teardown_detail,
            );
        }
        if let Some(hook) = &self.on_close_size {
            hook(final_size);
        }
        if let Some(hook) = &self.on_close {
            hook();
        }
    }

    /// Renders one frame of the view at the current logical size and scale in a headless window
    /// (what `cargo moose screenshot` and `moose_test::assert_screenshot` capture): RGBA8 at physical size.
    fn screenshot(&mut self, params: Arc<dyn moose_params::Params>) -> Option<(Vec<u8>, u32, u32)> {
        let diag_session = self
            .diag_session
            .clone()
            .or_else(moose_core::diagnostics::current_session);
        with_opt_diag_session(diag_session.as_ref(), || {
            let view = self.build_headless_view(for_test_params(params));
            // `cargo moose screenshot --scale` and `*_at_scale` set the override; a headless editor never gets a host scale.
            let scale = moose_core::screenshot::override_scale().unwrap_or(self.scale);
            let mut ed = MorfEditor::open(
                ParentWindow::Headless,
                self.size.0,
                self.size.1,
                scale,
                self.title,
                view,
            )
            .ok()?;
            if let Some(us) = self.bounds_handle.user_scale_override() {
                ed.set_user_scale_override(Some(us));
            }
            ed.set_declared_min_size(self.min_size());
            ed.set_max_size(self.max);
            ed.tick(1.0 / 60.0).ok()?;
            let px = ed.pixmap();
            Some((px.data().to_vec(), px.width(), px.height()))
        })
    }

    fn standalone_window_host(&self) -> Option<Box<dyn moose_core::editor::StandaloneWindowHost>> {
        Some(crate::standalone::standalone_window_host())
    }
}

impl PluginEditor {
    fn build_headless_view(&mut self, ctx: PluginContext) -> DynView {
        self.sync_user_scale();
        let diag_session = self
            .diag_session
            .clone()
            .or_else(moose_core::diagnostics::current_session);
        with_opt_diag_session(diag_session.as_ref(), || {
            let wins =
                EditorWindows::new_with_dock(WindowCaps::default(), self.active_dock_controller());
            DynView {
                inner: (self.build)(ctx, wins),
                fallback_bounds: self.host_bounds,
                suppress_host_bounds: false,
                host_resize: None,
                updates: None,
            }
        })
    }

    /// Builds a headless [`morf::host::Driver`] over this editor's view without opening a window,
    /// allocating a framebuffer, or attaching the update-check overlay.
    pub(crate) fn headless_driver(&mut self, ctx: PluginContext) -> morf::host::Driver<DynView> {
        let view = self.build_headless_view(ctx);
        let mut driver = morf::host::Driver::new(
            view,
            Ui::new(morf::Look::StudioDark),
            morf::Size::new(self.size.0 as f32, self.size.1 as f32),
            self.scale,
        );
        driver.set_os_dpi(self.scale);
        if let Some(us) = self.bounds_handle.user_scale_override() {
            driver.set_user_scale_override(Some(us));
        }
        if let Some(hs) = self.host_scale_override {
            driver.set_host_scale_override(Some(hs));
        }
        driver
    }
}

impl Drop for PluginEditor {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod child_window_tests {
    use super::*;
    use morf::prelude::{Color, El, Ui, block};
    use morf_os::{NativeButton, NativeEvent, NativeMods, Placement};
    use std::cell::Cell;

    struct MainSettingView {
        setting: Rc<Cell<u32>>,
        seen: u32,
        builds: Rc<Cell<u32>>,
    }
    impl View for MainSettingView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            self.seen = self.setting.get();
            self.builds.set(self.builds.get() + 1);
            let tint = if self.seen > 0 {
                Color::from_rgba8(40, 180, 90, 255)
            } else {
                Color::from_rgba8(20, 20, 25, 255)
            };
            block(200.0, 120.0).fill(tint)
        }
        fn changed(&mut self) -> bool {
            self.seen != self.setting.get()
        }
        fn wants_frame(&self) -> bool {
            false
        }
    }

    struct ChildSettingView {
        setting: Rc<Cell<u32>>,
        builds: Rc<Cell<u32>>,
    }
    impl View for ChildSettingView {
        fn build(&mut self, ui: &mut Ui) -> El {
            self.builds.set(self.builds.get() + 1);
            if ui.clicked("toggle") {
                self.setting.set(self.setting.get() + 1);
            }
            block(120.0, 80.0)
                .fill(Color::from_rgba8(60, 60, 70, 255))
                .id("toggle")
        }
        fn changed(&mut self) -> bool {
            false
        }
        fn wants_frame(&self) -> bool {
            false
        }
    }

    #[test]
    fn popup_tick_failure_falls_back_without_dismissing_the_dialog() {
        for failed in [false, true] {
            let owner = NativeWindow::open(ParentWindow::Headless, 200, 120, "Owner").unwrap();
            let wins = EditorWindows::headless(owner.window_caps());
            assert!(!wins.is_hosted_macos());
            let mut mgr = PluginWindowManager::new(owner.window_caps());
            let mut host = crate::PopupWindowHost::new(true);
            assert!(host.sync(
                &wins,
                &[(1, crate::PopupWindowSpec::new("Card", (120, 80)))],
                |_| Box::new(ChildSettingView {
                    setting: Rc::new(Cell::new(0)),
                    builds: Rc::new(Cell::new(0))
                })
            ));
            wins.flush_into(&mut mgr, &owner);
            host.poll(&wins);
            let id = mgr.windows[0].id;
            mgr.finish_child(
                id,
                if failed {
                    Err(WindowError::PresentFailed)
                } else {
                    Ok(())
                },
            );
            assert!(wins.sync_from(&mut mgr));
            assert!(host.poll(&wins));
            assert_eq!(host.take_failed(), if failed { vec![1] } else { vec![] });
            assert_eq!(host.take_closed(), if failed { vec![] } else { vec![1] });
            assert_eq!(host.is_native_active(), !failed);
        }
    }

    #[test]
    fn child_window_setting_change_immediately_repaints_main_window_and_backdrop_op_updates() {
        let setting = Rc::new(Cell::new(0u32));
        let main_builds = Rc::new(Cell::new(0u32));
        let child_builds = Rc::new(Cell::new(0u32));

        let mut owner =
            NativeWindow::open(ParentWindow::Headless, 200, 120, "Main").expect("open main");
        owner.set_window_caps(WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: Backdrop::Frosted,
        });
        let caps = owner.window_caps();
        let win_handle = EditorWindows::new(caps);
        let mut mgr = PluginWindowManager::new(caps);
        let mailbox = EditorMailbox::new((200, 120));
        let mut ed = MorfEditor::from_window(
            owner,
            200,
            120,
            1.0,
            Backdrop::Opaque,
            MainSettingView {
                setting: Rc::clone(&setting),
                seen: 0,
                builds: Rc::clone(&main_builds),
            },
        )
        .expect("editor");

        // Open child window via EditorWindows
        let req = WindowRequest {
            title: "Settings".to_owned(),
            size: (120, 80),
            min_size: (60, 40),
            resizable: true,
            backdrop: Backdrop::Opaque,
            placement: Placement::Centered,
            focus: false,
        };
        let reply = win_handle.queue_open(
            req,
            UserIntent::from_input(0, 0),
            ChildSettingView {
                setting: Rc::clone(&setting),
                builds: Rc::clone(&child_builds),
            },
        );

        // Initial settle: main builds once, child opens and builds once.
        assert!(ed.tick(1.0 / 60.0).expect("main init tick"));
        let _ = step_windows(&mut ed, &mut mgr, &win_handle, &mailbox, 1.0 / 60.0, None);
        let opened = reply.borrow().expect("open reply").expect("child opened");
        assert_eq!(opened.backdrop, Backdrop::Opaque);
        assert_eq!(main_builds.get(), 1);
        assert!(child_builds.get() >= 1);

        // Both windows are now 0 Hz idle (neither wants_frame nor animating).
        assert!(!ed.tick(1.0 / 60.0).expect("idle main"));
        assert!(!step_windows(
            &mut ed,
            &mut mgr,
            &win_handle,
            &mailbox,
            1.0 / 60.0,
            None
        ));

        // Simulate user clicking the setting button inside the child window.
        let mods = NativeMods::default();
        let child_ed = &mut mgr.find_mut(opened.id).expect("child").editor;
        child_ed
            .handle_event(NativeEvent::PointerMove(40.0, 40.0, mods))
            .expect("move");
        child_ed
            .handle_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                40.0,
                40.0,
                mods,
            ))
            .expect("down");
        child_ed
            .handle_event(NativeEvent::PointerUp(
                NativeButton::Primary,
                40.0,
                40.0,
                mods,
            ))
            .expect("up");

        // Exact run_with / EmbeddedEditor::pump order: main ticks FIRST (returns false), then step_windows runs.
        assert!(!ed.tick(1.0 / 60.0).expect("main before child click"));
        let _ = step_windows(&mut ed, &mut mgr, &win_handle, &mailbox, 1.0 / 60.0, None);

        assert_eq!(
            setting.get(),
            1,
            "child window click must mutate shared setting"
        );
        assert_eq!(
            main_builds.get(),
            2,
            "main window must repaint immediately without sleeping at 0 Hz"
        );
        assert_eq!(
            ed.driver().view().seen,
            1,
            "main view must observe updated setting"
        );

        // Verify direct tick_all also signals true when a child renders a discrete update.
        let child_ed = &mut mgr.find_mut(opened.id).expect("child").editor;
        child_ed
            .handle_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                40.0,
                40.0,
                mods,
            ))
            .expect("down 2");
        child_ed
            .handle_event(NativeEvent::PointerUp(
                NativeButton::Primary,
                40.0,
                40.0,
                mods,
            ))
            .expect("up 2");
        assert!(
            mgr.tick_all(1.0 / 60.0),
            "tick_all must return true when any child window rendered"
        );
        assert_eq!(setting.get(), 2);

        // Verify WindowOp::SetBackdrop live-updates the open child window's backdrop.
        win_handle.set_backdrop(opened.id, Backdrop::Frosted);
        let _ = step_windows(&mut ed, &mut mgr, &win_handle, &mailbox, 1.0 / 60.0, None);
        assert_eq!(mgr.backdrop(opened.id), Some(Backdrop::Frosted));
        assert_eq!(
            mgr.window(opened.id).expect("child win").granted_backdrop(),
            Backdrop::Frosted
        );
    }

    #[test]
    fn plugin_editor_exposes_aspect_ratio_and_fits_bounds() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut morf::Ui) -> morf::El {
                morf::prelude::block(0.0, 0.0)
            }
        }
        let plain = PluginEditor::new("Plain", (440, 156), (330, 117), |_| EmptyView);
        assert_eq!(plain.aspect_ratio(), None);

        let zero = PluginEditor::new("Zero", (440, 156), (330, 117), |_| EmptyView)
            .with_aspect_ratio(0, 39);
        assert_eq!(zero.aspect_ratio(), None);

        let closed = Arc::new(Mutex::new(None));
        let closed_slot = Arc::clone(&closed);
        let mut locked = PluginEditor::new("Locked", (616, 218), (440, 156), |_| EmptyView)
            .max_size_limit((1760, 624))
            .with_aspect_ratio(110, 39)
            .on_close_size(move |sz| {
                *closed_slot.lock().unwrap() = Some(sz);
            });
        assert_eq!(locked.aspect_ratio(), Some((110, 39)));
        assert_eq!(
            moose_core::editor::fit_logical_size(880, 600, &locked),
            (880, 312)
        );
        assert_eq!(
            moose_core::editor::fit_logical_size(1200, 312, &locked),
            (880, 312)
        );

        // Commit-time set_size preserves host-negotiated sizes within [min, max] (no 1px shrink).
        assert!(locked.set_size(882, 313));
        assert_eq!(locked.size(), (882, 313));

        // Closing after an off-ratio native resize fits both retained self.size and on_close_size.
        let mailbox = Arc::new(EditorMailbox::new((1000, 312)));
        let headless =
            NativeWindow::open(ParentWindow::Headless, 440, 156, "Locked").expect("headless");
        let wake = headless.wake_handle();
        let done = Arc::new((Mutex::new(true), Condvar::new()));
        let thread = std::thread::spawn(|| {});
        locked.active = Some(ActiveEditor::Threaded {
            mailbox,
            wake,
            thread,
            done,
        });
        locked.close();
        assert_eq!(locked.size(), (880, 312));
        assert_eq!(*closed.lock().unwrap(), Some((880, 312)));
    }

    #[test]
    fn embedded_parent_routes_appkit_win32_and_wayland_but_keeps_x11_and_null_win32_threaded() {
        let non_null = std::ptr::dangling_mut::<std::ffi::c_void>();
        assert_eq!(
            embedded_parent(RawWindowHandle::AppKit(non_null)),
            Some(ParentWindow::AppKit(non_null as usize))
        );
        assert_eq!(
            embedded_parent(RawWindowHandle::AppKit(std::ptr::null_mut())),
            Some(ParentWindow::AppKit(0))
        );
        assert_eq!(
            embedded_parent(RawWindowHandle::Win32(non_null)),
            Some(ParentWindow::Win32(non_null as usize))
        );
        assert_eq!(
            embedded_parent(RawWindowHandle::Win32(std::ptr::null_mut())),
            None,
            "null Win32 handle is top-level standalone and must stay threaded"
        );
        assert_eq!(
            embedded_parent(RawWindowHandle::X11(0x1234)),
            None,
            "Linux X11 embedding must stay threaded"
        );
        assert_eq!(
            embedded_parent(RawWindowHandle::WaylandSurface {
                display: non_null,
                surface: non_null
            }),
            Some(ParentWindow::WaylandOnDisplay {
                display: non_null as usize,
                surface: non_null as usize
            })
        );
    }

    #[test]
    fn embedded_host_thread_lifecycle_pumps_via_timer_and_idle_resizes_and_closes_cleanly() {
        struct CounterView {
            builds: Arc<std::sync::atomic::AtomicUsize>,
            dirty: Arc<AtomicBool>,
        }
        impl View for CounterView {
            fn build(&mut self, _ui: &mut morf::Ui) -> morf::El {
                self.builds.fetch_add(1, Ordering::SeqCst);
                morf::prelude::block(64.0, 32.0).fill(morf::Color::oklch(0.6, 0.1, 180.0))
            }
            fn changed(&mut self) -> bool {
                self.dirty.swap(false, Ordering::AcqRel)
            }
        }
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let builds_clone = Arc::clone(&builds);
        let dirty = Arc::new(AtomicBool::new(false));
        let dirty_clone = Arc::clone(&dirty);
        let closed_size = Arc::new(Mutex::new(None));
        let closed_slot = Arc::clone(&closed_size);

        let mut editor =
            PluginEditor::new("EmbeddedHostThread", (400, 200), (200, 100), move |_| {
                CounterView {
                    builds: Arc::clone(&builds_clone),
                    dirty: Arc::clone(&dirty_clone),
                }
            })
            .max_size_limit((1200, 600))
            .with_aspect_ratio(2, 1)
            .on_close_size(move |sz| {
                *closed_slot.lock().unwrap() = Some(sz);
            });

        let win = NativeWindow::open(ParentWindow::Headless, 400, 200, "EmbeddedHostThread");
        editor.open_embedded_window(
            win,
            moose_core::editor::for_test_params(Arc::new(moose_params::DynamicParams::<0>::new())),
        );
        assert!(
            editor.is_open(),
            "embedded editor must open synchronously on host thread"
        );
        assert!(matches!(editor.active, Some(ActiveEditor::Embedded(_))));

        // Helper to advance the embedded frame clock past one 60 Hz refresh interval without sleeping.
        let advance_frame = |ed: &PluginEditor| {
            if let Some(ActiveEditor::Embedded(slot)) = &ed.active {
                slot.with(|h| {
                    h.last = h
                        .last
                        .checked_sub(Duration::from_millis(25))
                        .unwrap_or(h.last);
                });
            }
        };

        // Pump via host timer (VST3/CLAP/AU) and idle (AAX/standalone).
        advance_frame(&editor);
        editor.on_timer();
        assert_eq!(
            builds.load(Ordering::SeqCst),
            1,
            "on_timer must render initial frame on the host thread"
        );

        // Resize, scale change, dirty view update, and idle() pump while embedded.
        // Note: `set_size` / `set_scale_factor` invoke `notify_mailbox` -> `pump`, which may
        // legitimately render if >1 refresh interval elapsed under parallel test load; snapshot
        // `builds` immediately before setting `dirty` so `idle()` is asserted deterministically.
        assert!(editor.set_size(600, 300));
        assert_eq!(editor.size(), (600, 300));
        editor.set_scale_factor(2.0);
        let builds_before_idle = builds.load(Ordering::SeqCst);
        dirty.store(true, Ordering::Release);
        advance_frame(&editor);
        editor.idle();
        assert_eq!(
            builds.load(Ordering::SeqCst),
            builds_before_idle + 1,
            "idle() must pump Embedded editors on the host thread"
        );
        assert_eq!(
            editor.scale, 2.0,
            "scale factor must update on embedded editor"
        );
        assert_eq!(
            editor.window_scale(),
            if cfg!(target_os = "macos") {
                None
            } else {
                Some(2.0)
            },
            "scale factor must propagate on host-thread pump"
        );

        editor.host_visibility(false);
        editor.on_timer();
        editor.host_visibility(true);
        editor.set_backdrop(Backdrop::Frosted);
        let builds_before_timer = builds.load(Ordering::SeqCst);
        dirty.store(true, Ordering::Release);
        advance_frame(&editor);
        editor.on_timer();
        assert_eq!(
            builds.load(Ordering::SeqCst),
            builds_before_timer + 1,
            "on_timer must continue pumping after visibility/backdrop updates"
        );

        // Close synchronously on host thread and persist final logical size.
        editor.close();
        assert!(!editor.is_open());
        assert_eq!(*closed_size.lock().unwrap(), Some((600, 300)));
    }

    #[test]
    fn wait_thread_done_respects_signal_and_bounded_timeout() {
        let signaled = Arc::new((Mutex::new(true), Condvar::new()));
        assert!(wait_thread_done(&signaled, Duration::from_millis(50)));

        let stuck = Arc::new((Mutex::new(false), Condvar::new()));
        let start = Instant::now();
        assert!(!wait_thread_done(&stuck, Duration::from_millis(25)));
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "wait_thread_done must not block indefinitely"
        );
    }

    #[test]
    fn embedded_on_host_key_claims_view_shortcuts_and_declines_unclaimed_keys() {
        use moose_core::{HostKeyEvent, HostKeyModifiers, HostVirtualKey};
        use morf::{Key, Mods};
        struct ShortcutView {
            spaces: Arc<AtomicUsize>,
            ctrl_a: Arc<AtomicUsize>,
        }
        impl View for ShortcutView {
            fn build(&mut self, ui: &mut Ui) -> morf::El {
                for press in ui.keys() {
                    if press.key == Key::Space {
                        self.spaces.fetch_add(1, Ordering::SeqCst);
                    }
                    if press.key == Key::Char('a') && press.mods.ctrl {
                        self.ctrl_a.fetch_add(1, Ordering::SeqCst);
                    }
                }
                morf::prelude::spacer()
            }
            fn claims_key(&self, key: &Key, mods: Mods) -> bool {
                *key == Key::Space || (*key == Key::Char('a') && mods.ctrl)
            }
        }

        let spaces = Arc::new(AtomicUsize::new(0));
        let ctrl_a = Arc::new(AtomicUsize::new(0));
        let (s_clone, a_clone) = (Arc::clone(&spaces), Arc::clone(&ctrl_a));
        let mut editor = PluginEditor::new("HostKeyTest", (400, 200), (200, 100), move |_| {
            ShortcutView {
                spaces: Arc::clone(&s_clone),
                ctrl_a: Arc::clone(&a_clone),
            }
        });
        let win = NativeWindow::open(ParentWindow::Headless, 400, 200, "HostKeyTest");
        editor.open_embedded_window(
            win,
            moose_core::editor::for_test_params(Arc::new(moose_params::DynamicParams::<0>::new())),
        );

        let space_down = HostKeyEvent {
            character: Some(' '),
            virtual_key: Some(HostVirtualKey::Space),
            modifiers: HostKeyModifiers::default(),
            pressed: true,
        };
        assert!(
            editor.on_host_key(space_down),
            "claimed Space must return true"
        );
        assert_eq!(spaces.load(Ordering::SeqCst), 1);

        let ctrl_a_down = HostKeyEvent {
            character: Some('a'),
            virtual_key: None,
            modifiers: HostKeyModifiers {
                ctrl: true,
                ..HostKeyModifiers::default()
            },
            pressed: true,
        };
        assert!(
            editor.on_host_key(ctrl_a_down),
            "claimed Ctrl+A must return true"
        );
        assert_eq!(ctrl_a.load(Ordering::SeqCst), 1);

        let ctrl_a_ascii_ctrl = HostKeyEvent {
            character: Some('\u{0001}'),
            virtual_key: None,
            modifiers: HostKeyModifiers {
                ctrl: true,
                ..HostKeyModifiers::default()
            },
            pressed: true,
        };
        assert!(
            editor.on_host_key(ctrl_a_ascii_ctrl),
            "Win32 Ctrl+A ASCII 0x01 must map to Ctrl+a"
        );
        assert_eq!(ctrl_a.load(Ordering::SeqCst), 2);

        let unclaimed = HostKeyEvent {
            character: Some('x'),
            virtual_key: None,
            modifiers: HostKeyModifiers::default(),
            pressed: true,
        };
        assert!(
            !editor.on_host_key(unclaimed),
            "unclaimed key must return false"
        );
        editor.close();
    }

    #[derive(Default)]
    struct RecordingHost {
        rescaled: Mutex<Vec<f64>>,
        resizes: Mutex<Vec<(u32, u32)>>,
    }

    impl moose_core::editor::EditorBridge for RecordingHost {
        fn begin_edit(&self, _id: u32) {}
        fn set_param(&self, _id: u32, _normalized: f64) {}
        fn end_edit(&self, _id: u32) {}
        fn request_resize(&self, w: u32, h: u32) -> bool {
            lock_unpoison(&self.resizes).push((w, h));
            true
        }
        fn get_param(&self, _id: u32) -> f64 {
            0.0
        }
        fn get_param_plain(&self, _id: u32) -> f64 {
            0.0
        }
        fn format_param(&self, _id: u32) -> String {
            String::new()
        }
        fn get_meter(&self, _id: u32) -> f32 {
            0.0
        }
        fn get_state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _data: Vec<u8>) {}
        fn transport(&self) -> Option<moose_core::TransportInfo> {
            None
        }
    }

    impl moose_core::editor::HostContext for RecordingHost {
        fn window_rescaled(&self, scale: f64) {
            lock_unpoison(&self.rescaled).push(scale);
        }
    }

    fn recording_context() -> (Arc<RecordingHost>, PluginContext) {
        let host = Arc::new(RecordingHost::default());
        let params: Arc<dyn moose_params::Params> =
            Arc::new(moose_params::DynamicParams::<0>::new());
        let ctx = PluginContext::from_host(
            Arc::clone(&host) as Arc<dyn moose_core::editor::HostContext>,
            params,
        );
        (host, ctx)
    }

    #[test]
    fn initial_hidpi_open_and_unsolicited_scale_changed_negotiate_with_host_context() {
        struct BoxView;
        impl View for BoxView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(800.0, 500.0)
            }
        }

        let (host, ctx) = recording_context();
        let mut editor = PluginEditor::new("HidpiNegotiation", (800, 500), (400, 250), |_| BoxView);

        // Pre-DPI 1.0x open on a 2.0x Retina / Win32 monitor:
        // NativeWindow initially opens at 800x500 pixels while reporting scale_factor() == 2.0.
        let mut win =
            NativeWindow::open(ParentWindow::Headless, 800, 500, "HidpiNegotiation").expect("open");
        win.set_scale(2.0);
        editor.open_embedded_window(Ok(win), ctx.clone());

        assert_eq!(
            editor.size(),
            (800, 500),
            "logical size must stay 800x500 (no 0.5x double-division)"
        );
        if !cfg!(target_os = "macos") {
            assert_eq!(
                editor.window_scale(),
                Some(2.0),
                "window_scale must report 2.0x for note_window_first_dpi"
            );
        }
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            let snap = slot
                .with(|h| (h.ed.window().size(), h.ed.window().scale_factor()))
                .expect("embedded slot");
            assert_eq!(snap.0, (1600, 1000));
            assert!((snap.1 - 2.0).abs() < 1e-6);

            // Simulate unsolicited OS monitor move to 1.5x DPI (host_scale_override is None).
            slot.with(|h| {
                h.ed.handle_event(NativeEvent::ScaleChanged(1.5))
                    .expect("scale 1.5");
                h.pump(&slot.mailbox);
            });
        } else {
            panic!("expected Embedded active editor");
        }

        assert_eq!(lock_unpoison(&host.rescaled).as_slice(), &[1.5]);
        assert_eq!(lock_unpoison(&host.resizes).as_slice(), &[(800, 500)]);

        // Host commits set_size(900, 600): native window physical size updates to 1350x900 @ 1.5x.
        assert!(editor.set_size(900, 600));
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            let phys = slot.with(|h| h.ed.window().size()).expect("slot");
            assert_eq!(phys, (1350, 900));
        }
        editor.close();

        // Top-level floating/docked windows must NEVER inherit DAW host_scale_override.
        editor.set_scale_factor(1.75);
        assert!(editor.open_floating_headless(ctx, "TopFloating", Arc::new(|| {})));
        if !cfg!(target_os = "macos") {
            assert_eq!(
                editor.window_scale(),
                Some(1.0),
                "top-level floating window must not inherit DAW host_scale_override 1.75"
            );
        }
        editor.close();
    }

    #[test]
    fn host_bounds_fixed_vs_proportional_and_dynamic_scale_sync_editor_constraints() {
        struct PlainView;
        impl View for PlainView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(100.0, 100.0)
            }
        }

        // Fixed HostBounds -> can_resize() == false, min == default == max.
        let fixed =
            PluginEditor::from_bounds("FixedEditor", morf::HostBounds::fixed((720, 440)), |_| {
                PlainView
            });
        assert!(
            !fixed.can_resize(),
            "HostBounds::fixed must report can_resize() == false"
        );
        assert!(!fixed.can_maximize());
        assert_eq!(fixed.size(), (720, 440));
        assert_eq!(fixed.min_size(), (720, 440));
        assert_eq!(fixed.max_size(), (720, 440));
        assert_eq!(fixed.aspect_ratio(), None);

        // Aspect-locked HostBounds stay resizable and publish the ratio.
        let prop = PluginEditor::from_bounds(
            "PropEditor",
            morf::HostBounds::new((960, 600), (480, 300)).with_aspect_ratio(8, 5),
            |_| PlainView,
        );
        assert!(prop.can_resize());
        assert_eq!(prop.aspect_ratio(), Some((8, 5)));

        // Lock-free EditorBoundsHandle keeps Editor::min_size() synced across 1.0x -> 1.5x -> 1.0x.
        let bounds_handle = EditorBoundsHandle::new();
        let mut scaled = PluginEditor::from_bounds(
            "ScaledEditor",
            morf::HostBounds::new((800, 500), (600, 400)),
            |_| PlainView,
        )
        .with_bounds_handle(bounds_handle.clone());
        assert_eq!(scaled.min_size(), (600, 400));

        let (_, ctx) = recording_context();
        scaled.open_headless(ctx);
        bounds_handle.set_user_scale_override(Some(1.5));
        assert_eq!(
            scaled.min_size(),
            (900, 600),
            "1.5x user_scale_override must immediately raise Editor::min_size()"
        );
        // Host requests 700x450 while at 1.5x -> clamped up to (900, 600).
        assert!(scaled.set_size(700, 450));
        assert_eq!(scaled.size(), (900, 600));

        // Shrinking user_scale_override back to None (1.0x) immediately lowers min_size() to (600, 400).
        bounds_handle.set_user_scale_override(None);
        assert_eq!(scaled.min_size(), (600, 400));
        assert!(scaled.set_size(700, 450));
        assert_eq!(scaled.size(), (700, 450));
        scaled.close();
    }

    #[test]
    fn dock_slot_survives_editor_close_and_drop_wakes_both_and_recovers_on_native_close() {
        use crate::dock::{
            DockConfig, DockPersistState, DockSlot, EditorDock, EditorMode, dock_return_to_host_id,
        };

        struct DockTestView {
            renders: Arc<AtomicUsize>,
            wake_flag: Arc<AtomicBool>,
        }

        impl View for DockTestView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                self.renders.fetch_add(1, Ordering::SeqCst);
                block(320.0, 180.0).fill(Color::from_rgba8(30, 120, 200, 255))
            }
            fn changed(&mut self) -> bool {
                self.wake_flag.swap(false, Ordering::AcqRel)
            }
        }

        let slot = DockSlot::new();
        assert!(!slot.is_any_open());
        assert_eq!(slot.active_mode(), EditorMode::Embedded);

        let open_transitions = Arc::new(Mutex::new(Vec::<bool>::new()));
        let open_transitions_cb = Arc::clone(&open_transitions);
        slot.on_any_open_changed(move |open| {
            lock_unpoison(&open_transitions_cb).push(open);
        });

        let persisted = Arc::new(Mutex::new(Vec::<DockPersistState>::new()));
        let persisted_cb = Arc::clone(&persisted);

        let renders = Arc::new(AtomicUsize::new(0));
        let seen_dock = Arc::new(Mutex::new(None::<EditorDock>));
        let wake_flag = Arc::new(AtomicBool::new(false));
        let emb_wakes = Arc::new(Mutex::new(0usize));

        let make_editor = || {
            let r = Arc::clone(&renders);
            let sd = Arc::clone(&seen_dock);
            let wf = Arc::clone(&wake_flag);
            let p_cb = Arc::clone(&persisted_cb);
            let ew = Arc::clone(&emb_wakes);
            PluginEditor::from_bounds_with_windows(
                "UniversalDockTest",
                morf::HostBounds::new((800, 500), (480, 300)),
                move |_ctx, wins| {
                    *lock_unpoison(&sd) = wins.dock().cloned();
                    DockTestView {
                        renders: Arc::clone(&r),
                        wake_flag: Arc::clone(&wf),
                    }
                },
            )
            .with_docking(
                DockConfig::new(&slot)
                    .with_headless(Some((0, 0, 1920, 1080)))
                    .with_initial_thickness_pt(240)
                    .with_on_persist(move |st| {
                        lock_unpoison(&p_cb).push(st.clone());
                    }),
            )
            .on_wake(move |h| {
                if h.is_some() {
                    *lock_unpoison(&ew) += 1;
                }
            })
        };

        let (_, ctx) = recording_context();
        let mut editor = make_editor();
        let win =
            NativeWindow::open(ParentWindow::Headless, 800, 500, "UniversalDockTest").expect("win");
        editor.open_embedded_window(Ok(win), ctx.clone());
        assert!(slot.is_any_open());
        assert!(slot.is_embedded_open());
        assert!(!slot.is_detached_open());
        assert_eq!(*lock_unpoison(&emb_wakes), 1);

        let dock_ctrl = lock_unpoison(&seen_dock)
            .clone()
            .expect("EditorWindows::dock() must be Some when with_docking is configured");
        assert_eq!(dock_ctrl.mode(), EditorMode::Embedded);
        assert_eq!(dock_ctrl.thickness_pt(), 240);

        // Detach to Docked(DockEdge::Top): detached headless docked editor opens & reserves work area,
        // while embedded DAW editor switches to the 0 Hz "Detached — Return to Host" stub.
        dock_ctrl.set_mode(EditorMode::Docked(morf_os::DockEdge::Top));
        assert!(slot.wait_idle(Duration::from_secs(10)));
        assert_eq!(
            slot.active_mode(),
            EditorMode::Docked(morf_os::DockEdge::Top)
        );
        assert!(slot.is_detached_open());
        assert!(slot.is_reserved());

        // Pump embedded DAW editor once: verify it renders the "Detached — Return to Host" button
        // and then rests at 0 Hz idle (wants_frame == false).
        if let Some(ActiveEditor::Embedded(emb_slot)) = &editor.active {
            emb_slot.with(|h| {
                h.last = h
                    .last
                    .checked_sub(Duration::from_millis(30))
                    .unwrap_or(h.last);
                h.pump(&emb_slot.mailbox);
                assert!(
                    h.ed.driver().ui().rect(dock_return_to_host_id()).is_some(),
                    "embedded editor must render Detached — Return to Host stub while docked"
                );
                assert!(
                    !h.ed.driver().wants_frame(),
                    "embedded stub must be 0 Hz idle"
                );
            });
        }

        // Composite real-time wake rings BOTH embedded and detached editors.
        let before_renders = renders.load(Ordering::SeqCst);
        wake_flag.store(true, Ordering::Release);
        slot.wake();
        let deadline = Instant::now() + Duration::from_secs(10);
        while renders.load(Ordering::SeqCst) <= before_renders && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            renders.load(Ordering::SeqCst) > before_renders,
            "DockSlot::wake() must wake the detached editor"
        );

        // Live thickness update without commit does NOT persist; commit = true persists.
        let persist_count_before = lock_unpoison(&persisted).len();
        dock_ctrl.set_thickness_pt(300, false);
        assert_eq!(dock_ctrl.thickness_pt(), 300);
        assert_eq!(lock_unpoison(&persisted).len(), persist_count_before);
        dock_ctrl.set_thickness_pt(310, true);
        assert_eq!(dock_ctrl.thickness_pt(), 310);
        assert_eq!(lock_unpoison(&persisted).len(), persist_count_before + 1);

        // DAW closes and drops PluginEditor: DockSlot MUST keep detached window open and live!
        editor.close();
        drop(editor);
        assert!(!slot.is_embedded_open());
        assert!(
            slot.is_detached_open() && slot.is_any_open(),
            "DockSlot must survive Editor::close() and drop(PluginEditor)"
        );

        // Re-open embedded DAW editor while still docked, then simulate native OS CloseRequested on
        // the detached window: must atomically revert to Embedded, persist Embedded, and wake embedded UI!
        let mut editor2 = make_editor();
        let win2 = NativeWindow::open(ParentWindow::Headless, 800, 500, "UniversalDockTest2")
            .expect("win2");
        editor2.open_embedded_window(Ok(win2), ctx);
        assert!(slot.is_embedded_open() && slot.is_detached_open());

        assert!(slot.simulate_native_close());
        let close_deadline = Instant::now() + Duration::from_secs(10);
        while slot.is_detached_open() && Instant::now() < close_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!slot.is_detached_open());
        assert_eq!(slot.active_mode(), EditorMode::Embedded);
        assert_eq!(
            lock_unpoison(&persisted).last().map(|s| s.mode),
            Some(EditorMode::Embedded),
            "native close on detached window must persist EditorMode::Embedded"
        );

        // Pump embedded DAW editor: stub button must disappear as real view returns to host!
        if let Some(ActiveEditor::Embedded(emb_slot)) = &editor2.active {
            emb_slot.with(|h| {
                h.last = h
                    .last
                    .checked_sub(Duration::from_millis(30))
                    .unwrap_or(h.last);
                h.pump(&emb_slot.mailbox);
                assert!(
                    h.ed.driver().ui().rect(dock_return_to_host_id()).is_none(),
                    "embedded editor must restore main plugin UI after detached native close"
                );
            });
        }

        editor2.close();
        drop(editor2);
        let _ = make_editor;
        drop(persisted_cb);
        assert!(!slot.is_any_open());
        assert!(!dock_ctrl.is_any_open());
        dock_ctrl.wake();
        slot.shutdown();
        // Verify all captured cold closures (on_persist, on_any_open_changed, build/spec) dropped on shutdown().
        assert_eq!(
            Arc::strong_count(&persisted),
            1,
            "DockSlot::shutdown() must release captured on_persist closure"
        );
        assert_eq!(
            Arc::strong_count(&open_transitions),
            1,
            "DockSlot::shutdown() must release captured on_any_open_changed closure"
        );
        assert_eq!(
            lock_unpoison(&open_transitions).as_slice(),
            &[true, false],
            "is_any_open must stay true across intermediate Editor::close() while detached and only turn false when both close"
        );
    }

    #[test]
    fn an_editor_resized_to_2x_shrinks_straight_back_to_host_bounds_min() {
        struct FloorView;
        impl View for FloorView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                block(480.0, 300.0).min_w(480.0).min_h(300.0)
            }
        }

        let bounds = morf::HostBounds::new((800, 500), (480, 300));
        let mut editor = PluginEditor::from_bounds("Shrink2xTest", bounds, |_| FloorView);
        let (_, ctx) = recording_context();
        let win =
            NativeWindow::open(ParentWindow::Headless, 800, 500, "Shrink2xTest").expect("open");
        editor.open_embedded_window(Ok(win), ctx);

        // Resize up to 2x (1600x1000) and pump frame so live_min_size is published at 2x zoom.
        assert!(editor.set_size(1600, 1000));
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                h.last = h
                    .last
                    .checked_sub(Duration::from_millis(30))
                    .unwrap_or(h.last);
                h.pump(&slot.mailbox);
                assert_eq!(
                    h.ed.bounded_min_size(),
                    (480, 300),
                    "2x resize must never raise bounded_min_size above HostBounds.min"
                );
            });
        }
        assert_eq!(
            editor.min_size(),
            (480, 300),
            "Editor::min_size() at 2x must stay at HostBounds.min (480, 300)"
        );

        // Shrink straight back to HostBounds.min (480, 300) in a single set_size!
        assert!(editor.set_size(480, 300));
        assert_eq!(editor.size(), (480, 300));
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                h.last = h
                    .last
                    .checked_sub(Duration::from_millis(30))
                    .unwrap_or(h.last);
                h.pump(&slot.mailbox);
                assert_eq!(
                    h.ed.logical_size(),
                    (480, 300),
                    "subsequent tick must not grow window back up from HostBounds.min"
                );
            });
        }
        assert_eq!(editor.size(), (480, 300));
        editor.close();
    }

    fn empty_test_ctx() -> PluginContext {
        moose_core::editor::for_test_params(Arc::new(moose_params::DynamicParams::<0>::new()))
    }

    fn test_popup_request(title: &str) -> WindowRequest {
        WindowRequest {
            title: title.to_owned(),
            size: (320, 200),
            min_size: (160, 100),
            resizable: true,
            backdrop: Backdrop::Opaque,
            placement: Placement::Centered,
            focus: false,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn embedded_linux_event_fd_mux_wakes_on_child_fd_and_cleans_up_on_close() {
        use std::io::{Read as _, Write as _};
        use std::os::fd::AsRawFd as _;

        let (mut primary_rx, mut primary_tx) = std::io::pipe().expect("primary pipe");
        let (mut child_rx, mut child_tx) = std::io::pipe().expect("child pipe");
        let child_fd = child_rx.as_raw_fd();

        struct PopupHostView {
            wins: EditorWindows,
            did_open: bool,
        }
        impl View for PopupHostView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                if !self.did_open {
                    self.did_open = true;
                    let req = test_popup_request("Popup");
                    let _ = self
                        .wins
                        .queue_open(req, UserIntent::from_input(1, 1), StaticView);
                }
                block(640.0, 400.0)
            }
        }
        struct StaticView;
        impl View for StaticView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(320.0, 200.0)
            }
        }

        let mut win =
            NativeWindow::open(ParentWindow::Headless, 640, 400, "mux-host").expect("open");
        win.set_window_caps(WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: Backdrop::Opaque,
        });
        win.set_headless_event_fd(Some(primary_rx.as_raw_fd()));

        let mut editor =
            PluginEditor::new_with_windows("MuxHost", (640, 400), (320, 200), move |_ctx, wins| {
                PopupHostView {
                    wins,
                    did_open: false,
                }
            });
        editor.open_embedded_window(Ok(win), empty_test_ctx());

        let mux_fd = editor
            .event_fd()
            .expect("embedded Linux window with event_fd must expose mux fd");
        assert_ne!(
            mux_fd,
            primary_rx.as_raw_fd(),
            "event_fd must expose the stable epoll mux rather than raw primary fd"
        );

        // First pump flushes the View's pending child-open op.
        editor.on_fd();
        let child_id = if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                h.mgr
                    .windows
                    .first()
                    .map(|w| w.id)
                    .expect("popup must be opened")
            })
            .expect("slot live")
        } else {
            panic!("expected embedded editor");
        };

        // Attach the child pipe fd and pump once so EventFdMux registers the child fd.
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                h.mgr
                    .window_mut(child_id)
                    .expect("child window")
                    .set_headless_event_fd(Some(child_fd));
                h.pump(&slot.mailbox);
                let mux = h.fd_mux.as_ref().expect("fd_mux");
                assert_eq!(mux.child_count(), 1, "mux must track open child fd");
                assert!(
                    !mux.is_ready(),
                    "idle mux must not be ready before child event"
                );
            });
        }

        // Write to child pipe (primary stays completely silent) -> host-polled mux fd must wake!
        child_tx.write_all(&[1]).expect("write child pipe");
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                let mux = h.fd_mux.as_ref().expect("fd_mux");
                assert!(
                    mux.is_ready(),
                    "child window fd activity must wake host-polled embedded event_fd"
                );
            });
        }
        let mut drain = [0u8; 4];
        let _ = child_rx.read(&mut drain);
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                let mux = h.fd_mux.as_ref().expect("fd_mux");
                assert!(
                    !mux.is_ready(),
                    "drained child fd must return embedded mux to 0 Hz idle"
                );
                // Close child window and re-pump so mux deregisters the child fd.
                h.mgr.close(child_id);
                h.pump(&slot.mailbox);
                assert_eq!(
                    h.fd_mux.as_ref().expect("fd_mux").child_count(),
                    0,
                    "closed child fd must be deregistered from mux"
                );
            });
        }

        // Closed child fd no longer wakes mux, while primary fd still wakes mux.
        child_tx.write_all(&[1]).expect("write detached child pipe");
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                assert!(
                    !h.fd_mux.as_ref().expect("fd_mux").is_ready(),
                    "closed child fd must not wake mux"
                );
            });
        }
        primary_tx.write_all(&[1]).expect("write primary pipe");
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                assert!(
                    h.fd_mux.as_ref().expect("fd_mux").is_ready(),
                    "primary fd must continue waking mux after child closes"
                );
            });
        }
        let _ = primary_rx.read(&mut drain);
        editor.close();
    }

    #[test]
    fn embedded_child_wake_callback_pumps_popup_when_host_timer_paused() {
        let child_ticks = Arc::new(AtomicUsize::new(0));
        let child_ticks_for_view = Arc::clone(&child_ticks);

        struct ChildView {
            ticks: Arc<AtomicUsize>,
        }
        impl View for ChildView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                self.ticks.fetch_add(1, Ordering::AcqRel);
                block(320.0, 200.0)
            }
        }
        struct HostView {
            wins: EditorWindows,
            child_ticks: Arc<AtomicUsize>,
            did_open: bool,
        }
        impl View for HostView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                if !self.did_open {
                    self.did_open = true;
                    let ticks = Arc::clone(&self.child_ticks);
                    let req = test_popup_request("Popup");
                    let _ = self.wins.queue_open(
                        req,
                        UserIntent::from_input(1, 1),
                        ChildView { ticks },
                    );
                }
                block(640.0, 400.0)
            }
        }

        let mut win =
            NativeWindow::open(ParentWindow::Headless, 640, 400, "wake-host").expect("open");
        win.set_window_caps(WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: Backdrop::Opaque,
        });
        let mut editor = PluginEditor::new_with_windows(
            "WakeHost",
            (640, 400),
            (320, 200),
            move |_ctx, wins| HostView {
                wins,
                child_ticks: Arc::clone(&child_ticks_for_view),
                did_open: false,
            },
        );
        editor.open_embedded_window(Ok(win), empty_test_ctx());
        // One initial host pump opens the popup and attaches its embedded wake callback.
        editor.on_timer();
        let (slot_key, slot_alive, slot_mb) = match &editor.active {
            Some(ActiveEditor::Embedded(slot)) => {
                let child_id = slot
                    .with(|h| h.mgr.windows.first().map(|w| w.id).expect("popup open"))
                    .expect("slot live");
                // Verify re-entrant wake during an active `slot.with` returns Reentrant safely.
                let reentrant = slot.with(|h| {
                    let child = h.mgr.window_mut(child_id).expect("child");
                    assert_eq!(
                        child.headless_embedded_wake_active(),
                        Some(false),
                        "settled popup must leave embedded wake timer disarmed (0 Hz idle)"
                    );
                    child.trigger_headless_embedded_wake()
                });
                assert_eq!(
                    reentrant,
                    Some(Some(morf_os::EmbeddedWakeOutcome::Reentrant)),
                    "re-entrant wake while host slot is pumping must report Reentrant"
                );
                // Now queue a CloseRequested event directly onto the child popup (simulating the
                // user clicking the popup's close button while REAPER has paused `on_timer`).
                slot.with(|h| {
                    h.mgr
                        .window_mut(child_id)
                        .expect("child")
                        .push_event(morf_os::NativeEvent::CloseRequested);
                });
                (slot.key, Arc::clone(&slot.alive), Arc::clone(&slot.mailbox))
            }
            _ => panic!("expected embedded active editor"),
        };

        // Fire the embedded wake callback directly WITHOUT calling `editor.on_timer()`.
        let outcome = pump_embedded_slot_by_key(slot_key, &slot_alive, &slot_mb);
        assert_eq!(
            outcome,
            morf_os::EmbeddedWakeOutcome::Idle,
            "after popup closes cleanly, wake outcome must settle to Idle"
        );
        assert!(
            child_ticks.load(Ordering::Acquire) >= 1,
            "child view must have rendered"
        );
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            let count = slot.with(|h| h.mgr.count()).expect("slot live");
            assert_eq!(
                count, 0,
                "embedded wake callback must process popup CloseRequested even when host on_timer is paused"
            );
        }
        editor.close();
    }

    fn unique_temp_prefs_path(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "moose-morf-size-persist-{tag}-{}-{n}.txt",
            std::process::id()
        ))
    }

    #[test]
    fn persisted_size_round_trips_once_on_close_and_chains_on_close_size() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(800.0, 500.0)
            }
        }

        let path = unique_temp_prefs_path("roundtrip");
        let _ = std::fs::remove_file(&path);
        let bounds = morf::HostBounds::new((640, 400), (800, 500)).with_max((1400, 900));
        let hook_sizes: Arc<Mutex<Vec<(u32, u32)>>> = Arc::new(Mutex::new(Vec::new()));
        let hook_ref = Arc::clone(&hook_sizes);

        let mut editor = PluginEditor::from_bounds("PersistTest", bounds, |_| EmptyView)
            .with_persisted_size_at(&path)
            .on_close_size(move |sz| lock_unpoison(&hook_ref).push(sz));
        assert_eq!(
            editor.size(),
            (800, 500),
            "missing prefs file must keep default HostBounds size"
        );

        let win = NativeWindow::open(ParentWindow::Headless, 800, 500, "persist").expect("open");
        editor.open_embedded_window(Ok(win), empty_test_ctx());
        assert!(editor.set_size(860, 538));
        assert!(editor.set_size(940, 588));
        assert!(editor.set_size(1024, 640));
        editor.on_timer();
        assert!(
            !path.exists(),
            "intermediate rapid resizes while open must NOT write prefs.txt per pixel"
        );

        editor.close();
        assert!(
            path.exists(),
            "closing an open editor must flush pending clamped logical size immediately"
        );
        assert_eq!(
            *lock_unpoison(&hook_sizes),
            vec![(1024, 640)],
            "on_close_size hook must still fire alongside with_persisted_size"
        );

        // Fresh editor instance restores the persisted size automatically before open().
        let reopened = PluginEditor::from_bounds("PersistTest", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        assert_eq!(
            reopened.size(),
            (1024, 640),
            "new editor instance must restore persisted logical size"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn persisted_size_debounces_burst_and_flushes_for_second_instance_while_first_stays_open() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(800.0, 500.0)
            }
        }

        let path = unique_temp_prefs_path("live-commit");
        let _ = std::fs::remove_file(&path);
        let bounds = morf::HostBounds::new((640, 400), (800, 500))
            .with_max((1400, 900))
            .with_aspect_ratio(16, 10);

        let mut editor1 = PluginEditor::from_bounds("PersistLive", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        let win1 =
            NativeWindow::open(ParentWindow::Headless, 800, 500, "persist-1").expect("open 1");
        editor1.open_embedded_window(Ok(win1), empty_test_ctx());

        // Rapid live drag burst must NOT write prefs.txt per pixel.
        for (w, h) in [(820, 512), (880, 550), (960, 600), (1024, 640)] {
            assert!(editor1.set_size(w, h));
        }
        assert!(editor1.is_open(), "Editor 1 must remain open");
        assert!(
            !path.exists(),
            "rapid drag burst must cause 0 disk writes before debounce settles"
        );
        let now = Instant::now();
        let delay = editor1
            .pending_persisted_size_delay_at(now)
            .expect("pending debounce deadline must be scheduled for 0 Hz wake");
        assert!(
            delay <= PERSISTED_SIZE_DEBOUNCE,
            "debounce wake delay must not exceed {PERSISTED_SIZE_DEBOUNCE:?}, got {delay:?}"
        );
        assert!(
            !editor1.flush_persisted_size_if_due_at(now),
            "flush before debounce deadline must be a no-op"
        );
        assert!(!path.exists());

        // Once the quiet period settles while Editor 1 stays open, flush writes once and returns to 0 Hz.
        let due = now + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1);
        assert!(
            editor1.flush_persisted_size_if_due_at(due),
            "due debounce flush must persist latest fitted size"
        );
        assert!(
            editor1.pending_persisted_size_delay_at(due).is_none(),
            "after flush, pending persist delay must return to None (0 Hz idle)"
        );

        // Second instance added while Editor 1 is still open must immediately inherit 1024x640.
        let mut editor2 = PluginEditor::from_bounds("PersistLive", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        assert_eq!(
            editor2.size(),
            (1024, 640),
            "Editor 2 must inherit Editor 1's debounced size before open()"
        );
        let win2 =
            NativeWindow::open(ParentWindow::Headless, 1024, 640, "persist-2").expect("open 2");
        editor2.open_embedded_window(Ok(win2), empty_test_ctx());
        assert_eq!(
            editor2.size(),
            (1024, 640),
            "Editor 2 must open at Editor 1's resized logical dimensions"
        );

        // Editor 2 resizes to 1200x750 and flushes; closing Editor 1 at its already-saved 1024x640
        // must deduplicate via `last_saved` and NOT overwrite Editor 2's newer 1200x750 on disk.
        assert!(editor2.set_size(1200, 750));
        let due2 = Instant::now() + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1);
        assert!(editor2.flush_persisted_size_if_due_at(due2));
        editor1.close();
        let disk = std::fs::read_to_string(&path).expect("read prefs");
        assert!(
            disk.contains("editor_width = 1200") && disk.contains("editor_height = 750"),
            "closing Editor 1 with unchanged last_saved size must not rewrite prefs.txt: {disk:?}"
        );

        // Embedded/threaded publish_size_if_current also debounces, preserves aspect ratio via
        // the shared fit function (1120x705 -> 1120x700), and reads latest committed size on flush.
        editor2.on_timer();
        if let Some(ActiveEditor::Embedded(slot)) = &editor2.active {
            let host_gen = slot.mailbox.editor_host_size_gen.load(Ordering::Acquire);
            assert!(slot.mailbox.publish_size_if_current((1120, 705), host_gen));
        } else {
            panic!("expected Embedded active editor");
        }
        // Not written synchronously yet; disk still has 1200x750.
        let before_due = std::fs::read_to_string(&path).expect("read prefs before due");
        assert!(
            before_due.contains("editor_width = 1200")
                && before_due.contains("editor_height = 750"),
            "publish_size_if_current must debounce rather than fsyncing synchronously: {before_due:?}"
        );
        let due3 = Instant::now() + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1);
        assert!(editor2.flush_persisted_size_if_due_at(due3));
        let editor3 = PluginEditor::from_bounds("PersistLive", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        assert_eq!(
            editor3.size(),
            (1120, 700),
            "published resize must flush aspect-fitted size once debounce settles"
        );

        editor2.close();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn persisted_size_one_axis_resize_writes_atomic_pair_across_instances() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(800.0, 500.0)
            }
        }

        let path = unique_temp_prefs_path("atomic-pair");
        std::fs::write(
            &path,
            "custom_user_pref = 42\neditor_width = 1000\neditor_height = 625\n",
        )
        .expect("seed prefs");
        let bounds = morf::HostBounds::new((640, 400), (800, 500)).with_max((1400, 900));

        let mut inst_a = PluginEditor::from_bounds("PairTest", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        let win_a = NativeWindow::open(ParentWindow::Headless, 1000, 625, "pair-a").expect("a");
        inst_a.open_embedded_window(Ok(win_a), empty_test_ctx());

        let mut inst_b = PluginEditor::from_bounds("PairTest", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        let win_b = NativeWindow::open(ParentWindow::Headless, 1000, 625, "pair-b").expect("b");
        inst_b.open_embedded_window(Ok(win_b), empty_test_ctx());
        assert!(inst_b.set_size(1200, 750));
        let due_b = Instant::now() + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1);
        // On a busy machine the editor's own timer saves first, so check the file, not who wrote it.
        let _ = inst_b.flush_persisted_size_if_due_at(due_b);
        let saved_by_b = std::fs::read_to_string(&path).expect("read prefs");
        assert!(
            saved_by_b.contains("editor_width = 1200")
                && saved_by_b.contains("editor_height = 750"),
            "B's size must be saved before A resizes: {saved_by_b:?}"
        );

        // Instance A resizes ONLY height (width stays 1000, matching its initial load):
        // must write (1000, 700) atomically, NEVER mixed (1200, 700).
        assert!(inst_a.set_size(1000, 700));
        let due_a = Instant::now() + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1);
        let _ = inst_a.flush_persisted_size_if_due_at(due_a);

        let disk = std::fs::read_to_string(&path).expect("read prefs");
        assert!(
            disk.contains("editor_width = 1000")
                && disk.contains("editor_height = 700")
                && disk.contains("custom_user_pref = 42"),
            "one-axis resize must write atomic (1000, 700) pair without mixing B's width: {disk:?}"
        );

        let inst_c = PluginEditor::from_bounds("PairTest", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        assert_eq!(inst_c.size(), (1000, 700));

        inst_a.close();
        inst_b.close();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn persisted_size_initial_host_attach_echo_does_not_clobber_global_default() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(800.0, 500.0)
            }
        }

        let path = unique_temp_prefs_path("attach-echo");
        std::fs::write(&path, "editor_width = 1000\neditor_height = 625\n").expect("seed prefs");
        let bounds = morf::HostBounds::new((640, 400), (800, 500)).with_max((1400, 900));

        let mut editor = PluginEditor::from_bounds("AttachEcho", bounds, |_| EmptyView)
            .with_persisted_size_at(&path)
            .with_initial_size(900, 560);
        let win = NativeWindow::open(ParentWindow::Headless, 900, 560, "echo").expect("open");
        editor.open_embedded_window(Ok(win), empty_test_ctx());

        // Host echoes opening size on initial view attach (e.g. AUv2 gui_set_size): must NOT dirty.
        assert!(editor.set_size(900, 560));
        assert!(
            editor
                .pending_persisted_size_delay_at(Instant::now())
                .is_none(),
            "echoing opening size on attach must not schedule a persistence write"
        );
        editor.close();

        let disk = std::fs::read_to_string(&path).expect("read prefs");
        assert!(
            disk.contains("editor_width = 1000") && disk.contains("editor_height = 625"),
            "initial attach echo with with_initial_size must not clobber global default: {disk:?}"
        );

        // Once the user actually resizes to a new size, persistence commits normally.
        let mut resized = PluginEditor::from_bounds("AttachEcho", bounds, |_| EmptyView)
            .with_persisted_size_at(&path)
            .with_initial_size(900, 560);
        let win2 = NativeWindow::open(ParentWindow::Headless, 900, 560, "echo-2").expect("open 2");
        resized.open_embedded_window(Ok(win2), empty_test_ctx());
        assert!(resized.set_size(1120, 700));
        let due = Instant::now() + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1);
        assert!(resized.flush_persisted_size_if_due_at(due));
        resized.close();

        let disk_after = std::fs::read_to_string(&path).expect("read prefs after user resize");
        assert!(
            disk_after.contains("editor_width = 1120")
                && disk_after.contains("editor_height = 700"),
            "explicit user resize must update persisted default: {disk_after:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn persisted_size_clamps_poisoned_values_preserves_foreign_keys_and_handles_corrupt_files() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(800.0, 500.0)
            }
        }

        let path = unique_temp_prefs_path("poisoned");
        std::fs::write(
            &path,
            "custom_user_pref = 42\neditor_width = 4096\neditor_height = 3551\n",
        )
        .expect("write poisoned prefs");

        let bounds = morf::HostBounds::new((640, 400), (800, 500)).with_max((1280, 800));
        let mut editor = PluginEditor::from_bounds("PoisonTest", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        let restored = editor.size();
        assert!(
            restored.0 >= 640 && restored.0 <= 1280 && restored.1 >= 400 && restored.1 <= 800,
            "poisoned 4096x3551 prefs must be clamped into [min, max], got {restored:?}"
        );

        // Saving on close must preserve unrelated plugin keys in prefs.txt.
        let win = NativeWindow::open(ParentWindow::Headless, restored.0, restored.1, "poison")
            .expect("open");
        editor.open_embedded_window(Ok(win), empty_test_ctx());
        editor.close();
        let saved = std::fs::read_to_string(&path).expect("read saved prefs");
        assert!(
            saved.contains("custom_user_pref = 42"),
            "Prefs merge must preserve plugin-owned keys in prefs.txt: {saved:?}"
        );

        // Corrupt / zero / negative prefs file falls back cleanly to default size.
        std::fs::write(
            &path,
            "editor_width = 0\neditor_height = -120\nnot_even_valid_line\n",
        )
        .expect("write corrupt prefs");
        let corrupt = PluginEditor::from_bounds("PoisonTest", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        assert_eq!(
            corrupt.size(),
            (800, 500),
            "corrupt/zero prefs must fall back to default size"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn persisted_size_respects_explicit_initial_size_precedence_and_skips_unopened_close() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(800.0, 500.0)
            }
        }

        let path = unique_temp_prefs_path("precedence");
        std::fs::write(&path, "editor_width = 1000\neditor_height = 625\n").expect("write prefs");

        let bounds = morf::HostBounds::new((640, 400), (800, 500)).with_max((1400, 900));

        // Explicit non-zero with_initial_size before with_persisted_size wins.
        let before = PluginEditor::from_bounds("Prec", bounds, |_| EmptyView)
            .with_initial_size(900, 560)
            .with_persisted_size_at(&path);
        assert_eq!(before.size(), (900, 560));

        // Explicit non-zero with_initial_size after with_persisted_size also wins.
        let mut after = PluginEditor::from_bounds("Prec", bounds, |_| EmptyView)
            .with_persisted_size_at(&path)
            .with_initial_size(900, 560);
        assert_eq!(after.size(), (900, 560));

        // Zero with_initial_size defers to persisted user preference.
        let zero_init = PluginEditor::from_bounds("Prec", bounds, |_| EmptyView)
            .with_initial_size(0, 0)
            .with_persisted_size_at(&path);
        assert_eq!(zero_init.size(), (1000, 625));

        // Closing an editor that was never opened must NOT overwrite saved prefs with 900x560.
        after.close();
        let disk = std::fs::read_to_string(&path).expect("read prefs");
        assert!(
            disk.contains("editor_width = 1000") && disk.contains("editor_height = 625"),
            "closing an unopened editor must not overwrite persisted prefs: {disk:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pump_embedded_slot_by_key_closes_host_on_reentrant_close_without_leaking() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(640.0, 400.0)
            }
        }

        let win =
            NativeWindow::open(ParentWindow::Headless, 640, 400, "reentrant-close").expect("open");
        let mut editor = PluginEditor::new("ReentrantClose", (640, 400), (320, 200), |_| EmptyView);
        editor.open_embedded_window(Ok(win), empty_test_ctx());

        let (slot_key, slot_alive, slot_mb) = match &editor.active {
            Some(ActiveEditor::Embedded(slot)) => {
                let alive_for_close = Arc::clone(&slot.alive);
                slot.with(|h| {
                    // Simulate an on_native_close callback closing/retiring the slot re-entrantly
                    // while `pump_embedded_slot_by_key` has `host` checked out of `EMBEDDED_TABLE`.
                    h.on_native_close = Some(Arc::new(move || {
                        alive_for_close.store(false, Ordering::Release);
                    }));
                    h.ed.window_mut()
                        .push_event(morf_os::NativeEvent::CloseRequested);
                });
                (slot.key, Arc::clone(&slot.alive), Arc::clone(&slot.mailbox))
            }
            _ => panic!("expected embedded active editor"),
        };

        let outcome = pump_embedded_slot_by_key(slot_key, &slot_alive, &slot_mb);
        assert_eq!(outcome, morf_os::EmbeddedWakeOutcome::Idle);
        let still_in_table = edit_table(|t| t.windows.contains_key(&slot_key)).unwrap_or(false);
        assert!(
            !still_in_table,
            "host retired re-entrantly during pump_embedded_slot_by_key must not be reinserted into EMBEDDED_TABLE"
        );
        editor.close();
    }

    #[test]
    fn plugin_editor_wires_moose_core_editor_lifecycle_hide_resize_show_and_destroy() {
        use moose_core::HostViewEvent;

        struct LifecycleView;
        impl View for LifecycleView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(320.0, 200.0).fill(Color::from_rgba8(20, 24, 28, 255))
            }
        }

        let mut editor =
            PluginEditor::new("LifecycleTest", (320, 200), (160, 100), |_| LifecycleView);
        let init = editor.lifecycle();
        assert!(
            !init.is_created() && !init.is_attached() && !init.is_visible() && !init.is_destroyed()
        );
        assert!(
            !editor.set_visible(true),
            "closed editor rejects set_visible"
        );

        // Open embedded headless editor (same path as macOS/Win32/Wayland embedded hosts).
        let ctx = empty_test_ctx();
        editor.open_embedded_window(
            NativeWindow::open(ParentWindow::Headless, 320, 200, "LifecycleTest"),
            ctx,
        );
        assert!(editor.is_open());
        let open_lc = editor.lifecycle();
        let gen1 = open_lc.generation();
        assert!(
            open_lc.is_created()
                && open_lc.is_attached()
                && open_lc.is_visible()
                && !open_lc.is_destroyed()
                && open_lc.can_resize()
                && open_lc.is_callback_valid(gen1)
        );

        // Hide preserves open state, attachment, generation, and resize eligibility.
        assert!(editor.set_visible(false));
        assert!(editor.is_open(), "hide must not close the editor");
        let hidden_lc = editor.lifecycle();
        assert!(
            hidden_lc.is_created()
                && hidden_lc.is_attached()
                && !hidden_lc.is_visible()
                && !hidden_lc.is_destroyed()
                && hidden_lc.can_resize()
                && hidden_lc.is_callback_valid(gen1)
        );

        // Resize while hidden succeeds and persists across show.
        assert!(editor.set_size(480, 300));
        assert_eq!(editor.size(), (480, 300));
        assert!(editor.on_host_view_event(HostViewEvent::Visibility(true)));
        assert!(editor.lifecycle().is_visible());
        assert_eq!(editor.size(), (480, 300));

        // Host view events: Focus, ScaleFactor, Wheel (unhandled), ParentAttached.
        assert!(editor.on_host_view_event(HostViewEvent::Focus(false)));
        assert!(editor.on_host_view_event(HostViewEvent::ScaleFactor(1.5)));
        assert!(!editor.on_host_view_event(HostViewEvent::ScaleFactor(0.0)));
        assert!(!editor.on_host_view_event(HostViewEvent::Wheel(1.0)));
        assert!(editor.on_host_view_event(HostViewEvent::ParentAttached(false)));
        assert!(!editor.lifecycle().is_attached() && !editor.lifecycle().is_visible());
        assert!(!editor.lifecycle().is_callback_valid(gen1));
        assert!(editor.on_host_view_event(HostViewEvent::ParentAttached(true)));
        assert!(editor.lifecycle().is_attached());

        // Close marks destroyed and invalidates callback generation idempotently.
        let gen_before_close = editor.lifecycle().generation();
        editor.close();
        assert!(!editor.is_open());
        let closed_lc = editor.lifecycle();
        assert!(
            !closed_lc.is_created()
                && !closed_lc.is_attached()
                && !closed_lc.is_visible()
                && closed_lc.is_destroyed()
                && !closed_lc.is_callback_valid(gen_before_close)
        );
        // Second close is an idempotent no-op.
        let gen_after_close = closed_lc.generation();
        editor.close();
        assert_eq!(editor.lifecycle().generation(), gen_after_close);
    }

    #[test]
    fn shutdown_does_not_clobber_host_resize_arriving_before_close() {
        let mb = EditorMailbox::new((800, 600));
        // Editor observes initial generation 0 with logical size 800x600.
        let (pending, observed_gen) = mb.take_pending_size();
        assert_eq!((pending.logical, observed_gen), (None, 0));

        // Host sends set_size(1280, 720) right before/during editor close.
        mb.set_host_size((1280, 720), None);
        assert_eq!(mb.live_size(), Some((1280, 720)));

        // Stale editor shutdown tries to publish 800x600 with old observed_gen 0 -> must NOT overwrite.
        assert!(!mb.publish_size_if_current((800, 600), observed_gen));
        assert_eq!(
            mb.live_size(),
            Some((1280, 720)),
            "stale shutdown publish must preserve host's newer size"
        );

        // Once the editor observes the new host generation, its own resize publishes cleanly.
        let (pending2, gen2) = mb.take_pending_size();
        assert_eq!(pending2.logical, Some((1280, 720)));
        assert_eq!(gen2, 1);
        assert!(mb.publish_size_if_current((1024, 640), gen2));
        assert_eq!(mb.live_size(), Some((1024, 640)));
    }

    #[test]
    fn dyn_view_forwards_on_close_requested_veto() {
        struct VetoView {
            allow_close: bool,
            calls: usize,
        }
        impl View for VetoView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                morf::El::empty()
            }
            fn on_close_requested(&mut self) -> bool {
                self.calls += 1;
                self.allow_close
            }
        }
        let mut wrapped = DynView {
            inner: Box::new(VetoView {
                allow_close: false,
                calls: 0,
            }),
            host_resize: None,
            fallback_bounds: None,
            suppress_host_bounds: false,
            updates: None,
        };
        assert!(
            !wrapped.on_close_requested(),
            "DynView must forward false close veto from inner View"
        );
        let mut allowing = DynView {
            inner: Box::new(VetoView {
                allow_close: true,
                calls: 0,
            }),
            host_resize: None,
            fallback_bounds: None,
            suppress_host_bounds: false,
            updates: None,
        };
        assert!(
            allowing.on_close_requested(),
            "DynView must forward true close approval from inner View"
        );
    }

    #[test]
    fn params_exposes_info_hints_bipolar_and_format_at() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum TestParam {
            Gain = 0,
            Mix = 1,
            Pan = 2,
        }
        impl From<TestParam> for u32 {
            fn from(p: TestParam) -> u32 {
                p as u32
            }
        }
        impl ParamIndex for TestParam {
            const COUNT: usize = 3;
            fn index(self) -> usize {
                self as usize
            }
        }

        struct MockStore {
            vals: [AtomicU64; 3],
        }
        impl moose_params::__private::Sealed for MockStore {}
        impl MooseParams for MockStore {
            fn param_infos(&self) -> Vec<ParamInfo> {
                vec![
                    ParamInfo {
                        id: 0,
                        name: "Gain",
                        short_name: "Gain",
                        group: "",
                        range: ParamRange::Linear {
                            min: -24.0,
                            max: 24.0,
                        },
                        default_plain: 0.0,
                        flags: ParamFlags::empty(),
                        unit: ParamUnit::Db,
                        kind: ParamValueKind::Float,
                        midi_map: None,
                        midi_channel: None,
                    },
                    ParamInfo {
                        id: 1,
                        name: "Mix",
                        short_name: "Mix",
                        group: "",
                        range: ParamRange::Linear {
                            min: 0.0,
                            max: 100.0,
                        },
                        default_plain: 50.0,
                        flags: ParamFlags::empty(),
                        unit: ParamUnit::Percent,
                        kind: ParamValueKind::Float,
                        midi_map: None,
                        midi_channel: None,
                    },
                    ParamInfo {
                        id: 2,
                        name: "Pan",
                        short_name: "Pan",
                        group: "",
                        range: ParamRange::Linear {
                            min: -1.0,
                            max: 1.0,
                        },
                        default_plain: 0.0,
                        flags: ParamFlags::empty(),
                        unit: ParamUnit::Pan,
                        kind: ParamValueKind::Float,
                        midi_map: None,
                        midi_channel: None,
                    },
                ]
            }
            fn param_hints(&self, id: u32) -> ParamHints {
                match id {
                    0 => ParamHints {
                        description: "Output trim in dB",
                        detents: &[0.0, -6.0],
                        snap: ParamSnap::Db,
                    },
                    2 => ParamHints {
                        description: "Stereo balance",
                        detents: &[],
                        snap: ParamSnap::Pan,
                    },
                    _ => ParamHints::DEFAULT,
                }
            }
            fn param_string_ids(&self) -> Vec<(u32, String)> {
                vec![(0, "gain".into()), (1, "mix".into()), (2, "pan".into())]
            }
            fn count(&self) -> usize {
                3
            }
            fn get_normalized(&self, id: u32) -> Option<f64> {
                self.vals
                    .get(id as usize)
                    .map(|v| f64::from_bits(v.load(Ordering::Acquire)))
            }
            fn set_normalized(&self, id: u32, value: f64) {
                if let Some(slot) = self.vals.get(id as usize) {
                    slot.store(value.clamp(0.0, 1.0).to_bits(), Ordering::Release);
                }
            }
            fn get_plain(&self, id: u32) -> Option<f64> {
                let info = self.param_infos().into_iter().find(|i| i.id == id)?;
                Some(info.range.denormalize(self.get_normalized(id)?))
            }
            fn set_plain(&self, id: u32, value: f64) {
                if let Some(info) = self.param_infos().into_iter().find(|i| i.id == id) {
                    self.set_normalized(id, info.range.normalize(value));
                }
            }
            fn format_value(&self, id: u32, value: f64) -> Option<String> {
                match id {
                    0 => Some(format!("{value:+.1} dB")),
                    1 => Some(format!("{value:.0}%")),
                    2 => Some(format!("{value:+.2}")),
                    _ => None,
                }
            }
            fn parse_value(&self, _id: u32, _text: &str) -> Option<f64> {
                None
            }
            fn snap_smoothers(&self) {}
            fn set_sample_rate(&self, _sample_rate: f64) {}
            fn collect_values(&self) -> (Vec<u32>, Vec<f64>) {
                (Vec::new(), Vec::new())
            }
            fn restore_values(&self, _entries: &[(u32, f64)]) {}
        }

        let store: Arc<dyn MooseParams> = Arc::new(MockStore {
            vals: [
                AtomicU64::new(0.5_f64.to_bits()),
                AtomicU64::new(0.5_f64.to_bits()),
                AtomicU64::new(0.5_f64.to_bits()),
            ],
        });
        let params = Params::new(store, TypedBridge::new(0), None);

        assert_eq!(params.info(TestParam::Gain).map(|i| i.name), Some("Gain"));
        assert_eq!(
            params.info(TestParam::Gain).map(|i| i.unit),
            Some(ParamUnit::Db)
        );
        assert_eq!(
            params.hints(TestParam::Gain),
            ParamHints {
                description: "Output trim in dB",
                detents: &[0.0, -6.0],
                snap: ParamSnap::Db,
            }
        );
        assert_eq!(params.hints(TestParam::Mix), ParamHints::DEFAULT);

        assert!(params.bipolar(TestParam::Gain));
        assert!(params.bipolar(TestParam::Pan));
        assert!(!params.bipolar(TestParam::Mix));

        // format_at formats arbitrary normalized values without mutating stored values.
        assert_eq!(params.format_at(TestParam::Gain, 0.0), "-24.0 dB");
        assert_eq!(params.format_at(TestParam::Gain, 0.5), "+0.0 dB");
        assert_eq!(params.format_at(TestParam::Gain, 1.0), "+24.0 dB");
        assert_eq!(params.format_at(TestParam::Gain, f64::NAN), "-24.0 dB");
        assert_eq!(params.format_at(TestParam::Gain, 2.5), "+24.0 dB");
        assert_eq!(params.format_at(TestParam::Mix, 0.25), "25%");
        assert!((params.norm(TestParam::Gain) - 0.5).abs() < 1e-12);

        // Cached widest_text & cached_detents reuse the exact cached backing slices.
        assert_eq!(params.widest_text(TestParam::Gain), "-24.0 dB");
        assert_eq!(params.widest_text(TestParam::Mix), "100%");
        let calls = std::cell::Cell::new(0usize);
        let d1 = params.cached_detents(TestParam::Gain, || {
            calls.set(calls.get() + 1);
            vec![0.5]
        });
        let d2 = params.cached_detents(TestParam::Gain, || {
            calls.set(calls.get() + 1);
            vec![0.9]
        });
        assert_eq!(d1, &[0.5]);
        assert_eq!(d2, &[0.5]);
        assert_eq!(calls.get(), 1, "cached_detents must compute once per param");
    }

    #[test]
    fn mailbox_coalesces_simultaneous_size_and_scale_into_single_resize() {
        type LastRescaleEvent = Arc<Mutex<Option<(f64, (u32, u32))>>>;
        let rescale_calls = Arc::new(AtomicUsize::new(0));
        let last_event: LastRescaleEvent = Arc::new(Mutex::new(None));
        struct RescaleSpy {
            calls: Arc<AtomicUsize>,
            last: LastRescaleEvent,
        }
        impl View for RescaleSpy {
            fn build(&mut self, ui: &mut Ui) -> El {
                let (w, h) = ui.viewport().host_logical;
                block(w, h)
            }
            fn rescaled(&mut self, scale: f64, logical: (u32, u32)) {
                self.calls.fetch_add(1, Ordering::AcqRel);
                *self.last.lock().unwrap() = Some((scale, logical));
            }
        }
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            200,
            1.0,
            "CoalesceHostGeom",
            RescaleSpy {
                calls: Arc::clone(&rescale_calls),
                last: Arc::clone(&last_event),
            },
        )
        .expect("open");
        let mut mgr = PluginWindowManager::new(WindowCaps::default());
        let mb = EditorMailbox::new((320, 200));

        // Queue BOTH a new logical size and a new host scale before apply_to runs.
        mb.set_host_size((640, 420), None);
        mb.set_host_scale(1.5);
        rescale_calls.store(0, Ordering::Release);

        mb.apply_to(&mut ed, &mut mgr);
        assert_eq!(
            rescale_calls.load(Ordering::Acquire),
            1,
            "simultaneous pending size + scale must coalesce into ONE ed.resize call"
        );
        assert_eq!(*last_event.lock().unwrap(), Some((1.5, (640, 420))));
        assert_eq!(ed.logical_size(), (640, 420));
        assert!((ed.scale() - 1.5).abs() < 1e-9);
        ed.close();
    }

    #[test]
    fn embedded_deferred_resize_arms_wake_without_children_or_host_timer() {
        struct FillView;
        impl View for FillView {
            fn build(&mut self, ui: &mut Ui) -> El {
                let (w, h) = ui.viewport().host_logical;
                block(w, h).fill(Color::from_rgb8(30, 34, 42))
            }
        }
        let mut win = NativeWindow::open(ParentWindow::Headless, 400, 300, "embedded-resize-wake")
            .expect("open");
        #[cfg(target_os = "linux")]
        let (_primary_rx, _primary_tx) = {
            use std::os::fd::AsRawFd as _;
            let (rx, tx) = std::io::pipe().expect("primary pipe");
            win.set_headless_event_fd(Some(rx.as_raw_fd()));
            (rx, tx)
        };
        let mut editor = PluginEditor::new("EmbeddedResizeWake", (400, 300), (200, 150), |_ctx| {
            FillView
        });
        editor.open_embedded_window(Ok(win), empty_test_ctx());

        // First host resize draws immediately; a second host resize inside the same refresh
        // hits ResizePace::too_soon and leaves resize_owed() == true with ZERO child windows.
        assert!(editor.set_size(420, 310));
        // Anchor `h.last` right before the rapid second resize so parallel CPU contention during
        // the first frame render cannot push wall-clock `dt` past one 16.7ms refresh interval.
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| h.last = Instant::now());
        }
        assert!(editor.set_size(520, 360));

        let (slot_key, slot_alive, slot_mb) =
            match &editor.active {
                Some(ActiveEditor::Embedded(slot)) => {
                    slot.with(|h| {
                    assert_eq!(h.mgr.count(), 0, "test requires zero child windows");
                    assert!(h.ed.resize_owed(), "second rapid resize must be paced");
                    assert_eq!(
                        h.ed.window().headless_embedded_wake_active(),
                        Some(true),
                        "main embedded wake must stay armed when resize_owed() even with 0 children"
                    );
                    #[cfg(target_os = "linux")]
                    assert!(
                        h.fd_mux.as_ref().is_some_and(morf_os::EventFdMux::is_timer_armed),
                        "Linux EventFdMux wake timer must be armed while resize_owed()"
                    );
                    // Simulate one refresh elapsing without any host on_timer() call.
                    h.last -= Duration::from_millis(25);
                })
                .expect("slot live");
                    (slot.key, Arc::clone(&slot.alive), Arc::clone(&slot.mailbox))
                }
                _ => panic!("expected embedded active editor"),
            };

        // Fire ONLY the embedded wake callback (no host on_timer!).
        let outcome = pump_embedded_slot_by_key(slot_key, &slot_alive, &slot_mb);
        assert_eq!(
            outcome,
            morf_os::EmbeddedWakeOutcome::Idle,
            "deferred resize must complete and settle back to 0 Hz Idle"
        );
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            slot.with(|h| {
                assert!(!h.ed.resize_owed());
                assert_eq!(h.ed.logical_size(), (520, 360));
                assert_eq!((h.ed.pixmap().width(), h.ed.pixmap().height()), (520, 360));
                assert_eq!(
                    h.ed.window().headless_embedded_wake_active(),
                    Some(false),
                    "settled editor must disarm embedded wake to 0 Hz idle"
                );
                #[cfg(target_os = "linux")]
                assert!(
                    !h.fd_mux
                        .as_ref()
                        .is_some_and(morf_os::EventFdMux::is_timer_armed),
                    "Linux EventFdMux wake timer must disarm once idle"
                );
            });
        }
        editor.close();
    }

    #[test]
    fn threaded_on_host_key_routes_claimed_and_unclaimed_keys_and_never_hangs_when_stopped() {
        struct ThreadedHostKeyView {
            focus_text: Arc<AtomicBool>,
            dirty: Arc<AtomicBool>,
            text_focused: Arc<AtomicBool>,
            value: Arc<Mutex<String>>,
            text: String,
        }

        impl View for ThreadedHostKeyView {
            fn changed(&mut self) -> bool {
                self.dirty.swap(false, Ordering::AcqRel)
            }

            fn build(&mut self, ui: &mut Ui) -> El {
                if self.focus_text.load(Ordering::Acquire) {
                    ui.focus("threaded_note");
                } else {
                    ui.blur();
                }
                let mut value = self.text.clone();
                let el =
                    crate::testing::probe::text(ui, "threaded_note", &mut value, (240.0, 32.0));
                self.text_focused
                    .store(ui.focused("threaded_note"), Ordering::Release);
                if value != self.text {
                    self.text = value.clone();
                    *lock_unpoison(&self.value) = value;
                }
                el
            }
        }

        let focus_text = Arc::new(AtomicBool::new(false));
        let dirty = Arc::new(AtomicBool::new(false));
        let text_focused = Arc::new(AtomicBool::new(false));
        let value = Arc::new(Mutex::new(String::new()));
        let focus_view = Arc::clone(&focus_text);
        let dirty_view = Arc::clone(&dirty);
        let text_focused_view = Arc::clone(&text_focused);
        let value_view = Arc::clone(&value);

        let mut editor = PluginEditor::new("ThreadedHostKey", (320, 120), (160, 80), move |_| {
            ThreadedHostKeyView {
                focus_text: Arc::clone(&focus_view),
                dirty: Arc::clone(&dirty_view),
                text_focused: Arc::clone(&text_focused_view),
                value: Arc::clone(&value_view),
                text: String::new(),
            }
        });
        editor.open_headless(empty_test_ctx());
        assert!(
            matches!(editor.active, Some(ActiveEditor::Threaded { .. })),
            "open_headless must run as ActiveEditor::Threaded"
        );

        // 1. Unfocused Space must NOT be claimed (passes through to DAW transport).
        let space = moose_core::HostKeyEvent {
            character: Some(' '),
            virtual_key: Some(moose_core::HostVirtualKey::Space),
            modifiers: moose_core::HostKeyModifiers::default(),
            pressed: true,
        };
        assert!(
            !editor.on_host_key(space),
            "unfocused Space must return false on ActiveEditor::Threaded"
        );

        // 2. Focus the text field via view dirty-change + wake and wait until focused.
        focus_text.store(true, Ordering::Release);
        dirty.store(true, Ordering::Release);
        if let Some(ActiveEditor::Threaded { wake, .. }) = &editor.active {
            wake.wake();
        }
        let focus_deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < focus_deadline && !text_focused.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            text_focused.load(Ordering::Acquire),
            "threaded view text field must report focused before host-key test"
        );

        // Focused text field claims Ctrl/Cmd+V (`0x16` + `kCommandKey`) and printable input.
        let kcommand = moose_core::HostKeyModifiers {
            command: true,
            ..moose_core::HostKeyModifiers::default()
        };
        assert!(
            editor.on_host_key(moose_core::HostKeyEvent {
                character: Some('\u{0016}'),
                virtual_key: None,
                modifiers: kcommand,
                pressed: true,
            }),
            "focused text field on ActiveEditor::Threaded must claim VST3 kCommandKey + 0x16"
        );
        assert!(
            editor.on_host_key(moose_core::HostKeyEvent {
                character: Some('X'),
                virtual_key: None,
                modifiers: moose_core::HostKeyModifiers::default(),
                pressed: true,
            }),
            "focused text field on ActiveEditor::Threaded must claim printable character"
        );

        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && lock_unpoison(&value).as_str() != "X" {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            lock_unpoison(&value).as_str(),
            "X",
            "claimed host key must reach the threaded view state"
        );

        // 3. Stopped / closed threaded editor returns false immediately without hanging.
        if let Some(ActiveEditor::Threaded { mailbox, .. }) = &editor.active {
            mailbox.stop.store(true, Ordering::Release);
            mailbox.cancel_pending_host_keys();
        }
        let t0 = Instant::now();
        assert!(
            !editor.on_host_key(moose_core::HostKeyEvent {
                character: Some('\u{0016}'),
                virtual_key: None,
                modifiers: kcommand,
                pressed: true,
            }),
            "stopped threaded editor must return false immediately"
        );
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "stopped threaded editor must not wait for timeout (elapsed {:?})",
            t0.elapsed()
        );

        editor.close();
        assert!(
            !editor.on_host_key(space),
            "closed editor must return false immediately"
        );

        // 4. Timeout removes & cancels queued host key so a timed-out Space cannot fire later,
        //    and dropping a drained batch immediately notifies all remaining waiters on unwind.
        let idle_mb = EditorMailbox::new((320, 120));
        let headless =
            NativeWindow::open(ParentWindow::Headless, 320, 120, "Idle").expect("headless");
        let wake = headless.wake_handle();
        assert!(
            !idle_mb.send_host_key(space, &wake),
            "undrained mailbox must time out cleanly with false"
        );
        assert!(
            lock_unpoison(&idle_mb.host_keys).is_empty(),
            "timed-out PendingHostKey must be removed from host_keys"
        );

        let r1 = Arc::new((Mutex::new(None), Condvar::new()));
        let r2 = Arc::new((Mutex::new(None), Condvar::new()));
        let batch = vec![
            PendingHostKey {
                event: space,
                reply: HostKeyReplyGuard::new(Arc::clone(&r1)),
                state: Arc::new(AtomicU8::new(HOST_KEY_PENDING)),
            },
            PendingHostKey {
                event: space,
                reply: HostKeyReplyGuard::new(Arc::clone(&r2)),
                state: Arc::new(AtomicU8::new(HOST_KEY_PENDING)),
            },
        ];
        drop(batch);
        assert_eq!(*lock_unpoison(&r1.0), Some(false));
        assert_eq!(*lock_unpoison(&r2.0), Some(false));
    }

    #[test]
    fn popup_window_autonomous_wake_delay_propagates_to_family() {
        struct StaticPopupView;
        impl View for StaticPopupView {
            fn build(&mut self, _ui: &mut morf::Ui) -> morf::El {
                morf::El::empty()
            }
        }
        let owner = NativeWindow::open(ParentWindow::Headless, 200, 120, "Main").expect("main");
        let caps = owner.window_caps();
        let win_handle = EditorWindows::new(caps);
        let mut mgr = PluginWindowManager::new(caps);
        let mailbox = EditorMailbox::new((200, 120));
        let mut ed =
            MorfEditor::from_window(owner, 200, 120, 1.0, Backdrop::Opaque, StaticPopupView)
                .expect("editor");

        let req = WindowRequest {
            title: "Popup".to_owned(),
            size: (200, 120),
            min_size: (100, 80),
            resizable: false,
            backdrop: Backdrop::Opaque,
            placement: Placement::Centered,
            focus: false,
        };
        let reply = win_handle.queue_open(req, UserIntent::from_input(0, 0), StaticPopupView);
        assert!(ed.tick(1.0 / 60.0).expect("main init"));
        let _ = step_windows(&mut ed, &mut mgr, &win_handle, &mailbox, 1.0 / 60.0, None);
        let opened = reply.borrow().expect("open reply").expect("popup opened");
        // Settle both main and popup to 0 Hz idle.
        assert!(!ed.tick(1.0 / 60.0).expect("main idle"));
        assert!(!step_windows(
            &mut ed,
            &mut mgr,
            &win_handle,
            &mailbox,
            1.0 / 60.0,
            None
        ));

        let now = Instant::now();
        let refresh = Duration::from_millis(16);
        assert_eq!(ed.autonomous_wake_delay(now, refresh), None);
        assert_eq!(mgr.earliest_autonomous_wake_delay(now, refresh), None);

        // Arm an occluded retry backoff on the static popup child: family wake MUST pick it up.
        let child = mgr.find_mut(opened.id).expect("popup present");
        child
            .editor
            .set_test_unseen_retry_for_wake(Some(now + Duration::from_millis(80)));
        assert_eq!(
            mgr.earliest_autonomous_wake_delay(now, refresh),
            Some(Duration::from_millis(80)),
            "M07: static popup unseen_retry deadline must propagate to window family wake delay"
        );
        mgr.close(opened.id);
        ed.close();
    }

    #[test]
    fn plugin_editor_and_popup_views_observe_bound_diag_session_and_rebind_updates_popups() {
        let _diag_lock = lock_unpoison(&crate::editor::DIAG_SESSION_TEST_LOCK);
        use crate::popup_window::{PopupWindowHost, PopupWindowSpec};
        use moose_core::diagnostics::{
            SessionGuard, SessionInfo, current_session, with_active_session,
        };
        use std::sync::atomic::AtomicU64;

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-plugin-popup-diag-{}-{}",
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

        let id_a = "com.matari.test.plugin_popup_diag.a";
        let id_b = "com.matari.test.plugin_popup_diag.b";
        let id_c = "com.matari.test.plugin_popup_diag.c";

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

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum DialogKey {
            Settings,
            Diagnostics,
        }

        struct ChildSpyView {
            builds: Arc<Mutex<Vec<Option<String>>>>,
            dirty: Arc<AtomicBool>,
        }

        impl View for ChildSpyView {
            fn changed(&mut self) -> bool {
                self.dirty.swap(false, Ordering::AcqRel)
            }

            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                lock_unpoison(&self.builds).push(current_session().map(|s| s.plugin_identity().0));
                morf::El::empty()
            }
        }

        struct MainSpyView {
            wins: EditorWindows,
            popups: PopupWindowHost<DialogKey>,
            open_second: Arc<AtomicBool>,
            main_dirty: Arc<AtomicBool>,
            child_dirty: Arc<AtomicBool>,
            main_builds: Arc<Mutex<Vec<Option<String>>>>,
            popup_builds: Arc<Mutex<Vec<Option<String>>>>,
            popup2_builds: Arc<Mutex<Vec<Option<String>>>>,
        }

        impl View for MainSpyView {
            fn changed(&mut self) -> bool {
                self.popups.poll(&self.wins) || self.main_dirty.swap(false, Ordering::AcqRel)
            }

            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                lock_unpoison(&self.main_builds)
                    .push(current_session().map(|s| s.plugin_identity().0));
                let mut desired = vec![(
                    DialogKey::Settings,
                    PopupWindowSpec::new("Settings", (240, 160)),
                )];
                if self.open_second.load(Ordering::Acquire) {
                    desired.push((
                        DialogKey::Diagnostics,
                        PopupWindowSpec::new("Diagnostics", (240, 160)),
                    ));
                }
                let popup_builds = Arc::clone(&self.popup_builds);
                let popup2_builds = Arc::clone(&self.popup2_builds);
                let child_dirty = Arc::clone(&self.child_dirty);
                let _ = self.popups.sync(&self.wins, &desired, |key| match key {
                    DialogKey::Settings => Box::new(ChildSpyView {
                        builds: Arc::clone(&popup_builds),
                        dirty: Arc::clone(&child_dirty),
                    }),
                    DialogKey::Diagnostics => Box::new(ChildSpyView {
                        builds: Arc::clone(&popup2_builds),
                        dirty: Arc::new(AtomicBool::new(true)),
                    }),
                });
                morf::El::empty()
            }
        }

        let open_second = Arc::new(AtomicBool::new(false));
        let main_dirty = Arc::new(AtomicBool::new(true));
        let child_dirty = Arc::new(AtomicBool::new(true));
        let main_builds = Arc::new(Mutex::new(Vec::new()));
        let popup_builds = Arc::new(Mutex::new(Vec::new()));
        let popup2_builds = Arc::new(Mutex::new(Vec::new()));

        let mut editor =
            PluginEditor::new_with_windows("DiagPopupPlugin", (320, 200), (160, 120), {
                let open_second = Arc::clone(&open_second);
                let main_dirty = Arc::clone(&main_dirty);
                let child_dirty = Arc::clone(&child_dirty);
                let main_builds = Arc::clone(&main_builds);
                let popup_builds = Arc::clone(&popup_builds);
                let popup2_builds = Arc::clone(&popup2_builds);
                move |_ctx, wins| MainSpyView {
                    wins,
                    popups: PopupWindowHost::new(true),
                    open_second: Arc::clone(&open_second),
                    main_dirty: Arc::clone(&main_dirty),
                    child_dirty: Arc::clone(&child_dirty),
                    main_builds: Arc::clone(&main_builds),
                    popup_builds: Arc::clone(&popup_builds),
                    popup2_builds: Arc::clone(&popup2_builds),
                }
            });
        // Bind editor explicitly to session A while session B is process-active.
        editor.bind_diagnostics_session(session_a);

        let mut win =
            NativeWindow::open(ParentWindow::Headless, 320, 200, "DiagPopupMain").expect("win");
        win.set_window_caps(WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: Backdrop::Opaque,
        });
        editor.open_embedded_window(Ok(win), empty_test_ctx());

        let (slot_key, slot_alive, slot_mb) = match &editor.active {
            Some(ActiveEditor::Embedded(slot)) => {
                (slot.key, Arc::clone(&slot.alive), Arc::clone(&slot.mailbox))
            }
            _ => panic!("expected embedded active editor"),
        };

        // Pump under outer TLS session B: both main editor and child popup must observe session A,
        // and session B must be restored immediately after pump returns.
        with_active_session(&session_b, || {
            let _ = pump_embedded_slot_by_key(slot_key, &slot_alive, &slot_mb);
            assert_eq!(
                current_session().map(|s| s.plugin_identity().0),
                Some(id_b.to_owned()),
                "pump must restore outer TLS session B on return"
            );
        });
        assert_eq!(
            lock_unpoison(&main_builds)
                .last()
                .and_then(Option::as_deref),
            Some(id_a),
            "main PluginEditor View::build must observe session A"
        );
        assert_eq!(
            lock_unpoison(&popup_builds)
                .last()
                .and_then(Option::as_deref),
            Some(id_a),
            "child popup View::build must observe session A"
        );

        // Rebind to session C AFTER EditorWindows and the first popup are already open.
        editor.bind_diagnostics_session(session_c);
        main_dirty.store(true, Ordering::Release);
        child_dirty.store(true, Ordering::Release);
        open_second.store(true, Ordering::Release);

        // Pump again with session B still process-active and bound on TLS.
        with_active_session(&session_b, || {
            let _ = pump_embedded_slot_by_key(slot_key, &slot_alive, &slot_mb);
            let _ = pump_embedded_slot_by_key(slot_key, &slot_alive, &slot_mb);
            assert_eq!(
                current_session().map(|s| s.plugin_identity().0),
                Some(id_b.to_owned())
            );
        });

        assert_eq!(
            lock_unpoison(&main_builds)
                .last()
                .and_then(Option::as_deref),
            Some(id_c),
            "main view must observe rebound session C"
        );
        assert_eq!(
            lock_unpoison(&popup_builds)
                .last()
                .and_then(Option::as_deref),
            Some(id_c),
            "already-open popup must observe rebound session C"
        );
        assert_eq!(
            lock_unpoison(&popup2_builds)
                .last()
                .and_then(Option::as_deref),
            Some(id_c),
            "newly opened popup after late rebind must observe session C"
        );

        editor.close();
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned())
        );
    }

    #[test]
    fn detached_dock_editor_captures_tls_diag_session_and_isolates_instances() {
        let _diag_lock = lock_unpoison(&crate::editor::DIAG_SESSION_TEST_LOCK);
        use crate::dock::{DockConfig, DockSlot, EditorDock, EditorMode};
        use moose_core::diagnostics::{
            SessionGuard, SessionInfo, current_session, with_active_session,
        };
        use std::sync::atomic::AtomicU64;

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-dock-diag-iso-{}-{}",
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

        let id_a = "com.matari.test.dock_diag_iso.a";
        let id_b = "com.matari.test.dock_diag_iso.b";

        let guard_a = SessionGuard::begin_in(&dir, sample_info(id_a));
        let session_a = guard_a.handle();
        // Create session B last so PROCESS_ACTIVE_SESSION points at B.
        let _guard_b = SessionGuard::begin_in(&dir, sample_info(id_b));
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned())
        );

        type ModeSessionLog = Arc<Mutex<Vec<(EditorMode, Option<String>)>>>;

        struct DockSessionSpyView {
            mode_at_ctor: EditorMode,
            builds: ModeSessionLog,
        }
        impl View for DockSessionSpyView {
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                lock_unpoison(&self.builds).push((
                    self.mode_at_ctor,
                    current_session().map(|s| s.plugin_identity().0),
                ));
                block(320.0, 180.0).fill(Color::from_rgba8(30, 120, 200, 255))
            }
        }

        let slot = DockSlot::new();
        let seen_dock = Arc::new(Mutex::new(None::<EditorDock>));
        let ctor_sessions = Arc::new(Mutex::new(Vec::<(EditorMode, Option<String>)>::new()));
        let build_sessions = Arc::new(Mutex::new(Vec::<(EditorMode, Option<String>)>::new()));

        // Construct instance A's editor while session B is process-active, WITHOUT calling
        // `bind_diagnostics_session` manually (mirrors real DAW plugin construction).
        let mut editor_a = PluginEditor::from_bounds_with_windows(
            "DockDiagIsoA",
            morf::HostBounds::new((800, 500), (480, 300)),
            {
                let seen_dock = Arc::clone(&seen_dock);
                let ctor_sessions = Arc::clone(&ctor_sessions);
                let build_sessions = Arc::clone(&build_sessions);
                move |_ctx, wins| {
                    let mode = wins.dock().map_or(EditorMode::Embedded, EditorDock::mode);
                    *lock_unpoison(&seen_dock) = wins.dock().cloned();
                    lock_unpoison(&ctor_sessions)
                        .push((mode, current_session().map(|s| s.plugin_identity().0)));
                    DockSessionSpyView {
                        mode_at_ctor: mode,
                        builds: Arc::clone(&build_sessions),
                    }
                }
            },
        )
        .with_docking(
            DockConfig::new(&slot)
                .with_headless(Some((0, 0, 1920, 1080)))
                .with_initial_thickness_pt(220),
        );

        let (_, ctx) = recording_context();
        let win =
            NativeWindow::open(ParentWindow::Headless, 800, 500, "DockDiagIsoA").expect("win");
        // Host format wrapper binds session A in TLS only for the duration of `open`.
        with_active_session(&session_a, || {
            editor_a.open_embedded_window(Ok(win), ctx.clone());
        });
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned()),
            "session B must remain process-active after open() returns"
        );

        let dock_ctrl = lock_unpoison(&seen_dock)
            .clone()
            .expect("EditorWindows::dock() must be Some");

        // Detach A to a docked top strip while session B is process-active and TLS is unset.
        dock_ctrl.set_mode(EditorMode::Docked(morf_os::DockEdge::Top));
        assert!(slot.wait_idle(Duration::from_secs(10)));
        assert!(slot.is_detached_open());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if lock_unpoison(&build_sessions)
                .iter()
                .any(|(m, _)| *m == EditorMode::Docked(morf_os::DockEdge::Top))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // Also switch to Floating while session B is still process-active.
        dock_ctrl.set_mode(EditorMode::Floating);
        assert!(slot.wait_idle(Duration::from_secs(10)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if lock_unpoison(&build_sessions)
                .iter()
                .any(|(m, _)| *m == EditorMode::Floating)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let ctors = lock_unpoison(&ctor_sessions).clone();
        let builds = lock_unpoison(&build_sessions).clone();
        for &(mode, ref seen) in ctors.iter().chain(builds.iter()) {
            assert_eq!(
                seen.as_deref(),
                Some(id_a),
                "instance A in mode {mode:?} must observe session A, never process-active session B"
            );
        }
        assert!(
            builds
                .iter()
                .any(|(m, _)| *m == EditorMode::Docked(morf_os::DockEdge::Top)),
            "expected docked view build to run"
        );
        assert!(
            builds.iter().any(|(m, _)| *m == EditorMode::Floating),
            "expected floating view build to run"
        );

        editor_a.close();
        slot.shutdown();
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u32)]
    enum M2Param {
        Gain = 0,
        Mix = 1,
    }
    impl From<M2Param> for u32 {
        fn from(p: M2Param) -> u32 {
            p as u32
        }
    }
    impl ParamIndex for M2Param {
        const COUNT: usize = 2;
        fn index(self) -> usize {
            self as usize
        }
    }
    struct M2Store([AtomicU64; 2]);
    impl moose_params::__private::Sealed for M2Store {}
    impl moose_params::Params for M2Store {
        fn param_infos(&self) -> Vec<moose_params::ParamInfo> {
            [("Gain", 0u32), ("Mix", 1u32)]
                .into_iter()
                .map(|(name, id)| moose_params::ParamInfo {
                    id,
                    name,
                    short_name: name,
                    group: "",
                    range: moose_params::ParamRange::Linear { min: 0.0, max: 1.0 },
                    default_plain: 0.0,
                    flags: moose_params::ParamFlags::empty(),
                    unit: moose_params::ParamUnit::Percent,
                    kind: moose_params::ParamValueKind::Float,
                    midi_map: None,
                    midi_channel: None,
                })
                .collect()
        }
        fn param_string_ids(&self) -> Vec<(u32, String)> {
            vec![(0, "gain".into()), (1, "mix".into())]
        }
        fn count(&self) -> usize {
            2
        }
        fn get_normalized(&self, id: u32) -> Option<f64> {
            self.0
                .get(id as usize)
                .map(|v| f64::from_bits(v.load(Ordering::Acquire)))
        }
        fn set_normalized(&self, id: u32, value: f64) {
            if let Some(slot) = self.0.get(id as usize) {
                slot.store(value.clamp(0.0, 1.0).to_bits(), Ordering::Release);
            }
        }
        fn get_plain(&self, id: u32) -> Option<f64> {
            self.get_normalized(id)
        }
        fn set_plain(&self, id: u32, value: f64) {
            self.set_normalized(id, value);
        }
        fn format_value(&self, _id: u32, value: f64) -> Option<String> {
            Some(format!("{value:.2}"))
        }
        fn parse_value(&self, _id: u32, _text: &str) -> Option<f64> {
            None
        }
        fn snap_smoothers(&self) {}
        fn set_sample_rate(&self, _sample_rate: f64) {}
        fn collect_values(&self) -> (Vec<u32>, Vec<f64>) {
            (Vec::new(), Vec::new())
        }
        fn restore_values(&self, _entries: &[(u32, f64)]) {}
    }

    #[test]
    fn m2_orphaned_gesture_cleanup_unblocks_undo_and_local_commits_on_teardown() {
        use moose_core::local_params::LocalParams;
        use moose_core::undo::History;

        let store = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let local = LocalParams::new(store);
        let history = Arc::new(Mutex::new(History::new(16, 1024 * 1024)));
        let commits = Arc::new(AtomicUsize::new(0));
        let commits_cb = Arc::clone(&commits);
        let mut params: Params<M2Param> = Params::local(&local, move || {
            commits_cb.fetch_add(1, Ordering::AcqRel);
        })
        .with_history(Arc::clone(&history));
        // Orphan a gesture on Gain (begin + update, missing end).
        params.begin(M2Param::Gain);
        params.update(M2Param::Gain, 0.8);
        assert!(params.has_active_edits());
        // Cleanup guard clears the orphaned gesture without reverting Gain's value.
        params.cancel_all_active_edits();
        assert!(!params.has_active_edits());
        assert!((params.norm(M2Param::Gain) - 0.8).abs() < 1e-6);

        // Subsequent gesture on Mix must commit locally AND push an undo step.
        params.set(M2Param::Mix, 0.25);
        assert_eq!(commits.load(Ordering::Acquire), 1);
        assert!(params.can_undo());
        assert!(params.undo());
        assert!(params.norm(M2Param::Mix).abs() < 1e-6);

        // Shared-bridge teardown: dropping editor A must release ONLY its owned gesture (exactly
        // one End for Gain) and must NOT interfere with editor B's active gesture on Mix.
        let bridge = TypedBridge::<M2Param>::new(0);
        let daw_store_a = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let daw_store_b = Arc::clone(&daw_store_a);
        let daw_params_a: Params<M2Param> = Params::new(daw_store_a, bridge.clone(), None);
        let daw_params_b: Params<M2Param> = Params::new(daw_store_b, bridge.clone(), None);
        daw_params_a.begin(M2Param::Gain);
        daw_params_b.begin(M2Param::Mix);
        // Drain initial Begins so we inspect exact teardown emissions.
        let mut edits = Vec::new();
        bridge.drain_edits(&mut edits);
        assert_eq!(
            edits,
            vec![
                ParamEdit::Begin(M2Param::Gain),
                ParamEdit::Begin(M2Param::Mix)
            ]
        );
        edits.clear();

        // Drop editor A: emits exactly one End(Gain) and zero End(Mix).
        drop(daw_params_a);
        bridge.drain_edits(&mut edits);
        assert_eq!(
            edits,
            vec![ParamEdit::End(M2Param::Gain)],
            "M-2: dropping editor A must emit exactly one End for its owned gesture without cancelling editor B's active Mix gesture"
        );
        edits.clear();

        // Editor B's Mix gesture is still live on the shared bridge and ends cleanly when released.
        assert!(daw_params_b.has_active_edits());
        daw_params_b.end(M2Param::Mix);
        bridge.drain_edits(&mut edits);
        assert_eq!(
            edits,
            vec![ParamEdit::End(M2Param::Mix)],
            "editor B's active gesture must remain intact on the shared bridge until editor B ends it"
        );
        drop(daw_params_b);
        edits.clear();
        bridge.drain_edits(&mut edits);
        assert!(
            edits.is_empty(),
            "dropping idle editor B must emit no spurious End edits, got {edits:?}"
        );
    }

    #[test]
    fn m2_same_param_multi_editor_ownership_emits_end_only_on_last_holder() {
        let bridge = TypedBridge::<M2Param>::new(0);
        let store: Arc<dyn moose_params::Params> = Arc::new(M2Store([
            AtomicU64::new(0.5f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let mut edits = Vec::new();

        // Case 1: Editor A and Editor B both hold Gain; A drops -> zero End; B ends -> one End.
        let ed_a: Params<M2Param> = Params::new(Arc::clone(&store), bridge.clone(), None);
        let ed_b: Params<M2Param> = Params::new(Arc::clone(&store), bridge.clone(), None);
        ed_a.begin(M2Param::Gain);
        ed_b.begin(M2Param::Gain);
        bridge.drain_edits(&mut edits);
        assert_eq!(
            edits,
            vec![ParamEdit::Begin(M2Param::Gain)],
            "two editors holding the same param must emit one shared Begin bracket"
        );
        edits.clear();

        drop(ed_a);
        bridge.drain_edits(&mut edits);
        assert!(
            edits.is_empty(),
            "M-2: dropping editor A while editor B still holds Gain must emit zero End, got {edits:?}"
        );

        assert!(ed_b.has_active_edits());
        ed_b.end(M2Param::Gain);
        bridge.drain_edits(&mut edits);
        assert_eq!(
            edits,
            vec![ParamEdit::End(M2Param::Gain)],
            "M-2: releasing the last holder (editor B) must emit exactly one End"
        );
        edits.clear();
        drop(ed_b);
        bridge.drain_edits(&mut edits);
        assert!(edits.is_empty());

        // Case 2: Both editors drop without calling end() -> zero End on first drop, one End on last drop.
        let ed_c: Params<M2Param> = Params::new(Arc::clone(&store), bridge.clone(), None);
        let ed_d: Params<M2Param> = Params::new(Arc::clone(&store), bridge.clone(), None);
        ed_c.begin(M2Param::Gain);
        ed_d.begin(M2Param::Gain);
        bridge.drain_edits(&mut edits);
        assert_eq!(edits, vec![ParamEdit::Begin(M2Param::Gain)]);
        edits.clear();

        drop(ed_c);
        bridge.drain_edits(&mut edits);
        assert!(
            edits.is_empty(),
            "first teardown while another editor holds Gain must emit zero End, got {edits:?}"
        );
        drop(ed_d);
        bridge.drain_edits(&mut edits);
        assert_eq!(
            edits,
            vec![ParamEdit::End(M2Param::Gain)],
            "last teardown must emit exactly one End"
        );
    }

    #[derive(Default)]
    struct HostGestureCounts {
        begins: HashMap<u32, usize>,
        ends: HashMap<u32, usize>,
        sets: Vec<(u32, f64)>,
    }

    fn recording_host_context(
        store: Arc<dyn MooseParams>,
    ) -> (PluginContext, Arc<Mutex<HostGestureCounts>>) {
        use moose_core::editor::ClosureBridge;
        use moose_core::events::TransportInfo;

        let counts = Arc::new(Mutex::new(HostGestureCounts::default()));
        let c_begin = Arc::clone(&counts);
        let c_set = Arc::clone(&counts);
        let c_end = Arc::clone(&counts);
        let p_set = Arc::clone(&store);
        let p_get = Arc::clone(&store);
        let p_plain = Arc::clone(&store);
        let p_fmt = Arc::clone(&store);
        let transport = TransportInfo::for_screenshot();
        let ctx = PluginContext::from_closures(
            ClosureBridge {
                begin_edit: Box::new(move |id| {
                    *lock_unpoison(&c_begin).begins.entry(id).or_default() += 1;
                }),
                set_param: Box::new(move |id, value| {
                    p_set.set_normalized(id, value);
                    lock_unpoison(&c_set).sets.push((id, value));
                }),
                end_edit: Box::new(move |id| {
                    *lock_unpoison(&c_end).ends.entry(id).or_default() += 1;
                }),
                request_resize: Box::new(|_, _| false),
                get_param: Box::new(move |id| p_get.get_normalized(id).unwrap_or(0.0)),
                get_param_plain: Box::new(move |id| p_plain.get_plain(id).unwrap_or(0.0)),
                format_param: Box::new(move |id| {
                    let plain = p_fmt.get_plain(id).unwrap_or(0.0);
                    p_fmt
                        .format_value(id, plain)
                        .unwrap_or_else(|| format!("{plain:.2}"))
                }),
                get_meter: Box::new(|_| 0.0),
                get_state: Box::new(Vec::new),
                set_state: Box::new(|_| {}),
                transport: Box::new(move || Some(transport)),
            },
            store,
        );
        (ctx, counts)
    }

    #[test]
    fn params_gesture_closer_closes_attached_host_after_move_and_records_undo() {
        const fn assert_send<T: Send>() {}
        assert_send::<Params<M2Param>>();

        let store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let (ctx, counts) = recording_host_context(Arc::clone(&store));
        let history = Arc::new(Mutex::new(History::new(16, 1024 * 1024)));
        let bridge = TypedBridge::<M2Param>::new(0);
        let params = Params::new(Arc::clone(&store), bridge.clone(), Some(ctx.clone()))
            .with_history(Arc::clone(&history));

        let orig_addr = std::ptr::from_ref(&params) as usize;
        params.begin(M2Param::Gain);
        params.update(M2Param::Gain, 0.75);
        let closer = params.gesture_closer(M2Param::Gain);
        assert!(params.has_active_edits());
        assert!(!params.can_undo());
        assert_eq!(lock_unpoison(&counts).begins.get(&0).copied(), Some(1));
        assert_eq!(lock_unpoison(&counts).ends.get(&0).copied(), None);

        // Move `Params` to a distinct heap address and invoke the closer without calling
        // `Params::end` or rebinding any control.
        let mut moved = Box::new(params);
        let moved_addr = std::ptr::from_ref(&*moved) as usize;
        assert_ne!(
            orig_addr, moved_addr,
            "Box::new must relocate Params to a distinct address"
        );

        closer();

        assert_eq!(
            lock_unpoison(&counts).ends.get(&0).copied(),
            Some(1),
            "attached-host closer must emit ctx.end_edit immediately"
        );
        assert!(
            !moved.has_active_edits(),
            "closer must clear touched.held on moved Params"
        );
        assert!(
            moved.can_undo(),
            "closing the last held gesture via closer must record an undo Step"
        );
        assert!(moved.undo());
        assert!(
            moved.norm(M2Param::Gain).abs() < 1e-6,
            "undoing the closer-recorded Step must restore Gain to 0.0"
        );

        // Stale closer from gesture 1 must NOT close a subsequent gesture 2 on the same param.
        // (`moved.undo()` above replayed via `ctx.automate`, which emits its own Begin/End.)
        let ends_after_undo = lock_unpoison(&counts).ends.get(&0).copied().unwrap_or(0);
        moved.begin(M2Param::Gain);
        let stale_closer = moved.gesture_closer(M2Param::Gain);
        moved.end(M2Param::Gain);
        assert_eq!(
            lock_unpoison(&counts).ends.get(&0).copied(),
            Some(ends_after_undo + 1)
        );
        moved.begin(M2Param::Gain);
        stale_closer();
        assert!(
            moved.has_active_edits(),
            "stale closer from an earlier gesture must not close a newer gesture"
        );
        assert_eq!(
            lock_unpoison(&counts).ends.get(&0).copied(),
            Some(ends_after_undo + 1)
        );
        moved.end(M2Param::Gain);
        assert_eq!(
            lock_unpoison(&counts).ends.get(&0).copied(),
            Some(ends_after_undo + 2)
        );

        // Attached-host multi-editor refcounting via gesture_closer: first closer emits zero End,
        // last closer emits exactly one End.
        let ed_a = Params::new(Arc::clone(&store), bridge.clone(), Some(ctx.clone()));
        let ed_b = Params::new(Arc::clone(&store), bridge, Some(ctx));
        ed_a.begin(M2Param::Mix);
        ed_b.begin(M2Param::Mix);
        assert_eq!(lock_unpoison(&counts).begins.get(&1).copied(), Some(1));
        let closer_a = ed_a.gesture_closer(M2Param::Mix);
        let closer_b = ed_b.gesture_closer(M2Param::Mix);
        closer_a();
        assert_eq!(
            lock_unpoison(&counts).ends.get(&1).copied(),
            None,
            "closing editor A while editor B holds Mix must emit zero End"
        );
        closer_b();
        assert_eq!(
            lock_unpoison(&counts).ends.get(&1).copied(),
            Some(1),
            "closing last holder editor B must emit exactly one End"
        );

        // Local params closer must run commit and push undo Step.
        let local_store = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let local = LocalParams::new(local_store);
        let local_commits = Arc::new(AtomicUsize::new(0));
        let commits_cb = Arc::clone(&local_commits);
        let local_history = Arc::new(Mutex::new(History::new(8, 1024 * 1024)));
        let local_params: Params<M2Param> = Params::local(&local, move || {
            commits_cb.fetch_add(1, Ordering::AcqRel);
        })
        .with_history(local_history);
        local_params.begin(M2Param::Gain);
        local_params.update(M2Param::Gain, 0.4);
        let local_closer = local_params.gesture_closer(M2Param::Gain);
        local_closer();
        assert!(!local_params.has_active_edits());
        assert_eq!(local_commits.load(Ordering::Acquire), 1);
        assert!(local_params.can_undo());
    }

    #[test]
    fn params_gesture_closer_cross_thread_and_idempotent_with_end_and_drop() {
        let store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let (ctx, counts) = recording_host_context(Arc::clone(&store));
        let history = Arc::new(Mutex::new(History::new(16, 1024 * 1024)));
        let params = Params::new(
            Arc::clone(&store),
            TypedBridge::<M2Param>::new(0),
            Some(ctx.clone()),
        )
        .with_history(history);

        // Case 1: closer invoked on another thread, followed by normal end() + Drop -> single End.
        params.begin(M2Param::Gain);
        params.update(M2Param::Gain, 0.6);
        let closer = params.gesture_closer(M2Param::Gain);
        std::thread::spawn(closer)
            .join()
            .expect("closer thread panicked");
        assert_eq!(lock_unpoison(&counts).ends.get(&0).copied(), Some(1));
        assert!(!params.has_active_edits());
        assert!(params.can_undo());
        params.end(M2Param::Gain);
        assert_eq!(
            lock_unpoison(&counts).ends.get(&0).copied(),
            Some(1),
            "normal end() after cross-thread closer must be a no-op"
        );

        // Case 2: normal end() first, then cross-thread closer -> single End.
        params.begin(M2Param::Mix);
        let mix_closer = params.gesture_closer(M2Param::Mix);
        params.end(M2Param::Mix);
        assert_eq!(lock_unpoison(&counts).ends.get(&1).copied(), Some(1));
        std::thread::spawn(mix_closer)
            .join()
            .expect("closer thread panicked");
        assert_eq!(
            lock_unpoison(&counts).ends.get(&1).copied(),
            Some(1),
            "cross-thread closer after end() must be a no-op"
        );

        // Case 3: Drop first, then cross-thread closer -> single End.
        params.begin(M2Param::Gain);
        let drop_closer = params.gesture_closer(M2Param::Gain);
        drop(params);
        assert_eq!(lock_unpoison(&counts).ends.get(&0).copied(), Some(2));
        std::thread::spawn(drop_closer)
            .join()
            .expect("closer thread panicked");
        assert_eq!(
            lock_unpoison(&counts).ends.get(&0).copied(),
            Some(2),
            "cross-thread closer after Drop must be a no-op"
        );

        // Case 4: bridge-only (ctx = None) cross-thread closer + Drop -> single End.
        let bridge = TypedBridge::<M2Param>::new(0);
        let bridge_params = Params::new(Arc::clone(&store), bridge.clone(), None);
        bridge_params.begin(M2Param::Gain);
        let mut edits = Vec::new();
        bridge.drain_edits(&mut edits);
        assert_eq!(edits, vec![ParamEdit::Begin(M2Param::Gain)]);
        edits.clear();

        let bridge_closer = bridge_params.gesture_closer(M2Param::Gain);
        std::thread::spawn(bridge_closer)
            .join()
            .expect("bridge closer thread panicked");
        bridge.drain_edits(&mut edits);
        assert_eq!(edits, vec![ParamEdit::End(M2Param::Gain)]);
        edits.clear();

        drop(bridge_params);
        bridge.drain_edits(&mut edits);
        assert!(
            edits.is_empty(),
            "Drop after bridge-only closer must emit zero duplicate End, got {edits:?}"
        );
    }

    #[test]
    fn params_store_id_stable_across_move_and_distinct_after_drop() {
        let store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let bridge = TypedBridge::<M2Param>::new(0);

        let p1 = Params::new(Arc::clone(&store), bridge.clone(), None);
        let id1 = p1.store_id();
        let addr1 = std::ptr::from_ref(&p1) as usize;
        assert_ne!(id1, 0, "store_id must be non-zero");

        let moved = Box::new(p1);
        let addr_moved = std::ptr::from_ref(&*moved) as usize;
        assert_ne!(addr1, addr_moved);
        assert_eq!(
            moved.store_id(),
            id1,
            "store_id must remain identical after moving Params in memory"
        );
        drop(moved);

        // Reuse the exact same memory slot after drop.
        let mut slot: Option<Params<M2Param>> =
            Some(Params::new(Arc::clone(&store), bridge.clone(), None));
        let slot_ref_1 = slot.as_ref().expect("slot 1");
        let slot_id_1 = slot_ref_1.store_id();
        let slot_addr_1 = std::ptr::from_ref(slot_ref_1) as usize;

        drop(slot.take());
        slot = Some(Params::new(Arc::clone(&store), bridge, None));
        let slot_ref_2 = slot.as_ref().expect("slot 2");
        let slot_id_2 = slot_ref_2.store_id();
        let slot_addr_2 = std::ptr::from_ref(slot_ref_2) as usize;

        assert_eq!(
            slot_addr_1, slot_addr_2,
            "second Params must occupy the exact dropped Option slot"
        );
        assert_ne!(
            slot_id_1, slot_id_2,
            "new Params in a dropped slot must receive a strictly distinct store_id"
        );
        assert!(
            slot_id_2 > slot_id_1,
            "store_id must advance monotonically ({slot_id_1} -> {slot_id_2})"
        );
    }

    #[test]
    fn with_param_begin_observer_delegating_wrapper_nesting_and_panic_unwind() {
        use std::panic::AssertUnwindSafe;

        struct DelegatingAdapter<'a> {
            params: &'a mut Params<M2Param>,
            p: M2Param,
        }
        impl DelegatingAdapter<'_> {
            fn begin(&mut self) {
                self.params.begin(self.p);
            }
        }

        let store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let (ctx, counts) = recording_host_context(Arc::clone(&store));
        let mut params = Params::new(
            Arc::clone(&store),
            TypedBridge::<M2Param>::new(0),
            Some(ctx),
        );
        let expected_store_id = params.store_id();

        // 1. Delegating wrapper capture + duplicate begin suppression + immediate closer execution.
        let mut captured: Vec<ParamBeginEvent> = Vec::new();
        with_param_begin_observer(
            &mut |store_id, idx, closer| captured.push((store_id, idx, closer)),
            || {
                let mut adapter = DelegatingAdapter {
                    params: &mut params,
                    p: M2Param::Mix,
                };
                adapter.begin();
                // Repeated begin while already held must NOT emit a second observer event.
                adapter.begin();
            },
        );
        assert_eq!(captured.len(), 1);
        let (sid, idx, closer) = captured.pop().expect("captured event");
        assert_eq!(sid, expected_store_id);
        assert_eq!(idx, M2Param::Mix.index());
        assert!(params.has_active_edits());
        closer();
        assert!(!params.has_active_edits());
        assert_eq!(lock_unpoison(&counts).ends.get(&1).copied(), Some(1));

        // 2. Nested observers isolate inner events and restore outer observer cleanly.
        let mut outer_events: Vec<ParamBeginEvent> = Vec::new();
        let mut inner_events: Vec<ParamBeginEvent> = Vec::new();
        with_param_begin_observer(
            &mut |sid, idx, closer| outer_events.push((sid, idx, closer)),
            || {
                params.begin(M2Param::Gain);
                with_param_begin_observer(
                    &mut |sid, idx, closer| inner_events.push((sid, idx, closer)),
                    || {
                        params.begin(M2Param::Mix);
                    },
                );
                // Inner exited: outer observer is active again.
                params.end(M2Param::Gain);
                params.begin(M2Param::Gain);
            },
        );
        assert_eq!(
            inner_events
                .iter()
                .map(|(s, i, _)| (*s, *i))
                .collect::<Vec<_>>(),
            vec![(expected_store_id, M2Param::Mix.index())]
        );
        assert_eq!(
            outer_events
                .iter()
                .map(|(s, i, _)| (*s, *i))
                .collect::<Vec<_>>(),
            vec![
                (expected_store_id, M2Param::Gain.index()),
                (expected_store_id, M2Param::Gain.index()),
            ]
        );
        for (_, _, closer) in inner_events.into_iter().chain(outer_events) {
            closer();
        }
        assert!(!params.has_active_edits());

        // 3. Panic unwind right after `Params::begin`: caller's RAII guard receives the closer
        // during unwind, closes the gesture immediately, and TLS observer stack is cleanly restored.
        struct CallerGuard(Option<Box<dyn FnOnce()>>);
        impl Drop for CallerGuard {
            fn drop(&mut self) {
                if let Some(closer) = self.0.take() {
                    closer();
                }
            }
        }
        let ends_before = lock_unpoison(&counts).ends.get(&0).copied().unwrap_or(0);
        let unwind_res = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let mut guard = CallerGuard(None);
            with_param_begin_observer(
                &mut |_sid, _idx, closer| {
                    guard.0 = Some(closer);
                },
                || {
                    params.begin(M2Param::Gain);
                    panic!("adapter panicked right after Params::begin");
                },
            );
        }));
        assert!(
            unwind_res.is_err(),
            "expected inner closure panic to unwind"
        );
        assert!(
            !params.has_active_edits(),
            "caller RAII guard must have closed Gain during panic unwind"
        );
        assert_eq!(
            lock_unpoison(&counts).ends.get(&0).copied().unwrap_or(0),
            ends_before + 1,
            "attached host must have received ctx.end_edit during unwind"
        );

        // 4. Secondary panic inside observer during unwind must NOT double-panic abort and must
        // still restore TLS observer state cleanly.
        let double_panic_res = std::panic::catch_unwind(AssertUnwindSafe(|| {
            with_param_begin_observer(
                &mut |_sid, _idx, closer| {
                    closer();
                    panic!("observer panicked during unwind");
                },
                || {
                    params.begin(M2Param::Gain);
                    panic!("primary panic");
                },
            );
        }));
        assert!(
            double_panic_res.is_err(),
            "primary panic should unwind without aborting on observer panic"
        );
        assert!(!params.has_active_edits());

        // Verify TLS stack was cleanly popped on unwind (subsequent observer works cleanly).
        let mut after_panic: Vec<(u64, usize)> = Vec::new();
        with_param_begin_observer(
            &mut |sid, idx, closer| {
                after_panic.push((sid, idx));
                closer();
            },
            || {
                params.begin(M2Param::Mix);
            },
        );
        assert_eq!(after_panic, vec![(expected_store_id, M2Param::Mix.index())]);
        assert!(!params.has_active_edits());
    }

    #[test]
    fn params_jester_regressions_non_send_idle_closer_transaction_reentrant_commit_and_ordering() {
        use std::marker::PhantomData;
        use std::panic::AssertUnwindSafe;

        use moose_core::editor::ClosureBridge;
        use moose_core::events::TransportInfo;

        // 6a: Non-`Send` `Param` impl remains 100% source-compatible with `Params` and
        // `with_param_begin_observer`.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct NonSendParam(u32, PhantomData<*const ()>);
        impl From<NonSendParam> for u32 {
            fn from(p: NonSendParam) -> u32 {
                p.0
            }
        }
        impl ParamIndex for NonSendParam {
            const COUNT: usize = 2;
            fn index(self) -> usize {
                self.0 as usize
            }
        }
        let non_send_store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let non_send_params = Params::new(
            Arc::clone(&non_send_store),
            TypedBridge::<NonSendParam>::new(0),
            None,
        );
        let gain_ns = NonSendParam(0, PhantomData);
        let mut ns_closer: Option<Box<dyn FnOnce()>> = None;
        with_param_begin_observer(&mut |_sid, _idx, closer| ns_closer = Some(closer), || {
            non_send_params.begin(gain_ns);
        });
        assert!(non_send_params.has_active_edits());
        ns_closer.take().expect("captured non-Send closer")();
        assert!(!non_send_params.has_active_edits());

        // 4b: Idle closer captured BEFORE `begin()` MUST be a pure no-op and never close a future
        // gesture on the same param.
        let store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let (ctx, counts) = recording_host_context(Arc::clone(&store));
        let history = Arc::new(Mutex::new(History::new(16, 1024 * 1024)));
        let mut params = Params::new(
            Arc::clone(&store),
            TypedBridge::<M2Param>::new(0),
            Some(ctx),
        )
        .with_history(Arc::clone(&history));

        let idle_closer = params.gesture_closer(M2Param::Gain);
        params.begin(M2Param::Gain);
        idle_closer();
        assert!(
            params.has_active_edits(),
            "4b: idle closer captured before begin() must leave Gain held"
        );
        assert_eq!(lock_unpoison(&counts).ends.get(&0).copied(), None);
        params.end(M2Param::Gain);
        assert_eq!(lock_unpoison(&counts).ends.get(&0).copied(), Some(1));

        // 4e: Transaction ownership: observer closer captured during a transaction (or a closer
        // invoked while a transaction is open) cannot corrupt transaction rollback or push undo.
        params.set(M2Param::Gain, 0.25);
        assert!((params.norm(M2Param::Gain) - 0.25).abs() < 1e-6);
        let undo_count_before = lock_unpoison(&history).undo_len();
        let ends_before_tx = lock_unpoison(&counts).ends.get(&0).copied().unwrap_or(0);
        let mut tx_observed: Vec<ParamBeginEvent> = Vec::new();
        {
            let mut tx = params.transaction("Rollback Tx");
            with_param_begin_observer(
                &mut |sid, idx, closer| tx_observed.push((sid, idx, closer)),
                || {
                    tx.set_norm(M2Param::Gain, 0.9);
                },
            );
            // Any captured closer must not disturb the open transaction.
            for (_, _, closer) in tx_observed.drain(..) {
                closer();
            }
            // Dropping `tx` without commit rolls Gain back to 0.25 and records no undo step.
        }
        assert!(
            (params.norm(M2Param::Gain) - 0.25).abs() < 1e-6,
            "4e: transaction rollback must restore Gain to 0.25, got {}",
            params.norm(M2Param::Gain)
        );
        assert_eq!(
            lock_unpoison(&history).undo_len(),
            undo_count_before,
            "4e: rolled-back transaction must not record an undo Step"
        );
        assert_eq!(
            lock_unpoison(&counts).ends.get(&0).copied().unwrap_or(0),
            ends_before_tx + 1,
            "4e: rolled-back transaction must emit exactly one End"
        );
        assert!(!params.has_active_edits());

        // 1b: Re-entrant `Sink::Local::commit` must never self-deadlock and must coalesce/run
        // pending commits cleanly.
        let local_store = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let local = LocalParams::new(local_store);
        let commit_runs = Arc::new(AtomicUsize::new(0));
        type SendCloser = Box<dyn FnOnce() + Send>;
        let reenter_closer: Arc<Mutex<Option<SendCloser>>> = Arc::new(Mutex::new(None));
        let runs_cb = Arc::clone(&commit_runs);
        let reenter_cb = Arc::clone(&reenter_closer);
        let local_params: Params<M2Param> = Params::local(&local, move || {
            let n = runs_cb.fetch_add(1, Ordering::AcqRel);
            if n == 0
                && let Some(closer) = lock_unpoison(&reenter_cb).take()
            {
                // Synchronously invoke a closer for another gesture from inside `commit`,
                // triggering a re-entrant `LocalCommit::run()`.
                closer();
            }
        });
        // Start Gain + Mix, arm re-entrant closer for Mix, then close Gain -> commit triggers
        // Mix's closer re-entrantly without deadlocking and runs commit twice.
        local_params.begin(M2Param::Gain);
        local_params.update(M2Param::Gain, 0.5);
        // Install a second local store whose closer runs synchronously inside our commit.
        let inner_store = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let inner_local = LocalParams::new(inner_store);
        let inner_runs = Arc::new(AtomicUsize::new(0));
        let inner_runs_cb = Arc::clone(&inner_runs);
        let inner_params: Params<M2Param> = Params::local(&inner_local, move || {
            inner_runs_cb.fetch_add(1, Ordering::AcqRel);
        });
        inner_params.begin(M2Param::Mix);
        inner_params.update(M2Param::Mix, 0.7);
        let inner_closer = inner_params.gesture_closer(M2Param::Mix);
        // Also verify direct self-re-entry on the SAME `LocalCommit` (closing a second gesture
        // on the same store via `closer` after first action finishes).
        let self_commit_handle = {
            let guard = lock_unpoison(&local_params.core);
            match &guard.sink {
                Sink::Local { commit, .. } => Arc::clone(commit),
                Sink::Host { .. } => unreachable!(),
            }
        };
        *lock_unpoison(&reenter_closer) = Some(Box::new(move || {
            inner_closer();
            self_commit_handle.run();
        }));
        local_params.end(M2Param::Gain);
        assert_eq!(
            commit_runs.load(Ordering::Acquire),
            2,
            "1b: re-entrant LocalCommit::run() must drain pending commit without deadlocking"
        );
        assert_eq!(inner_runs.load(Ordering::Acquire), 1);

        // 5b: Panicking host `begin_edit` must roll back `touched` and bridge holder cleanly so no
        // unclosed `held` entry leaks.
        let panic_store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let p_set = Arc::clone(&panic_store);
        let p_get = Arc::clone(&panic_store);
        let p_plain = Arc::clone(&panic_store);
        let p_fmt = Arc::clone(&panic_store);
        let transport = TransportInfo::for_screenshot();
        let should_panic = Arc::new(AtomicBool::new(true));
        let should_panic_cb = Arc::clone(&should_panic);
        let begin_calls = Arc::new(AtomicUsize::new(0));
        let begin_calls_cb = Arc::clone(&begin_calls);
        let panic_ctx = PluginContext::from_closures(
            ClosureBridge {
                begin_edit: Box::new(move |_| {
                    begin_calls_cb.fetch_add(1, Ordering::AcqRel);
                    if should_panic_cb.load(Ordering::Acquire) {
                        panic!("host begin_edit exploded");
                    }
                }),
                set_param: Box::new(move |id, v| p_set.set_normalized(id, v)),
                end_edit: Box::new(|_| {}),
                request_resize: Box::new(|_, _| false),
                get_param: Box::new(move |id| p_get.get_normalized(id).unwrap_or(0.0)),
                get_param_plain: Box::new(move |id| p_plain.get_plain(id).unwrap_or(0.0)),
                format_param: Box::new(move |id| {
                    format!("{:.2}", p_fmt.get_plain(id).unwrap_or(0.0))
                }),
                get_meter: Box::new(|_| 0.0),
                get_state: Box::new(Vec::new),
                set_state: Box::new(|_| {}),
                transport: Box::new(move || Some(transport)),
            },
            Arc::clone(&panic_store),
        );
        let panic_bridge = TypedBridge::<M2Param>::new(0);
        let panic_params = Params::new(panic_store, panic_bridge, Some(panic_ctx));
        let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
            panic_params.begin(M2Param::Gain);
        }));
        assert!(res.is_err());
        assert!(
            !panic_params.has_active_edits(),
            "5b: panicking ctx.begin_edit must roll back touched.held"
        );
        // Subsequent non-panicking begin must succeed and emit begin_edit (proving bridge holder
        // was also rolled back).
        should_panic.store(false, Ordering::Release);
        panic_params.begin(M2Param::Gain);
        assert!(panic_params.has_active_edits());
        assert_eq!(begin_calls.load(Ordering::Acquire), 2);
        panic_params.end(M2Param::Gain);

        // 4c + 4d: Deterministic concurrency test proving strict `Begin -> Set -> End` ordering
        // when a closer thread races right inside `ctx.set_param`, and atomic `cancel()` vs closer.
        #[derive(Debug, PartialEq)]
        enum HostOp {
            Begin(u32),
            Set(u32),
            End(u32),
        }
        let seq_store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let ops: Arc<Mutex<Vec<HostOp>>> = Arc::new(Mutex::new(Vec::new()));
        let (entered_set_tx, entered_set_rx) = mpsc::channel::<()>();
        let (release_set_tx, release_set_rx) = mpsc::channel::<()>();
        let entered_set_tx = Mutex::new(Some(entered_set_tx));
        let release_set_rx = Mutex::new(release_set_rx);
        let ops_b = Arc::clone(&ops);
        let ops_s = Arc::clone(&ops);
        let ops_e = Arc::clone(&ops);
        let s_set = Arc::clone(&seq_store);
        let s_get = Arc::clone(&seq_store);
        let s_plain = Arc::clone(&seq_store);
        let s_fmt = Arc::clone(&seq_store);
        let seq_ctx = PluginContext::from_closures(
            ClosureBridge {
                begin_edit: Box::new(move |id| lock_unpoison(&ops_b).push(HostOp::Begin(id))),
                set_param: Box::new(move |id, v| {
                    if let Some(tx) = lock_unpoison(&entered_set_tx).take() {
                        let _ = tx.send(());
                        let _ = lock_unpoison(&release_set_rx).recv_timeout(Duration::from_secs(2));
                    }
                    s_set.set_normalized(id, v);
                    lock_unpoison(&ops_s).push(HostOp::Set(id));
                }),
                end_edit: Box::new(move |id| lock_unpoison(&ops_e).push(HostOp::End(id))),
                request_resize: Box::new(|_, _| false),
                get_param: Box::new(move |id| s_get.get_normalized(id).unwrap_or(0.0)),
                get_param_plain: Box::new(move |id| s_plain.get_plain(id).unwrap_or(0.0)),
                format_param: Box::new(move |id| {
                    format!("{:.2}", s_fmt.get_plain(id).unwrap_or(0.0))
                }),
                get_meter: Box::new(|_| 0.0),
                get_state: Box::new(Vec::new),
                set_state: Box::new(|_| {}),
                transport: Box::new(move || Some(transport)),
            },
            Arc::clone(&seq_store),
        );
        let seq_history = Arc::new(Mutex::new(History::new(16, 1024 * 1024)));
        let mut seq_params = Params::new(
            Arc::clone(&seq_store),
            TypedBridge::<M2Param>::new(0),
            Some(seq_ctx),
        )
        .with_history(Arc::clone(&seq_history));

        seq_params.begin(M2Param::Gain);
        let race_closer = seq_params.gesture_closer(M2Param::Gain);
        let closer_thread = std::thread::spawn(move || {
            // Wait until `update()` is inside `ctx.set_param`, then immediately race the closer
            // and release `ctx.set_param` slightly afterward so `HostDeliveryGate` must block
            // the closer until `Set` finishes.
            entered_set_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("update entered set_param");
            let releaser = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(15));
                let _ = release_set_tx.send(());
            });
            race_closer();
            releaser.join().expect("releaser joined");
        });
        seq_params.update(M2Param::Gain, 0.75);
        closer_thread.join().expect("closer thread joined");
        assert_eq!(
            *lock_unpoison(&ops),
            vec![HostOp::Begin(0), HostOp::Set(0), HostOp::End(0)],
            "4c: HostDeliveryGate must strictly serialize Begin -> Set -> End"
        );
        assert!(!seq_params.has_active_edits());
        assert!(seq_params.can_undo());

        // 4d: Concurrent `cancel()` vs closer on multi-param action never emits bogus undo step.
        lock_unpoison(&ops).clear();
        let undo_before_cancel = lock_unpoison(&seq_history).undo_len();
        seq_params.begin(M2Param::Gain);
        seq_params.update(M2Param::Gain, 0.3);
        seq_params.begin(M2Param::Mix);
        seq_params.update(M2Param::Mix, 0.6);
        let mix_closer = seq_params.gesture_closer(M2Param::Mix);
        let t_cancel = std::thread::spawn(mix_closer);
        seq_params.cancel();
        t_cancel.join().expect("cancel closer joined");
        assert!(!seq_params.has_active_edits());
        assert_eq!(
            lock_unpoison(&seq_history).undo_len(),
            undo_before_cancel,
            "4d: atomic cancel() must prevent a racing closer from pushing a bogus undo Step"
        );

        // Round-2 4c(a): Post-End update suppression when an external closer already closed `p`
        // before `update()` enters `HostDeliveryGate` (and fresh `begin()` re-enables updates).
        lock_unpoison(&ops).clear();
        seq_params.begin(M2Param::Gain);
        let early_closer = seq_params.gesture_closer(M2Param::Gain);
        early_closer();
        seq_params.update(M2Param::Gain, 0.9);
        assert_eq!(
            *lock_unpoison(&ops),
            vec![HostOp::Begin(0), HostOp::End(0)],
            "4c: update() after external closer must not emit a post-End host Set"
        );
        // Next begin clears closed_by_closer and delivers normal Begin -> Set -> End.
        lock_unpoison(&ops).clear();
        seq_params.begin(M2Param::Gain);
        seq_params.update(M2Param::Gain, 0.9);
        seq_params.end(M2Param::Gain);
        assert_eq!(
            *lock_unpoison(&ops),
            vec![HostOp::Begin(0), HostOp::Set(0), HostOp::End(0)],
        );

        // Round-2 4c(b): Re-entrant closer invoked inside `ctx.set_param` defers `History::push`
        // until the outermost `HostDeliveryGuard` drops (never while `set_param` is still active).
        let reent_store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let reent_history = Arc::new(Mutex::new(History::new(16, 1024 * 1024)));
        let reent_slot: Arc<Mutex<Option<SendCloser>>> = Arc::new(Mutex::new(None));
        let history_seen_inside_set = Arc::new(AtomicUsize::new(usize::MAX));
        let reent_slot_cb = Arc::clone(&reent_slot);
        let reent_hist_cb = Arc::clone(&reent_history);
        let seen_cb = Arc::clone(&history_seen_inside_set);
        let r_set = Arc::clone(&reent_store);
        let r_get = Arc::clone(&reent_store);
        let r_plain = Arc::clone(&reent_store);
        let r_fmt = Arc::clone(&reent_store);
        let reent_ctx = PluginContext::from_closures(
            ClosureBridge {
                begin_edit: Box::new(|_| {}),
                set_param: Box::new(move |id, v| {
                    r_set.set_normalized(id, v);
                    if let Some(c) = lock_unpoison(&reent_slot_cb).take() {
                        c();
                        // Inside the outer `HostDeliveryGuard`, deferred History::push must NOT
                        // have executed yet.
                        seen_cb.store(lock_unpoison(&reent_hist_cb).undo_len(), Ordering::Release);
                    }
                }),
                end_edit: Box::new(|_| {}),
                request_resize: Box::new(|_, _| false),
                get_param: Box::new(move |id| r_get.get_normalized(id).unwrap_or(0.0)),
                get_param_plain: Box::new(move |id| r_plain.get_plain(id).unwrap_or(0.0)),
                format_param: Box::new(move |id| {
                    format!("{:.2}", r_fmt.get_plain(id).unwrap_or(0.0))
                }),
                get_meter: Box::new(|_| 0.0),
                get_state: Box::new(Vec::new),
                set_state: Box::new(|_| {}),
                transport: Box::new(move || Some(transport)),
            },
            Arc::clone(&reent_store),
        );
        let reent_params =
            Params::new(reent_store, TypedBridge::<M2Param>::new(0), Some(reent_ctx))
                .with_history(Arc::clone(&reent_history));
        reent_params.begin(M2Param::Gain);
        *lock_unpoison(&reent_slot) = Some(reent_params.gesture_closer(M2Param::Gain));
        reent_params.update(M2Param::Gain, 0.5);
        assert_eq!(
            history_seen_inside_set.load(Ordering::Acquire),
            0,
            "4c: re-entrant close must defer History::push until outermost HostDeliveryGuard drops"
        );
        assert_eq!(
            lock_unpoison(&reent_history).undo_len(),
            1,
            "4c: deferred History::push must execute once outermost HostDeliveryGuard drops"
        );

        // Round-2 1b: Synchronized `LocalCommit` exact count across multiple re-entrant requests
        // and clean recovery after a panicking commit callback.
        let exact_runs = Arc::new(AtomicUsize::new(0));
        let panic_once = Arc::new(AtomicBool::new(false));
        let exact_runs_cb = Arc::clone(&exact_runs);
        let panic_once_cb = Arc::clone(&panic_once);
        let lc = Arc::new(LocalCommit::new(move || {
            exact_runs_cb.fetch_add(1, Ordering::AcqRel);
            if panic_once_cb.swap(false, Ordering::AcqRel) {
                panic!("local commit exploded");
            }
        }));
        // Queue 3 concurrent runs from two threads + main thread -> exact count 3.
        let lc_t1 = Arc::clone(&lc);
        let lc_t2 = Arc::clone(&lc);
        let h1 = std::thread::spawn(move || lc_t1.run());
        let h2 = std::thread::spawn(move || lc_t2.run());
        lc.run();
        h1.join().expect("lc thread 1");
        h2.join().expect("lc thread 2");
        assert_eq!(
            exact_runs.load(Ordering::Acquire),
            3,
            "1b: LocalCommit must preserve exact commit count with zero lost wakeups"
        );
        // Panic inside callback must reset `running = false` so subsequent commits still execute.
        panic_once.store(true, Ordering::Release);
        assert!(std::panic::catch_unwind(AssertUnwindSafe(|| lc.run())).is_err());
        lc.run();
        assert_eq!(
            exact_runs.load(Ordering::Acquire),
            5,
            "1b: LocalCommit must reset running flag on panic unwind"
        );

        // Round-2 5b: Sibling editor already holding `Gain` (`emit_begin == false`), `ed_b.begin`
        // panics during `pre_flush` -> `BeginRollback` must still release `ed_b`'s bridge holder
        // claim so `ed_a.end(Gain)` emits `ctx.end_edit(Gain)`.
        let sib_store: Arc<dyn MooseParams> = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let (ctx_a, counts_a) = recording_host_context(Arc::clone(&sib_store));
        let sb_set = Arc::clone(&sib_store);
        let sb_get = Arc::clone(&sib_store);
        let sb_plain = Arc::clone(&sib_store);
        let sb_fmt = Arc::clone(&sib_store);
        let ctx_b_panic_preflush = PluginContext::from_closures(
            ClosureBridge {
                begin_edit: Box::new(|_| {}),
                set_param: Box::new(move |_id, _v| {
                    let _ = &sb_set;
                    panic!("pre_flush set_param panic");
                }),
                end_edit: Box::new(|_| {}),
                request_resize: Box::new(|_, _| false),
                get_param: Box::new(move |id| sb_get.get_normalized(id).unwrap_or(0.0)),
                get_param_plain: Box::new(move |id| sb_plain.get_plain(id).unwrap_or(0.0)),
                format_param: Box::new(move |id| {
                    format!("{:.2}", sb_fmt.get_plain(id).unwrap_or(0.0))
                }),
                get_meter: Box::new(|_| 0.0),
                get_state: Box::new(Vec::new),
                set_state: Box::new(|_| {}),
                transport: Box::new(move || Some(transport)),
            },
            Arc::clone(&sib_store),
        );
        let sib_bridge = TypedBridge::<M2Param>::new(0);
        let ed_a = Params::new(Arc::clone(&sib_store), sib_bridge.clone(), Some(ctx_a));
        let ed_b = Params::new(
            Arc::clone(&sib_store),
            sib_bridge.clone(),
            Some(ctx_b_panic_preflush),
        );
        ed_a.begin(M2Param::Gain);
        assert_eq!(lock_unpoison(&counts_a).begins.get(&0).copied(), Some(1));
        // Queue a pending bridge edit so `ed_b.begin(Gain)` runs `deliver_flushed_edits` while
        // `emit_begin == false` (because `ed_a` already holds Gain).
        sib_bridge.set_param(M2Param::Mix, 0.5);
        let pf_res = std::panic::catch_unwind(AssertUnwindSafe(|| {
            ed_b.begin(M2Param::Gain);
        }));
        assert!(pf_res.is_err(), "expected pre_flush set_param to panic");
        assert!(
            !ed_b.has_active_edits(),
            "5b: ed_b must roll back touched.held after pre_flush panic"
        );
        ed_a.end(M2Param::Gain);
        assert_eq!(
            lock_unpoison(&counts_a).ends.get(&0).copied(),
            Some(1),
            "5b: ed_b pre_flush panic with emit_begin==false must still release its bridge holder so ed_a.end emits End"
        );
    }

    #[test]
    fn l4a01_family_wake_delay_covers_embedded_threaded_and_dock_static_popup_retries() {
        struct StaticView;
        impl View for StaticView {
            fn build(&mut self, _ui: &mut morf::Ui) -> morf::El {
                morf::El::empty()
            }
        }
        let owner = NativeWindow::open(ParentWindow::Headless, 200, 120, "Main").expect("main");
        let caps = owner.window_caps();
        let win_handle = EditorWindows::new(caps);
        let mut mgr = PluginWindowManager::new(caps);
        let mailbox = EditorMailbox::new((200, 120));
        let mut ed = MorfEditor::from_window(owner, 200, 120, 1.0, Backdrop::Opaque, StaticView)
            .expect("editor");

        let req = WindowRequest {
            title: "Popup".to_owned(),
            size: (200, 120),
            min_size: (100, 80),
            resizable: false,
            backdrop: Backdrop::Opaque,
            placement: Placement::Centered,
            focus: false,
        };
        let reply = win_handle.queue_open(req, UserIntent::from_input(0, 0), StaticView);
        assert!(ed.tick(1.0 / 60.0).expect("init"));
        let _ = step_windows(&mut ed, &mut mgr, &win_handle, &mailbox, 1.0 / 60.0, None);
        let opened = reply.borrow().expect("reply").expect("opened");
        let _ = ed.tick(1.0 / 60.0);
        let _ = step_windows(&mut ed, &mut mgr, &win_handle, &mailbox, 1.0 / 60.0, None);

        let now = Instant::now();
        assert_eq!(family_wake_delay(&ed, &mgr, &mailbox, false, now), None);

        // Arm an unseen_retry deadline on the static popup child: all 3 loops route through
        // `family_wake_delay`, so embedded, threaded idle wait, and macOS dock step all wake.
        let child = mgr.find_mut(opened.id).expect("popup");
        child
            .editor
            .set_test_unseen_retry_for_wake(Some(now + Duration::from_millis(65)));
        let delay = family_wake_delay(&ed, &mgr, &mailbox, false, now);
        assert_eq!(
            delay,
            Some(Duration::from_millis(65)),
            "L4A-01: shared family_wake_delay must surface static popup retry deadline"
        );
        // Active child escalates to refresh delay, never None.
        let active_delay = family_wake_delay(&ed, &mgr, &mailbox, true, now);
        assert!(active_delay.is_some() && active_delay <= Some(Duration::from_millis(50)));
        mgr.close(opened.id);
        ed.close();
    }

    #[test]
    fn l4a02_wake_slot_revocable_tokens_never_silence_surviving_editor() {
        let slot = WakeSlot::new();
        let mut w1 = NativeWindow::open(ParentWindow::Headless, 100, 80, "Embedded").expect("w1");
        let w2 = NativeWindow::open(ParentWindow::Headless, 100, 80, "Detached").expect("w2");
        let t1 = slot.register(w1.wake_handle());
        let t2 = slot.register(w2.wake_handle());
        assert!(slot.has_targets());

        // Closing detached (dropping t2) must NOT silence surviving embedded (t1).
        drop(t2);
        assert!(slot.has_targets());
        slot.wake();
        assert!(
            w1.wait_many_timeout(&[], Some(10)),
            "surviving editor must still receive wakes after sibling token revokes"
        );
        // Closing last editor empties the slot.
        drop(t1);
        assert!(!slot.has_targets());
    }

    #[test]
    fn l4a02_wake_slot_lock_free_inspect_and_contention_never_strands_wake() {
        let slot = WakeSlot::new();
        let mut win = NativeWindow::open(ParentWindow::Headless, 100, 80, "Contend").expect("win");
        let _token = slot.register(win.wake_handle());
        // Drain any initial registration wake.
        let _ = win.wait_many_timeout(&[], Some(0));

        // 1. Deterministic lock-contention proof: while `with_targets_lock` holds the targets
        //    mutex, `has_targets()` and `Debug` are lock-free (zero deadlock / contention), and a
        //    concurrent `wake()` hitting `try_lock` contention sets `pending = true` which
        //    `with_targets_lock` MUST flush immediately on unlock so the wake is never stranded.
        let slot_for_wake = slot.clone();
        slot.with_targets_lock(|_targets| {
            assert!(slot_for_wake.has_targets());
            assert!(format!("{slot_for_wake:?}").contains("active: true"));
            // Hits `TryLockError::WouldBlock` because the current thread holds `targets`.
            slot_for_wake.wake();
            assert!(
                slot_for_wake.inner.pending.load(Ordering::Acquire),
                "contended wake must latch pending=true"
            );
        });
        assert!(
            !slot.inner.pending.load(Ordering::Acquire),
            "L4A-02: pending wake must be flushed on unlock, never stranded"
        );
        assert!(
            win.wait_many_timeout(&[], Some(50)),
            "L4A-02: registered window must receive the deferred wake"
        );

        // 2. Concurrent contention stress: hammer `has_targets()`, `Debug`, `register/drop`, and
        //    `wake()` across threads; afterwards `pending` must be false and final wake delivered.
        let stop = Arc::new(AtomicBool::new(false));
        let s_inspect = slot.clone();
        let stop_i = Arc::clone(&stop);
        let t_inspect = std::thread::spawn(move || {
            let mut n = 0usize;
            while !stop_i.load(Ordering::Relaxed) {
                let _ = s_inspect.has_targets();
                let _ = format!("{s_inspect:?}");
                n += 1;
                if n > 2_000 {
                    break;
                }
            }
        });
        let s_wake = slot.clone();
        let stop_w = Arc::clone(&stop);
        let t_wake = std::thread::spawn(move || {
            for _ in 0..500 {
                s_wake.wake();
                std::thread::yield_now();
            }
            stop_w.store(true, Ordering::Release);
        });
        for _ in 0..200 {
            let tmp = slot.register(win.wake_handle());
            std::thread::yield_now();
            drop(tmp);
        }
        t_wake.join().expect("wake thread");
        stop.store(true, Ordering::Release);
        t_inspect.join().expect("inspect thread");

        assert!(
            !slot.inner.pending.load(Ordering::Acquire),
            "no pending wake may remain stranded after concurrent contention"
        );
        let _ = win.wait_many_timeout(&[], Some(0));
        slot.wake();
        assert!(win.wait_many_timeout(&[], Some(50)));
    }

    #[test]
    fn l4a03_host_key_atomic_claim_prevents_post_timeout_ui_mutation() {
        let hits = Arc::new(AtomicUsize::new(0));
        struct KeySpy(Arc<AtomicUsize>);
        impl View for KeySpy {
            fn build(&mut self, ui: &mut morf::Ui) -> morf::El {
                if ui.keys().iter().any(|k| matches!(k.key, morf::Key::Space)) {
                    self.0.fetch_add(1, Ordering::AcqRel);
                }
                morf::El::empty()
            }
            fn claims_key(&self, key: &morf::Key, _mods: morf::Mods) -> bool {
                matches!(key, morf::Key::Space)
            }
        }
        let win = NativeWindow::open(ParentWindow::Headless, 160, 100, "Key").expect("win");
        let caps = win.window_caps();
        let mut ed = MorfEditor::from_window(
            win,
            160,
            100,
            1.0,
            Backdrop::Opaque,
            KeySpy(Arc::clone(&hits)),
        )
        .expect("ed");
        let mut mgr = PluginWindowManager::new(caps);
        let mb = EditorMailbox::new((160, 100));
        let reply = Arc::new((Mutex::new(None), Condvar::new()));
        let state = Arc::new(AtomicU8::new(HOST_KEY_PENDING));
        let space = moose_core::HostKeyEvent {
            character: Some(' '),
            virtual_key: None,
            modifiers: moose_core::HostKeyModifiers::default(),
            pressed: true,
        };
        lock_unpoison(&mb.host_keys).push_back(PendingHostKey {
            event: space,
            reply: HostKeyReplyGuard::new(Arc::clone(&reply)),
            state: Arc::clone(&state),
        });
        // Caller wins atomic Pending -> TimedOut BEFORE worker runs apply_to.
        assert!(
            state
                .compare_exchange(
                    HOST_KEY_PENDING,
                    HOST_KEY_TIMED_OUT,
                    Ordering::AcqRel,
                    Ordering::Acquire
                )
                .is_ok()
        );
        mb.apply_to(&mut ed, &mut mgr);
        assert_eq!(
            *lock_unpoison(&reply.0),
            Some(false),
            "timed-out key must resolve false"
        );
        let _ = ed.tick(1.0 / 60.0);
        assert_eq!(
            hits.load(Ordering::Acquire),
            0,
            "L4A-03: worker must not mutate UI after caller timed out key"
        );
        ed.close();
    }

    #[test]
    fn l4a03_host_key_worker_claim_then_stall_preserves_exact_one_to_one_ownership() {
        let hits = Arc::new(AtomicUsize::new(0));
        struct KeySpy(Arc<AtomicUsize>);
        impl View for KeySpy {
            fn build(&mut self, ui: &mut morf::Ui) -> morf::El {
                if ui.keys().iter().any(|k| matches!(k.key, morf::Key::Space)) {
                    self.0.fetch_add(1, Ordering::AcqRel);
                }
                morf::El::empty()
            }
            fn claims_key(&self, key: &morf::Key, _mods: morf::Mods) -> bool {
                matches!(key, morf::Key::Space)
            }
        }
        let win = NativeWindow::open(ParentWindow::Headless, 160, 100, "StallKey").expect("win");
        let wake = win.wake_handle();
        let mut ed = MorfEditor::from_window(
            win,
            160,
            100,
            1.0,
            Backdrop::Opaque,
            KeySpy(Arc::clone(&hits)),
        )
        .expect("ed");
        let _ = ed.tick(1.0 / 60.0);

        let mb = Arc::new(EditorMailbox::new((160, 100)));
        let mb_caller = Arc::clone(&mb);
        let space = moose_core::HostKeyEvent {
            character: Some(' '),
            virtual_key: None,
            modifiers: moose_core::HostKeyModifiers::default(),
            pressed: true,
        };
        // Deterministic handshake so the worker ALWAYS pops and wins Pending -> Claimed before the
        // caller starts its reply timeout clock (eliminating any CI scheduling race / hang), with
        // finite timeouts on every wait.
        let queued = Arc::new((Mutex::new(false), Condvar::new()));
        let claimed = Arc::new((Mutex::new(false), Condvar::new()));
        let queued_caller = Arc::clone(&queued);
        let claimed_caller = Arc::clone(&claimed);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let wait_bound = Duration::from_secs(5);

        let caller = std::thread::spawn(move || {
            let consumed = mb_caller.send_host_key_inner(
                space,
                &wake,
                Duration::from_millis(10),
                Duration::from_millis(10),
                || {
                    {
                        *lock_unpoison(&queued_caller.0) = true;
                        queued_caller.1.notify_one();
                    }
                    let deadline = Instant::now() + wait_bound;
                    let mut ready = lock_unpoison(&claimed_caller.0);
                    while !*ready {
                        let rem = deadline
                            .checked_duration_since(Instant::now())
                            .expect("timed out waiting for worker to claim queued host key");
                        let (guard, res) = claimed_caller
                            .1
                            .wait_timeout(ready, rem)
                            .unwrap_or_else(|e| e.into_inner());
                        ready = guard;
                        assert!(
                            *ready || !res.timed_out(),
                            "timed out waiting for worker to claim queued host key"
                        );
                    }
                },
            );
            let _ = done_tx.send(consumed);
            consumed
        });

        // Wait (bounded) until caller has enqueued the request.
        {
            let deadline = Instant::now() + wait_bound;
            let mut is_queued = lock_unpoison(&queued.0);
            while !*is_queued {
                let rem = deadline
                    .checked_duration_since(Instant::now())
                    .expect("timed out waiting for caller to enqueue host key");
                let (guard, res) = queued
                    .1
                    .wait_timeout(is_queued, rem)
                    .unwrap_or_else(|e| e.into_inner());
                is_queued = guard;
                assert!(
                    *is_queued || !res.timed_out(),
                    "timed out waiting for caller to enqueue host key"
                );
            }
        }

        // Worker pops the queued key and atomically wins Pending -> Claimed while caller is held
        // before its reply timer starts.
        let req = lock_unpoison(&mb.host_keys)
            .pop_front()
            .expect("queued host key must be present after queued signal");
        assert!(
            req.state
                .compare_exchange(
                    HOST_KEY_PENDING,
                    HOST_KEY_CLAIMED,
                    Ordering::AcqRel,
                    Ordering::Acquire
                )
                .is_ok(),
            "worker must claim Pending -> Claimed"
        );
        {
            *lock_unpoison(&claimed.0) = true;
            claimed.1.notify_one();
        }

        // Worker intentionally stalls without replying until the caller exhausts both reply_timeout
        // (10ms) and claim_grace (10ms) and returns (bounded wait so test can never hang).
        let caller_consumed = done_rx
            .recv_timeout(wait_bound)
            .expect("caller thread must finish within bounded timeout after claim_grace");
        let _ = caller.join().expect("caller thread");
        let daw_fallback_runs = usize::from(!caller_consumed);
        assert_eq!(
            hits.load(Ordering::Acquire),
            0,
            "worker must still be stalled before UI execution when caller returns"
        );

        // Worker now resumes and executes the claimed key in UI.
        let ui_consumed = ed.handle_host_key(req.event);
        req.reply.finish(ui_consumed);
        assert!(ui_consumed);
        let _ = ed.tick(1.0 / 60.0);

        let ui_hits = hits.load(Ordering::Acquire);
        assert!(
            caller_consumed,
            "L4A-03: once worker claimed key, stalled caller must not report false passthrough to DAW"
        );
        assert_eq!(ui_hits, 1, "worker must execute claimed shortcut once");
        assert_eq!(
            daw_fallback_runs + ui_hits,
            1,
            "L4A-03: exact 1:1 shortcut ownership (no duplicate DAW + UI execution)"
        );
        ed.close();
    }

    #[test]
    fn l4a09_with_bounds_after_with_initial_size_preserves_explicit_size() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut morf::Ui) -> morf::El {
                morf::El::empty()
            }
        }
        let bounds = morf::HostBounds::new((760, 520), (560, 400)).with_max((1200, 900));
        let ed = PluginEditor::new("ExplicitSize", (760, 520), (560, 400), |_| EmptyView)
            .with_initial_size(940, 640)
            .with_bounds(bounds);
        assert_eq!(
            ed.size(),
            (940, 640),
            "L4A-09: with_bounds after with_initial_size must preserve explicit size (clamped)"
        );
        let clamped = PluginEditor::new("ExplicitClamp", (760, 520), (560, 400), |_| EmptyView)
            .with_initial_size(2000, 1500)
            .with_bounds(bounds);
        assert_eq!(clamped.size(), (1200, 900));
    }

    #[test]
    fn l4a10_child_window_scale_distinguishes_unknown_from_explicit_1x() {
        assert_eq!(
            resolve_child_window_scale(1.0, 2.0),
            1.0,
            "explicit native 1.0x on a 1x monitor must not be overwritten by 2.0x owner scale"
        );
        assert_eq!(
            resolve_child_window_scale(0.0, 2.0),
            2.0,
            "unknown (0.0) child scale falls back to owner scale"
        );
        assert_eq!(
            resolve_child_window_scale(f64::NAN, 1.5),
            1.5,
            "unknown (NaN) child scale falls back to owner scale"
        );
        assert_eq!(resolve_child_window_scale(f64::NAN, 0.0), 1.0);
    }

    #[test]
    fn l4a07_live_diag_session_rebind_reaches_running_detached_editor() {
        use crate::dock::{DockConfig, DockSlot, EditorMode};
        use moose_core::diagnostics::{SessionGuard, SessionInfo, current_session};

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-dock-diag-rebind-{}-{}",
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

        let mk_info = |id: &str| SessionInfo {
            plugin_id: id.to_owned(),
            plugin_name: id.to_owned(),
            plugin_version: "1.0.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        };
        let guard_a = SessionGuard::begin_in(&dir, mk_info("com.matari.test.dock_diag.a"));
        let session_a = guard_a.handle();
        let guard_b = SessionGuard::begin_in(&dir, mk_info("com.matari.test.dock_diag.b"));
        let session_b = guard_b.handle();

        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let dirty = Arc::new(AtomicBool::new(true));

        struct SpyView {
            seen: Arc<Mutex<Vec<Option<String>>>>,
            dirty: Arc<AtomicBool>,
        }
        impl View for SpyView {
            fn changed(&mut self) -> bool {
                self.dirty.swap(false, Ordering::AcqRel)
            }
            fn build(&mut self, _ui: &mut Ui) -> El {
                lock_unpoison(&self.seen).push(current_session().map(|s| s.plugin_identity().0));
                El::empty()
            }
        }

        let slot = DockSlot::new();
        let mut ed = PluginEditor::new("DockDiagRebind", (320, 200), (160, 120), {
            let seen = Arc::clone(&seen);
            let dirty = Arc::clone(&dirty);
            move |_ctx| SpyView {
                seen: Arc::clone(&seen),
                dirty: Arc::clone(&dirty),
            }
        })
        .with_docking(DockConfig::new(&slot).with_headless(None));
        ed.bind_diagnostics_session(session_a);

        let (_, ctx) = recording_context();
        let win =
            NativeWindow::open(ParentWindow::Headless, 320, 200, "DockDiagRebind").expect("win");
        ed.open_embedded_window(Ok(win), ctx);
        slot.controller().set_mode(EditorMode::Floating);
        assert!(slot.wait_idle(Duration::from_secs(5)));
        assert!(slot.is_detached_open());

        // Rebind diagnostics session live while the detached editor is already running.
        ed.bind_diagnostics_session(session_b);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observed_b = false;
        while Instant::now() < deadline {
            dirty.store(true, Ordering::Release);
            slot.wake();
            if lock_unpoison(&seen)
                .iter()
                .any(|s| s.as_deref() == Some("com.matari.test.dock_diag.b"))
            {
                observed_b = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            observed_b,
            "live bind_diagnostics_session must reach an already-running detached editor (seen={:?})",
            *lock_unpoison(&seen)
        );
        ed.close();
        slot.shutdown();
    }

    #[test]
    fn persisted_size_pre_first_visible_host_shrink_does_not_overwrite_disk_but_post_visible_does()
    {
        let path = unique_temp_prefs_path("pre_first_visible_guard");
        std::fs::write(&path, "editor_width = 1000\neditor_height = 625\n")
            .expect("seed existing prefs");

        let persisted = PersistedEditorSize::at(path.clone()).expect("load prefs");
        let t0 = Instant::now();
        persisted.note_opened((1000, 625));

        // Transient host-attach shrink before the first visible frame must NEVER dirty or overwrite.
        persisted.note_resized((460, 240), t0);
        assert!(
            persisted.pending_delay(t0).is_none(),
            "pre-first-visible host shrink must not schedule a persistence write"
        );
        assert!(
            !persisted.flush_if_due(
                t0 + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1),
                Some((460, 240)),
            ),
            "pre-first-visible host shrink must not flush on debounce"
        );
        persisted.flush_on_close((460, 240), false);
        let disk_before_visible =
            std::fs::read_to_string(&path).expect("read prefs before visible");
        assert!(
            disk_before_visible.contains("editor_width = 1000")
                && disk_before_visible.contains("editor_height = 625"),
            "pre-first-visible close must preserve existing prefs on disk: {disk_before_visible:?}"
        );

        // Once the first visible frame completes, an unchanged echo still does not dirty,
        // while a genuine user resize persists cleanly.
        persisted.note_first_visible((1000, 625));
        persisted.note_resized((1000, 625), t0);
        assert!(
            persisted.pending_delay(t0).is_none(),
            "unchanged size after first visible frame must not schedule a write"
        );
        persisted.note_resized((1180, 720), t0);
        assert!(
            persisted.pending_delay(t0).is_some(),
            "genuine post-visible user resize must schedule persistence"
        );
        assert!(persisted.flush_if_due(
            t0 + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1),
            Some((1180, 720)),
        ));
        let disk_after = std::fs::read_to_string(&path).expect("read prefs after user resize");
        assert!(
            disk_after.contains("editor_width = 1180")
                && disk_after.contains("editor_height = 720"),
            "post-visible user resize must persist to disk: {disk_after:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reentrant_set_visible_while_slot_checked_out_preserves_dirty_and_delivers_on_unwind() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(320.0, 200.0)
            }
        }

        let mut editor = PluginEditor::new("ReentrantVis", (320, 200), (160, 120), |_| EmptyView);
        let win =
            NativeWindow::open(ParentWindow::Headless, 320, 200, "ReentrantVis").expect("win");
        editor.open_embedded_window(Ok(win), empty_test_ctx());

        // Normal hide works immediately when the slot is resident.
        assert!(editor.set_visible(false));
        let (key, mailbox, alive) = match &editor.active {
            Some(ActiveEditor::Embedded(slot)) => {
                assert!(
                    slot.with(|h| h.ed.is_explicitly_hidden()).unwrap_or(false),
                    "hide must reach MorfEditor when slot is resident"
                );
                (slot.key, Arc::clone(&slot.mailbox), Arc::clone(&slot.alive))
            }
            _ => panic!("expected embedded active editor"),
        };

        // Simulate reentry: check `host` out of EMBEDDED_TABLE (as during `pump()` or `slot.with()`).
        let checked_out = edit_table(|t| t.windows.remove(&key))
            .flatten()
            .expect("host must be in EMBEDDED_TABLE");

        // Reentrant `show()` while checked out must NOT drop `visibility_dirty`.
        assert!(editor.set_visible(true));
        assert!(
            mailbox.host_visible.load(Ordering::Acquire),
            "host_visible must record true during reentry"
        );
        assert!(
            mailbox.visibility_dirty.load(Ordering::Acquire),
            "visibility_dirty must remain latched when slot.with() returns None during reentry"
        );

        // Return `host` to EMBEDDED_TABLE and unwind via `pump_embedded_slot_by_key`:
        // `pump` drains `mailbox.apply_to` and delivers the latched `show()` immediately.
        let _ = edit_table(|t| {
            t.windows.insert(key, checked_out);
        });
        let _ = pump_embedded_slot_by_key(key, &alive, &mailbox);
        assert!(
            !mailbox.visibility_dirty.load(Ordering::Acquire),
            "visibility_dirty must clear once delivered"
        );
        if let Some(ActiveEditor::Embedded(slot)) = &editor.active {
            assert!(
                !slot.with(|h| h.ed.is_explicitly_hidden()).unwrap_or(true),
                "reentrant show() must have cleared explicitly_hidden on unwind"
            );
            // Also verify synchronous reentry INSIDE `slot.with(...)` drains on unwind:
            let reentered = slot.with(|_| {
                mailbox.host_visible.store(false, Ordering::Release);
                mailbox.visibility_dirty.store(true, Ordering::Release);
            });
            assert!(reentered.is_some());
            assert!(
                !mailbox.visibility_dirty.load(Ordering::Acquire),
                "slot.with() unwind must drain reentrant visibility_dirty"
            );
            assert!(
                slot.with(|h| h.ed.is_explicitly_hidden()).unwrap_or(false),
                "slot.with() unwind must deliver reentrant hide()"
            );
        }
        editor.close();
    }

    #[test]
    fn open_embedded_window_error_and_initial_tick_error_record_diagnostics_and_ui_health() {
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, UiHealthDetector, take_pending_crash_reports_in,
        };
        use std::cell::RefCell;
        use std::rc::Rc;

        let _diag_lock = lock_unpoison(&crate::editor::DIAG_SESSION_TEST_LOCK);
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(320.0, 200.0)
            }
        }

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-open-err-diag-{}-{}",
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

        let plugin_id = "com.matari.test.open_embedded_error";
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "OpenErrTest".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Au,
                host_name: "AUHostingService".to_owned(),
            },
        );
        let open_sink = Rc::new(RefCell::new(Vec::new()));
        OPEN_ERROR_UI_HEALTH_TEST_SINK.with(|slot| {
            *slot.borrow_mut() = Some(Rc::clone(&open_sink));
        });
        let mut editor = PluginEditor::new("OpenErr", (320, 200), (160, 120), |_| EmptyView);
        editor.bind_diagnostics_session(guard.handle());
        editor.open_embedded_window(
            Err(morf_os::WindowError::WindowCreateFailed),
            empty_test_ctx(),
        );
        OPEN_ERROR_UI_HEALTH_TEST_SINK.with(|slot| {
            *slot.borrow_mut() = None;
        });
        assert!(
            !editor.is_open(),
            "failed open_embedded_window must leave editor closed"
        );
        {
            let open_reports = open_sink.borrow();
            assert_eq!(
                open_reports.len(),
                1,
                "open_embedded_window failure must emit PipelineOrReplayFailure ui_health record"
            );
            assert_eq!(
                open_reports[0].detector,
                UiHealthDetector::PipelineOrReplayFailure
            );
            assert_eq!(open_reports[0].reason, "open_error");
        }

        // Also exercise initial tick error recording directly on MorfEditor.
        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut ed = MorfEditor::open(ParentWindow::Headless, 320, 200, 1.0, "InitErr", EmptyView)
            .expect("open");
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_test_sink(Rc::clone(&sink));
        ed.record_initial_tick_error(&morf_os::WindowError::WindowCreateFailed);
        {
            let reports = sink.borrow();
            assert_eq!(reports.len(), 1);
            assert_eq!(
                reports[0].detector,
                UiHealthDetector::PipelineOrReplayFailure
            );
            assert_eq!(reports[0].reason, "initial_tick_error");
        }
        ed.close();
        drop(guard);

        let incidents = take_pending_crash_reports_in(&dir, plugin_id);
        assert!(
            incidents.iter().any(|r| {
                r.report.kind == ReportKind::Error
                    && r.report
                        .breadcrumbs
                        .iter()
                        .any(|b| b.milestone.contains("ui.embedded_open_failed"))
            }),
            "open_embedded_window_full failure must record ui.embedded_open_failed diagnostics"
        );
        assert!(
            incidents.iter().any(|r| {
                r.report.kind == ReportKind::Error
                    && r.report
                        .breadcrumbs
                        .iter()
                        .any(|b| b.milestone.contains("ui.initial_tick_failed"))
            }),
            "initial tick failure must record ui.initial_tick_failed diagnostics"
        );
    }

    #[test]
    fn detached_or_hidden_cpu_present_does_not_unlock_persisted_size_until_attached_visible() {
        struct EmptyView;
        impl View for EmptyView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(800.0, 500.0)
            }
        }

        let path = unique_temp_prefs_path("dj03_cpu_detached_hidden_guard");
        std::fs::write(&path, "editor_width = 1000\neditor_height = 625\n")
            .expect("seed existing prefs");
        let bounds = morf::HostBounds::new((400, 300), (1000, 625)).with_max((1600, 1000));

        // 1. Detached CPU present (`has_window == false`) must NOT earn first-visible credit or
        //    unlock `PersistedEditorSize`.
        let mut win_detached =
            NativeWindow::open(ParentWindow::Headless, 1000, 625, "DetachedCpu").expect("win");
        win_detached.set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: false,
            occlusion_bits: 0,
            view_w: 1000,
            view_h: 625,
            layer_w: 1000,
            layer_h: 625,
            drawable_w: 1000,
            drawable_h: 625,
        }));
        let mut editor = PluginEditor::from_bounds("DetachedCpu", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        editor.open_embedded_window(Ok(win_detached), empty_test_ctx());
        let first_shown_detached = match &editor.active {
            Some(ActiveEditor::Embedded(slot)) => {
                slot.with(|h| h.ed.has_shown_first_frame()).unwrap_or(true)
            }
            _ => panic!("expected embedded active editor"),
        };
        assert!(
            !first_shown_detached,
            "detached CPU present must not set first_frame_present_ok_reported"
        );
        assert!(editor.set_size(640, 400));
        assert!(
            editor
                .pending_persisted_size_delay_at(Instant::now())
                .is_none(),
            "host shrink while detached must not schedule prefs write"
        );
        editor.close();
        let disk_after_detached =
            std::fs::read_to_string(&path).expect("read prefs after detached close");
        assert!(
            disk_after_detached.contains("editor_width = 1000")
                && disk_after_detached.contains("editor_height = 625"),
            "closing after detached CPU present must preserve prefs on disk: {disk_after_detached:?}"
        );

        // 2. Hidden attached CPU present (`view_hidden == true`) must ALSO not unlock persistence,
        //    whereas transitioning to attached + visible unlocks persistence cleanly.
        let mut win_hidden =
            NativeWindow::open(ParentWindow::Headless, 1000, 625, "HiddenThenVis").expect("win");
        win_hidden.set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: true,
            has_window: true,
            occlusion_bits: 0x2002,
            view_w: 1000,
            view_h: 625,
            layer_w: 1000,
            layer_h: 625,
            drawable_w: 1000,
            drawable_h: 625,
        }));
        let mut editor2 = PluginEditor::from_bounds("HiddenThenVis", bounds, |_| EmptyView)
            .with_persisted_size_at(&path);
        editor2.open_embedded_window(Ok(win_hidden), empty_test_ctx());
        let (key, mailbox, alive) = match &editor2.active {
            Some(ActiveEditor::Embedded(slot)) => {
                assert!(
                    !slot.with(|h| h.ed.has_shown_first_frame()).unwrap_or(true),
                    "hidden CPU present must not earn FirstFramePresentOk"
                );
                (slot.key, Arc::clone(&slot.mailbox), Arc::clone(&slot.alive))
            }
            _ => panic!("expected embedded active editor"),
        };
        assert!(editor2.set_size(700, 440));
        assert!(
            editor2
                .pending_persisted_size_delay_at(Instant::now())
                .is_none(),
            "resize while view_hidden must not unlock prefs persistence"
        );

        // Now attach & unhide the surface and trigger a visible CPU frame.
        if let Some(ActiveEditor::Embedded(slot)) = &editor2.active {
            let _ = slot.with(|h| {
                h.ed.window_mut().set_headless_visibility_snapshot(Some(
                    morf_os::WindowVisibilitySnapshot {
                        view_hidden: false,
                        has_window: true,
                        occlusion_bits: 0x2002,
                        view_w: 700,
                        view_h: 440,
                        layer_w: 700,
                        layer_h: 440,
                        drawable_w: 700,
                        drawable_h: 440,
                    },
                ));
                h.ed.window_mut().push_event(morf_os::NativeEvent::Expose);
            });
        }
        let _ = pump_embedded_slot_by_key(key, &alive, &mailbox);
        if let Some(ActiveEditor::Embedded(slot)) = &editor2.active {
            assert!(
                slot.with(|h| h.ed.has_shown_first_frame()).unwrap_or(false),
                "attached visible CPU present must earn FirstFramePresentOk"
            );
        }
        assert!(editor2.set_size(1140, 700));
        let due = Instant::now() + PERSISTED_SIZE_DEBOUNCE + Duration::from_millis(1);
        assert!(
            editor2.flush_persisted_size_if_due_at(due),
            "post-visible user resize after attach must persist cleanly"
        );
        editor2.close();
        let disk_after_visible =
            std::fs::read_to_string(&path).expect("read prefs after visible resize");
        assert!(
            disk_after_visible.contains("editor_width = 1140")
                && disk_after_visible.contains("editor_height = 700"),
            "post-visible resize must persist to disk: {disk_after_visible:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn r03_dyn_view_propagates_host_resize_refusal_and_driver_does_not_cache_refused_floor() {
        struct FloorView {
            min_w: f32,
            min_h: f32,
        }
        impl View for FloorView {
            fn host_bounds(&self) -> Option<morf::HostBounds> {
                Some(morf::HostBounds::new((600, 400), (400, 300)).with_max((1200, 800)))
            }
            fn build(&mut self, _ui: &mut Ui) -> El {
                block(self.min_w, self.min_h)
                    .min_w(self.min_w)
                    .min_h(self.min_h)
            }
        }

        let accept_flag = Rc::new(Cell::new(false));
        let requests = Rc::new(RefCell::new(Vec::<(u32, u32)>::new()));
        let accept_cb = Rc::clone(&accept_flag);
        let req_cb = Rc::clone(&requests);
        let mut dyn_view = DynView {
            inner: Box::new(FloorView {
                min_w: 500.0,
                min_h: 350.0,
            }),
            fallback_bounds: None,
            suppress_host_bounds: false,
            host_resize: Some(Box::new(move |w, h| {
                req_cb.borrow_mut().push((w, h));
                accept_cb.get()
            })),
            updates: None,
        };

        // Direct refusal must propagate `false` (previously returned `true` unconditionally).
        assert!(
            !dyn_view.request_resize(640, 420),
            "DynView must propagate host resize refusal (`false`)"
        );
        assert_eq!(requests.borrow().as_slice(), &[(640, 420)]);
        requests.borrow_mut().clear();

        // Through Driver: refused floor auto-grow must not spam every tick while size is unchanged,
        // yet once the host later accepts after a host-size/scale change it must fire and succeed.
        let mut drv = morf::prelude::Driver::new(
            dyn_view,
            Ui::new(morf::Look::StudioDark),
            morf::Size::new(360.0, 240.0),
            1.0,
        );
        assert!(drv.advance(0.016).is_some());
        assert_eq!(requests.borrow().as_slice(), &[(500, 350)]);

        // Repeated frame at the same refused size does not spam the host.
        drv.mark_dirty();
        assert!(drv.advance(0.016).is_some());
        assert_eq!(requests.borrow().len(), 1);

        // Once the host allows resizing and notifies a new size still below floor, the floor
        // request re-fires and is accepted cleanly.
        accept_flag.set(true);
        drv.resize(380.0, 260.0, 1.0);
        assert!(drv.advance(0.016).is_some());
        assert_eq!(requests.borrow().as_slice(), &[(500, 350), (500, 350)]);
    }

    #[test]
    fn shared_params_ref_supports_overlapping_gestures_and_set() {
        use moose_core::local_params::LocalParams;

        let store = Arc::new(M2Store([
            AtomicU64::new(0.0f64.to_bits()),
            AtomicU64::new(0.0f64.to_bits()),
        ]));
        let local = LocalParams::new(store);
        let commits = Arc::new(AtomicUsize::new(0));
        let commits_cb = Arc::clone(&commits);
        let params: Params<M2Param> = Params::local(&local, move || {
            commits_cb.fetch_add(1, Ordering::AcqRel);
        });

        // Two shared references perform overlapping gestures without `&mut Params`.
        let a: &Params<M2Param> = &params;
        let b: &Params<M2Param> = &params;
        a.begin(M2Param::Gain);
        b.begin(M2Param::Mix);
        a.update(M2Param::Gain, 0.75);
        b.update(M2Param::Mix, 0.25);
        assert!(params.has_active_edits());
        a.end(M2Param::Gain);
        assert!(params.has_active_edits(), "Mix gesture is still open");
        assert_eq!(commits.load(Ordering::Acquire), 0);
        b.end(M2Param::Mix);
        assert!(!params.has_active_edits());
        assert_eq!(commits.load(Ordering::Acquire), 1);
        assert!((params.norm(M2Param::Gain) - 0.75).abs() < 1e-9);
        assert!((params.norm(M2Param::Mix) - 0.25).abs() < 1e-9);

        // One-shot set through `&Params`.
        a.set(M2Param::Gain, 0.5);
        assert_eq!(commits.load(Ordering::Acquire), 2);
        assert!((params.norm(M2Param::Gain) - 0.5).abs() < 1e-9);
    }
}
