//! Process-local (per-DLL) reference-counted GPU device/context sharing registry.
//!
//! Used by all native GPU backends (`morf-hal-native` Vulkan, `morf-hal-metal` Metal, and
//! `morf-hal-d3d11` Direct3D 11) to share OS GPU devices/queues across multiple open plugin
//! editor instances without leaking after the last editor closes, while guaranteeing that every
//! rejected, superseded, invalidated, or unwound `Arc<T>` is dropped strictly outside all
//! internal locks.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak};
use std::time::Duration;

use crate::ffi::FfiError;

/// Builds the built-in pipelines of one shared device. It blocks for as long as the driver
/// compiles, so call it on a worker thread. It keeps the device alive until it returns.
pub type CoreWarmer = Box<dyn FnOnce() -> Result<(), FfiError> + Send>;

static WARM_DELAY_MS: AtomicU64 = AtomicU64::new(0);

/// Tracks whether a shared device has built every built-in pipeline.
///
/// Callers that arrive while another thread builds wait for that build instead of repeating it.
#[derive(Debug, Default)]
pub struct CoreWarm {
    done: AtomicBool,
    running: Mutex<()>,
}

impl CoreWarm {
    /// Creates the state of a device that has built nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            done: AtomicBool::new(false),
            running: Mutex::new(()),
        }
    }

    /// Whether a build has ended. A failed build counts: the frame that needs the pipeline
    /// reports the error.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire) || self.running.is_poisoned()
    }

    /// Reserve an idle device for teardown without waiting for a compile.
    /// Keep the guard until flushing ends so a new worker cannot race the flush.
    pub fn try_idle(&self) -> Option<MutexGuard<'_, ()>> {
        match self.running.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Runs `build` once for the device. Later callers return when the first build ends.
    pub fn run(&self, build: impl FnOnce() -> Result<(), FfiError>) -> Result<(), FfiError> {
        let _running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_done() {
            return Ok(());
        }
        let delay = WARM_DELAY_MS.load(Ordering::Relaxed);
        if delay != 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        let built = build();
        self.done.store(true, Ordering::Release);
        built
    }

    /// Adds `delay` to every later build, to stand in for a slow driver in tests.
    #[doc(hidden)]
    pub fn set_test_delay(delay: Duration) {
        let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        WARM_DELAY_MS.store(ms, Ordering::Relaxed);
    }
}

/// Process-local (per-DLL) reference-counted registry sharing GPU devices/contexts across
/// multiple open plugin editor instances without leaking after the last instance closes.
///
/// Keyed by `K` (defaulting to `()` for single-slot registries), supporting multi-adapter
/// isolation such as physical device registry IDs or adapter configuration tuples.
///
/// # Locking & Drop Invariant
///
/// Short-lived table reads and weak-slot updates hold `slots` only for lookup and weak
/// insertion/eviction — never across `reuse`, `init`, or `T::drop`. Cold-start creation is
/// serialized by a separate `init_lock` so concurrent callers for the same key share a single
/// freshly created GPU device while fast-path hits on other live keys remain unblocked.
/// Every rejected, superseded, invalidated, or unwound `Arc<T>` drops strictly **after**
/// releasing both locks, so `T::drop` may safely perform disk I/O (such as flushing pipeline
/// caches) or re-enter any method on this registry without stalling or deadlocking.
///
/// # Callback Locking Rules
///
/// - [`Self::has_live_matching`] invokes its key predicate while holding `slots`; the predicate
///   must be fast and must not re-enter the same registry.
/// - On the fast path, `reuse` runs with no internal locks held. On the slow-path double-check,
///   `reuse` and `init` run while holding `init_lock` (never `slots`); callbacks must not
///   recursively cold-acquire (`acquire` / `acquire_if` / `acquire_or_init`) the same registry.
#[derive(Debug)]
pub struct SharedDeviceRegistry<T, K = ()> {
    slots: Mutex<Vec<(K, Weak<T>)>>,
    init_lock: Mutex<()>,
}

impl<T, K> Default for SharedDeviceRegistry<T, K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, K> SharedDeviceRegistry<T, K> {
    /// Creates an empty registry.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: Mutex::new(Vec::new()),
            init_lock: Mutex::new(()),
        }
    }

    #[inline]
    fn lock_slots(&self) -> MutexGuard<'_, Vec<(K, Weak<T>)>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[inline]
    fn lock_init(&self) -> MutexGuard<'_, ()> {
        self.init_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Evicts `handle` from whichever key currently references it (e.g. after device loss) and
    /// prunes expired weak entries without upgrading or dropping any `Arc<T>` under lock.
    pub fn invalidate_handle(&self, handle: &Arc<T>) {
        let target = Arc::downgrade(handle);
        let mut guard = self.lock_slots();
        guard.retain(|(_, weak)| weak.strong_count() > 0 && !weak.ptr_eq(&target));
    }

    /// Number of distinct keys currently backed by at least one live `Arc<T>`.
    #[must_use]
    pub fn live_entry_count(&self) -> usize {
        self.lock_slots()
            .iter()
            .filter(|(_, weak)| weak.strong_count() > 0)
            .count()
    }

    /// Total number of weak slot entries currently tracked (including expired entries not yet
    /// pruned by a subsequent lookup, acquire, or invalidation).
    #[must_use]
    pub fn tracked_entry_count(&self) -> usize {
        self.lock_slots().len()
    }

    /// Returns `true` when at least one live entry matches `predicate`, pruning expired entries.
    ///
    /// Runs `predicate` while holding `slots`; `predicate` must not re-enter this registry.
    #[must_use]
    pub fn has_live_matching(&self, mut predicate: impl FnMut(&K) -> bool) -> bool {
        let mut guard = self.lock_slots();
        guard.retain(|(_, weak)| weak.strong_count() > 0);
        guard
            .iter()
            .any(|(k, weak)| weak.strong_count() > 0 && predicate(k))
    }
}

impl<T, K: PartialEq> SharedDeviceRegistry<T, K> {
    fn upgrade_key(&self, key: &K) -> Option<Arc<T>> {
        let mut guard = self.lock_slots();
        guard.retain(|(_, weak)| weak.strong_count() > 0);
        guard
            .iter()
            .find(|(slot_key, _)| slot_key == key)
            .and_then(|(_, weak)| weak.upgrade())
    }

    /// Returns the currently live shared handle for `key` if `reuse(&existing)` holds.
    ///
    /// If an existing handle fails `reuse`, it is evicted from `key` and dropped strictly after
    /// releasing all internal locks.
    pub fn get_if(&self, key: &K, mut reuse: impl FnMut(&T) -> bool) -> Option<Arc<T>> {
        let existing = self.upgrade_key(key)?;
        if reuse(&existing) {
            return Some(existing);
        }
        self.invalidate(key, &existing);
        drop(existing);
        None
    }

    /// Returns the currently live shared handle for `key`, or initializes and registers a new one.
    pub fn acquire<E>(&self, key: K, init: impl FnOnce() -> Result<T, E>) -> Result<Arc<T>, E> {
        self.acquire_if(key, |_| true, init)
    }

    /// Returns the currently live shared handle for `key` if `reuse(&existing)` holds, otherwise
    /// initializes a new instance and stores its weak reference under `key`.
    pub fn acquire_if<E>(
        &self,
        key: K,
        reuse: impl FnMut(&T) -> bool,
        init: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        self.acquire_or_init(key, reuse, init).map(|(arc, _)| arc)
    }

    /// Same as [`Self::acquire_if`], also returning whether the returned handle was freshly
    /// constructed (`true`) or reused from an existing live entry (`false`).
    pub fn acquire_or_init<E>(
        &self,
        key: K,
        mut reuse: impl FnMut(&T) -> bool,
        init: impl FnOnce() -> Result<T, E>,
    ) -> Result<(Arc<T>, bool), E> {
        if let Some(existing) = self.upgrade_key(&key) {
            if reuse(&existing) {
                return Ok((existing, false));
            }
            self.invalidate(&key, &existing);
            drop(existing);
        }

        // Declare both `retired` and `created` BEFORE `_init_guard` so Rust's reverse
        // declaration-order drops release `init_lock` BEFORE either `Arc<T>` can drop — even if
        // `reuse`, `init`, or `K::eq` during slot publication returns `Err` or unwinds.
        let mut retired: Option<Arc<T>> = None;
        let mut created: Option<Arc<T>> = None;
        let result = {
            let _init_guard = self.lock_init();

            if let Some(existing) = self.upgrade_key(&key) {
                let existing = retired.insert(existing);
                if reuse(existing) {
                    if let Some(reusable) = retired.take() {
                        return Ok((reusable, false));
                    }
                } else {
                    self.invalidate(&key, existing);
                }
            }

            match init() {
                Ok(value) => {
                    let arc = created.insert(Arc::new(value));
                    let weak = Arc::downgrade(arc);
                    {
                        let mut guard = self.lock_slots();
                        guard.retain(|(_, w)| w.strong_count() > 0);
                        if let Some(entry) = guard.iter_mut().find(|(k, _)| *k == key) {
                            entry.1 = weak;
                        } else {
                            guard.push((key, weak));
                        }
                    }
                    Ok(())
                }
                Err(err) => Err(err),
            }
        };
        drop(retired);
        result?;
        Ok((created.expect("created populated on Ok"), true))
    }

    /// Evicts `handle` from `key` (e.g. after device loss) without affecting other keys or newer
    /// epochs for the same `key`, and prunes expired weak entries.
    pub fn invalidate(&self, key: &K, handle: &Arc<T>) {
        let target = Arc::downgrade(handle);
        let mut guard = self.lock_slots();
        guard.retain(|(slot_key, weak)| {
            weak.strong_count() > 0 && !(slot_key == key && weak.ptr_eq(&target))
        });
    }

    /// Strong reference count of the currently registered live instance for `key` (`0` if none).
    #[must_use]
    pub fn live_count(&self, key: &K) -> usize {
        self.lock_slots()
            .iter()
            .find(|(slot_key, weak)| slot_key == key && weak.strong_count() > 0)
            .map_or(0, |(_, weak)| weak.strong_count())
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SharedDeviceRegistry<usize, u64>>();
    assert_send_sync::<SharedDeviceRegistry<usize>>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Barrier;

    #[test]
    fn shares_instances_invalidates_and_cleans_up_on_last_drop() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        struct DummyDev(usize);
        impl Drop for DummyDev {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::SeqCst);
            }
        }

        let reg: SharedDeviceRegistry<DummyDev> = SharedDeviceRegistry::new();
        assert_eq!(reg.live_count(&()), 0);

        // Failed init must not populate the slot.
        assert!(reg.acquire::<&str>((), || Err("init failed")).is_err());
        assert_eq!(reg.live_count(&()), 0);

        let inits = AtomicUsize::new(0);
        let a = reg
            .acquire::<()>((), || Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("a");
        let b = reg
            .acquire::<()>((), || Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("b");
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.0, 0);
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(reg.live_count(&()), 2);

        // Invalidation evicts the lost device for future acquires without dropping while `b` holds it.
        reg.invalidate(&(), &a);
        assert_eq!(reg.live_count(&()), 0);

        let c = reg
            .acquire::<()>((), || Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("c");
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.0, 1);
        assert_eq!(reg.live_count(&()), 1);
        assert_eq!(DROPS.load(Ordering::SeqCst), 0);

        // Predicate rejection in `acquire_if` creates a fresh instance without dropping `c`.
        let d = reg
            .acquire_if::<()>(
                (),
                |dev| dev.0 != 1,
                || Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))),
            )
            .expect("d");
        assert!(!Arc::ptr_eq(&c, &d));
        assert_eq!(d.0, 2);
        assert_eq!(reg.live_count(&()), 1);

        // Invalidating an already-superseded handle must not evict `d`.
        reg.invalidate(&(), &c);
        assert_eq!(reg.live_count(&()), 1);

        drop(a);
        assert_eq!(DROPS.load(Ordering::SeqCst), 0);
        drop(b);
        assert_eq!(DROPS.load(Ordering::SeqCst), 1);
        drop(c);
        assert_eq!(DROPS.load(Ordering::SeqCst), 2);
        drop(d);
        assert_eq!(DROPS.load(Ordering::SeqCst), 3);
        assert_eq!(reg.live_count(&()), 0);
    }

    #[test]
    fn concurrent_acquire_initializes_once() {
        let reg = Arc::new(SharedDeviceRegistry::<usize>::new());
        let inits = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let r = Arc::clone(&reg);
            let i = Arc::clone(&inits);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                r.acquire::<()>((), || Ok(i.fetch_add(1, Ordering::SeqCst)))
                    .expect("acquire")
            }));
        }
        let arcs: Vec<Arc<usize>> = handles
            .into_iter()
            .map(|h| h.join().expect("join"))
            .collect();
        for a in &arcs[1..] {
            assert!(Arc::ptr_eq(&arcs[0], a));
        }
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(reg.live_count(&()), 8);
        drop(arcs);
        assert_eq!(reg.live_count(&()), 0);
    }

    #[test]
    fn reentrant_drop_never_deadlocks_on_rejection_replacement_or_invalidation() {
        struct ReentrantDev {
            id: usize,
            healthy: AtomicBool,
            reg: Weak<SharedDeviceRegistry<Self, u64>>,
            reenter_key: Option<u64>,
            stash: Arc<Mutex<Option<Arc<Self>>>>,
            drops: Arc<AtomicUsize>,
        }

        impl Drop for ReentrantDev {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
                if let Some(reg) = self.reg.upgrade() {
                    // Both internal locks MUST be unlocked when `Drop` runs.
                    assert!(
                        reg.slots.try_lock().is_ok(),
                        "slots mutex must never be held during Drop (dev {})",
                        self.id
                    );
                    assert!(
                        reg.init_lock.try_lock().is_ok(),
                        "init_lock mutex must never be held during Drop (dev {})",
                        self.id
                    );
                    let _ = reg.live_entry_count();
                    let _ = reg.live_count(&1);
                    if let Some(key) = self.reenter_key {
                        // Re-enter the SAME registry with `acquire` during Drop!
                        let inserted = reg
                            .acquire::<()>(key, || {
                                Ok(ReentrantDev {
                                    id: self.id * 100,
                                    healthy: AtomicBool::new(false),
                                    reg: Weak::clone(&self.reg),
                                    reenter_key: None,
                                    stash: Arc::clone(&self.stash),
                                    drops: Arc::clone(&self.drops),
                                })
                            })
                            .expect("re-entrant acquire inside Drop");
                        *self.stash.lock().expect("stash") = Some(inserted);
                    }
                }
            }
        }

        let reg = Arc::new(SharedDeviceRegistry::<ReentrantDev, u64>::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let stash = Arc::new(Mutex::new(None));

        // 1. Seed key 1 with `dev1` whose Drop re-enters `acquire(1, ...)` and installs an
        //    unhealthy `dev100` on key 1. Then `acquire_if(1, ...)` rejects `dev1` on the fast
        //    path (triggering `dev1::drop` outside locks), hits `dev100` on the slow-path
        //    double-check, rejects `dev100` (deferring `dev100::drop` until AFTER `init_lock`
        //    releases), and creates healthy `dev2`.
        let dev1 = reg
            .acquire::<()>(1, || {
                Ok(ReentrantDev {
                    id: 1,
                    healthy: AtomicBool::new(false),
                    reg: Arc::downgrade(&reg),
                    reenter_key: Some(1),
                    stash: Arc::clone(&stash),
                    drops: Arc::clone(&drops),
                })
            })
            .expect("dev1");

        let external = Mutex::new(Some(dev1));
        let dev2 = reg
            .acquire_if::<()>(
                1,
                |dev| {
                    if dev.id == 1 {
                        drop(external.lock().expect("external").take());
                    } else if dev.id == 100 {
                        drop(stash.lock().expect("stash").take());
                    }
                    dev.healthy.load(Ordering::Acquire)
                },
                || {
                    Ok(ReentrantDev {
                        id: 2,
                        healthy: AtomicBool::new(true),
                        reg: Arc::downgrade(&reg),
                        reenter_key: Some(99),
                        stash: Arc::clone(&stash),
                        drops: Arc::clone(&drops),
                    })
                },
            )
            .expect("dev2");

        assert_eq!(dev2.id, 2);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            2,
            "both fast-path rejected dev1 and slow-path rejected dev100 must drop outside locks"
        );
        assert_eq!(reg.live_count(&1), 1);

        // 2. `get_if` rejection also drops the final strong ref strictly outside all locks.
        dev2.healthy.store(false, Ordering::Release);
        let holder2 = Mutex::new(Some(dev2));
        let got = reg.get_if(&1, |dev| {
            drop(holder2.lock().expect("holder2").take());
            dev.healthy.load(Ordering::Acquire)
        });
        assert!(got.is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 3);
        let dev200 = stash.lock().expect("stash").take().expect("dev200");
        assert_eq!(dev200.id, 200);
        assert_eq!(reg.live_count(&99), 1);

        // 3. `invalidate` never drops under lock; last external drop re-enters cleanly.
        reg.invalidate(&99, &dev200);
        assert_eq!(reg.live_count(&99), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 3);
        drop(dev200);
        assert_eq!(drops.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn k_eq_panic_during_publication_drops_created_outside_all_locks() {
        struct PanickingKey {
            id: u64,
            panic_on_eq: Arc<AtomicBool>,
        }

        impl PartialEq for PanickingKey {
            fn eq(&self, other: &Self) -> bool {
                if self.panic_on_eq.load(Ordering::Acquire)
                    || other.panic_on_eq.load(Ordering::Acquire)
                {
                    panic!("simulated K::eq panic during slot publication");
                }
                self.id == other.id
            }
        }

        struct UnwindDev {
            id: usize,
            reg: Weak<SharedDeviceRegistry<Self, PanickingKey>>,
            panic_on_eq: Arc<AtomicBool>,
            drops: Arc<AtomicUsize>,
        }

        impl Drop for UnwindDev {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
                if let Some(reg) = self.reg.upgrade() {
                    // `slots` and `init_lock` are poisoned by the unwind, so `try_lock` returns
                    // `Err(TryLockError::Poisoned(_))` (NEVER `WouldBlock`!). Re-entering `reg`
                    // proves neither mutex is held while `created` unwinds.
                    assert!(
                        !matches!(
                            reg.slots.try_lock(),
                            Err(std::sync::TryLockError::WouldBlock)
                        ),
                        "slots mutex must NOT be held while unwinding created dev {}",
                        self.id
                    );
                    assert!(
                        !matches!(
                            reg.init_lock.try_lock(),
                            Err(std::sync::TryLockError::WouldBlock)
                        ),
                        "init_lock mutex must NOT be held while unwinding created dev {}",
                        self.id
                    );
                    // Clear the panic switch and re-enter the SAME registry with a cold `acquire`.
                    self.panic_on_eq.store(false, Ordering::Release);
                    let side = reg
                        .acquire::<()>(
                            PanickingKey {
                                id: 3,
                                panic_on_eq: Arc::clone(&self.panic_on_eq),
                            },
                            || {
                                Ok(UnwindDev {
                                    id: 300,
                                    reg: Weak::new(),
                                    panic_on_eq: Arc::clone(&self.panic_on_eq),
                                    drops: Arc::clone(&self.drops),
                                })
                            },
                        )
                        .expect("re-entrant acquire during unwind Drop must not deadlock");
                    assert_eq!(side.id, 300);
                }
            }
        }

        let reg = Arc::new(SharedDeviceRegistry::<UnwindDev, PanickingKey>::new());
        let panic_on_eq = Arc::new(AtomicBool::new(false));
        let drops = Arc::new(AtomicUsize::new(0));

        // Seed key 1 so `guard.iter_mut().find(|(k, _)| *k == key)` calls `PartialEq::eq`
        // while publishing key 2.
        let dev1 = reg
            .acquire::<()>(
                PanickingKey {
                    id: 1,
                    panic_on_eq: Arc::clone(&panic_on_eq),
                },
                || {
                    Ok(UnwindDev {
                        id: 1,
                        reg: Weak::new(),
                        panic_on_eq: Arc::clone(&panic_on_eq),
                        drops: Arc::clone(&drops),
                    })
                },
            )
            .expect("dev1");

        let panic_flag_for_init = Arc::clone(&panic_on_eq);
        let reg_for_unwind = Arc::clone(&reg);
        let drops_for_init = Arc::clone(&drops);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _ = reg_for_unwind.acquire::<()>(
                PanickingKey {
                    id: 2,
                    panic_on_eq: Arc::clone(&panic_flag_for_init),
                },
                || {
                    // Arm `K::eq` panic right after `init()` runs, so publication hits `K::eq`.
                    panic_flag_for_init.store(true, Ordering::Release);
                    Ok(UnwindDev {
                        id: 2,
                        reg: Arc::downgrade(&reg_for_unwind),
                        panic_on_eq: Arc::clone(&panic_flag_for_init),
                        drops: Arc::clone(&drops_for_init),
                    })
                },
            );
        }));
        assert!(res.is_err(), "K::eq panic must unwind out of acquire");
        // Both unwound dev2 and temporary re-entrant dev300 dropped cleanly outside all locks.
        assert_eq!(drops.load(Ordering::SeqCst), 2);

        // Registry remains healthy and recovers from poison for subsequent acquires.
        let dev2_retry = reg
            .acquire::<()>(
                PanickingKey {
                    id: 2,
                    panic_on_eq: Arc::clone(&panic_on_eq),
                },
                || {
                    Ok(UnwindDev {
                        id: 22,
                        reg: Weak::new(),
                        panic_on_eq: Arc::clone(&panic_on_eq),
                        drops: Arc::clone(&drops),
                    })
                },
            )
            .expect("recovery acquire after K::eq unwind");
        assert_eq!(dev2_retry.id, 22);
        drop(dev1);
        drop(dev2_retry);
        assert_eq!(drops.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn two_key_isolation_and_stale_pruning() {
        let reg: SharedDeviceRegistry<u64, u64> = SharedDeviceRegistry::new();
        let a1 = reg.acquire::<()>(1, || Ok(101)).expect("a1");
        let a2 = reg.acquire::<()>(1, || Ok(999)).expect("a2");
        let b1 = reg.acquire::<()>(2, || Ok(202)).expect("b1");
        let b2 = reg.acquire::<()>(2, || Ok(888)).expect("b2");

        assert!(Arc::ptr_eq(&a1, &a2));
        assert!(Arc::ptr_eq(&b1, &b2));
        assert!(!Arc::ptr_eq(&a1, &b1));
        assert_eq!(*a1, 101);
        assert_eq!(*b1, 202);
        assert_eq!(reg.live_count(&1), 2);
        assert_eq!(reg.live_count(&2), 2);
        assert_eq!(reg.live_entry_count(), 2);
        assert_eq!(reg.tracked_entry_count(), 2);

        // Invalidating key 1 must not touch key 2.
        reg.invalidate(&1, &a1);
        assert_eq!(reg.live_count(&1), 0);
        assert_eq!(reg.live_count(&2), 2);
        assert_eq!(reg.live_entry_count(), 1);
        assert!(reg.has_live_matching(|&k| k == 2));
        assert!(!reg.has_live_matching(|&k| k == 1));

        // Dropping key 2's handles leaves an expired weak entry until pruned by next op.
        drop(a1);
        drop(a2);
        drop(b1);
        drop(b2);
        assert_eq!(reg.live_entry_count(), 0);
        assert_eq!(reg.tracked_entry_count(), 1);

        let c = reg.acquire::<()>(3, || Ok(303)).expect("c");
        assert_eq!(reg.live_entry_count(), 1);
        assert_eq!(
            reg.tracked_entry_count(),
            1,
            "expired weak entry for key 2 must be pruned on acquire"
        );
        reg.invalidate_handle(&c);
        assert_eq!(reg.live_entry_count(), 0);
        assert_eq!(reg.tracked_entry_count(), 0);
        drop(c);
    }

    #[test]
    fn concurrent_same_key_race_and_live_other_key_unblocked_during_init() {
        let reg = Arc::new(SharedDeviceRegistry::<usize, u64>::new());
        let live_key2 = reg.acquire::<()>(2, || Ok(200)).expect("key2");

        // Block key 1 inside `init()` and prove fast-path access to already-live key 2 does NOT
        // block on key 1's construction.
        let entered_init = Arc::new(Barrier::new(2));
        let release_init = Arc::new(Barrier::new(2));
        let inits = Arc::new(AtomicUsize::new(0));

        let r1 = Arc::clone(&reg);
        let entered = Arc::clone(&entered_init);
        let release = Arc::clone(&release_init);
        let inits1 = Arc::clone(&inits);
        let t1 = std::thread::spawn(move || {
            r1.acquire_or_init::<()>(
                1,
                |_| true,
                || {
                    entered.wait();
                    release.wait();
                    Ok(inits1.fetch_add(1, Ordering::SeqCst) + 1)
                },
            )
            .expect("t1")
        });

        // Wait until t1 is inside `init()` (holding `init_lock`, NOT `slots`).
        entered_init.wait();

        // Key 2 fast-path acquire + `get_if` + `live_count` must complete immediately.
        let (reused_key2, fresh2) = reg
            .acquire_or_init::<()>(2, |_| true, || panic!("key 2 must hit fast path"))
            .expect("key2 fast path");
        assert!(!fresh2);
        assert!(Arc::ptr_eq(&live_key2, &reused_key2));
        assert_eq!(reg.live_count(&2), 2);
        assert!(reg.get_if(&2, |&v| v == 200).is_some());

        // Spawn a second thread racing on key 1 while t1 is still constructing.
        let r2 = Arc::clone(&reg);
        let inits2 = Arc::clone(&inits);
        let t2 = std::thread::spawn(move || {
            r2.acquire_or_init::<()>(
                1,
                |_| true,
                || Ok(inits2.fetch_add(1, Ordering::SeqCst) + 1),
            )
            .expect("t2")
        });

        // Let t1 finish `init()`.
        release_init.wait();

        let (a1, fresh1) = t1.join().expect("join t1");
        let (a2, fresh_t2) = t2.join().expect("join t2");
        assert!(Arc::ptr_eq(&a1, &a2));
        assert!(fresh1 ^ fresh_t2, "exactly one racer must construct");
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(*a1, 1);

        drop(reused_key2);
        drop(live_key2);
        drop(a1);
        drop(a2);
        assert_eq!(reg.live_entry_count(), 0);
    }

    #[test]
    fn poisoned_init_recovers_for_future_acquires() {
        let reg = SharedDeviceRegistry::<usize, u64>::new();
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = reg.acquire::<()>(1, || panic!("simulated driver init panic"));
        }));
        assert!(panic_res.is_err());
        assert_eq!(reg.live_entry_count(), 0);

        let recovered = reg
            .acquire::<()>(1, || Ok(42))
            .expect("registry must recover after init panic");
        assert_eq!(*recovered, 42);
        assert_eq!(reg.live_count(&1), 1);
    }
}
