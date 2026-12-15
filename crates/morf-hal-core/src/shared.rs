//! Process-local (per-DLL) reference-counted GPU device/context sharing registry.
//!
//! Used by native GPU backends (`morf-hal-metal`, `morf-hal-d3d11`, etc.) to share a single
//! OS GPU device/queue across multiple open plugin editor instances without leaking after the
//! last editor closes.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// Process-local (per-DLL) reference-counted registry sharing one GPU device/queue across
/// multiple open plugin editor instances without leaking after the last instance closes.
///
/// Tracks a monotonically increasing creation `epoch()` for diagnostics and stress gates.
#[derive(Debug)]
pub struct SharedDeviceRegistry<T> {
    slot: Mutex<Option<Weak<T>>>,
    epoch: AtomicU64,
}

/// Alias for [`SharedDeviceRegistry`] emphasizing pooled shared GPU device/context ownership.
pub type SharedGpuPool<T> = SharedDeviceRegistry<T>;

impl<T> Default for SharedDeviceRegistry<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SharedDeviceRegistry<T> {
    /// Creates an empty registry with initial `epoch() == 0`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            epoch: AtomicU64::new(0),
        }
    }

    /// Returns the currently live shared handle or initializes a new one under the registry lock.
    pub fn acquire<E>(&self, init: impl FnOnce() -> Result<T, E>) -> Result<Arc<T>, E> {
        self.acquire_if(|_| true, init)
    }

    /// Returns the currently live shared handle if `reuse(&existing)` holds, otherwise initializes
    /// a new instance under the registry lock, stores it as the active weak slot, and increments
    /// [`Self::epoch`].
    pub fn acquire_if<E>(
        &self,
        reuse: impl FnOnce(&T) -> bool,
        init: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref().and_then(Weak::upgrade)
            && reuse(&existing)
        {
            return Ok(existing);
        }
        let created = Arc::new(init()?);
        *guard = Some(Arc::downgrade(&created));
        self.epoch.fetch_add(1, Ordering::AcqRel);
        Ok(created)
    }

    /// Evicts `handle` from reuse (e.g. after device loss) while letting any other live holders
    /// keep their `Arc<T>` alive until they drop.
    pub fn invalidate(&self, handle: &Arc<T>) {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .as_ref()
            .is_some_and(|w| w.ptr_eq(&Arc::downgrade(handle)))
        {
            *guard = None;
        }
    }

    /// Strong reference count of the currently registered live instance (`0` if none is alive).
    #[must_use]
    pub fn live_count(&self) -> usize {
        let guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map_or(0, Weak::strong_count)
    }

    /// Returns `true` when at least one strong handle to the currently registered instance is alive.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.live_count() > 0
    }

    /// Monotonically increasing count of shared instances created by this registry (`0` before first init).
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    #[test]
    fn shares_instances_tracks_epoch_invalidates_and_cleans_up_on_last_drop() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        struct DummyDev(usize);
        impl Drop for DummyDev {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::SeqCst);
            }
        }

        let reg: SharedGpuPool<DummyDev> = SharedDeviceRegistry::new();
        assert_eq!(reg.epoch(), 0);
        assert!(!reg.is_alive());
        assert_eq!(reg.live_count(), 0);

        // Failed init must not populate the slot or advance epoch.
        assert!(reg.acquire::<&str>(|| Err("init failed")).is_err());
        assert_eq!(reg.epoch(), 0);
        assert!(!reg.is_alive());

        let inits = AtomicUsize::new(0);
        let a = reg
            .acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("a");
        let b = reg
            .acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("b");
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.0, 0);
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(reg.epoch(), 1);
        assert!(reg.is_alive());
        assert_eq!(reg.live_count(), 2);

        // Invalidation evicts the lost device for future acquires without dropping while `b` holds it.
        reg.invalidate(&a);
        assert_eq!(reg.live_count(), 0);
        assert!(!reg.is_alive());
        assert_eq!(reg.epoch(), 1);

        let c = reg
            .acquire::<()>(|| Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))))
            .expect("c");
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.0, 1);
        assert_eq!(reg.epoch(), 2);
        assert!(reg.is_alive());
        assert_eq!(reg.live_count(), 1);
        assert_eq!(DROPS.load(Ordering::SeqCst), 0);

        // Predicate rejection in `acquire_if` creates a fresh epoch without dropping `c`.
        let d = reg
            .acquire_if::<()>(
                |dev| dev.0 != 1,
                || Ok(DummyDev(inits.fetch_add(1, Ordering::SeqCst))),
            )
            .expect("d");
        assert!(!Arc::ptr_eq(&c, &d));
        assert_eq!(d.0, 2);
        assert_eq!(reg.epoch(), 3);
        assert_eq!(reg.live_count(), 1);

        // Invalidating an already-superseded handle must not evict `d`.
        reg.invalidate(&c);
        assert!(reg.is_alive());
        assert_eq!(reg.live_count(), 1);

        drop(a);
        assert_eq!(DROPS.load(Ordering::SeqCst), 0);
        drop(b);
        assert_eq!(DROPS.load(Ordering::SeqCst), 1);
        drop(c);
        assert_eq!(DROPS.load(Ordering::SeqCst), 2);
        drop(d);
        assert_eq!(DROPS.load(Ordering::SeqCst), 3);
        assert!(!reg.is_alive());
        assert_eq!(reg.live_count(), 0);
        assert_eq!(reg.epoch(), 3);
    }

    #[test]
    fn concurrent_acquire_initializes_once() {
        let reg = Arc::new(SharedDeviceRegistry::<usize>::new());
        let inits = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let r = Arc::clone(&reg);
            let i = Arc::clone(&inits);
            handles.push(std::thread::spawn(move || {
                r.acquire::<()>(|| Ok(i.fetch_add(1, Ordering::SeqCst)))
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
        assert_eq!(reg.epoch(), 1);
        assert_eq!(reg.live_count(), 8);
        drop(arcs);
        assert!(!reg.is_alive());
        assert_eq!(reg.live_count(), 0);
    }
}
