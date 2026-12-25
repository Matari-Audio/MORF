//! Curves that an editor draws and an audio thread plays.

use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::sync::{Mutex, PoisonError};

use crate::model::CurveModel;

/// `C` curves, and for each a table of `N` numbers. The table is free of locks to read.
pub struct CurveBank<const C: usize, const N: usize> {
    models: Mutex<[CurveModel; C]>,
    table: [Box<[AtomicU32]>; C],
    /// Odd while the table is written, one more step when it is whole again.
    generation: AtomicU32,
    bake: fn(&CurveModel, f32) -> f32,
}

impl<const C: usize, const N: usize> std::fmt::Debug for CurveBank<C, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurveBank")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl<const C: usize, const N: usize> CurveBank<C, N> {
    /// `bake` says what the audio thread is to know of a curve at `0..=1`.
    #[must_use]
    pub fn new(models: [CurveModel; C], bake: fn(&CurveModel, f32) -> f32) -> Self {
        let table = std::array::from_fn(|c| {
            (0..N)
                .map(|i| AtomicU32::new(bake(&models[c], Self::at(i)).to_bits()))
                .collect()
        });
        Self {
            models: Mutex::new(models),
            table,
            generation: AtomicU32::new(0),
            bake,
        }
    }

    fn at(i: usize) -> f32 {
        i as f32 / (N.max(2) - 1) as f32
    }

    /// Changes with every [`Self::set`].
    #[must_use]
    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn models(&self) -> [CurveModel; C] {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set(&self, new: &[CurveModel; C]) {
        let mut models = self.models.lock().unwrap_or_else(PoisonError::into_inner);
        models.clone_from(new);
        self.generation.fetch_add(1, Ordering::Relaxed);
        fence(Ordering::Release);
        for (model, table) in new.iter().zip(&self.table) {
            for (i, slot) in table.iter().enumerate() {
                slot.store((self.bake)(model, Self::at(i)).to_bits(), Ordering::Relaxed);
            }
        }
        self.generation.fetch_add(1, Ordering::Release);
        drop(models);
    }

    /// For the audio thread: takes the tables if they are newer than `seen`, and says which
    /// generation they are. Never waits: `None` in the middle of a write, when `out` may hold
    /// some of both curves until the next call.
    pub fn try_load(&self, seen: Option<u32>, out: &mut [[f32; N]; C]) -> Option<u32> {
        let now = self.generation.load(Ordering::Acquire);
        if now % 2 == 1 || seen == Some(now) {
            return None;
        }
        for (out, table) in out.iter_mut().zip(&self.table) {
            for (out, slot) in out.iter_mut().zip(table) {
                *out = f32::from_bits(slot.load(Ordering::Relaxed));
            }
        }
        fence(Ordering::Acquire);
        (self.generation.load(Ordering::Relaxed) == now).then_some(now)
    }
}
