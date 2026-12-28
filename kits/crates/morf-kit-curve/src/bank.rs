//! Curves that an editor draws and an audio thread plays.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Mutex, PoisonError};

use crate::model::CurveModel;

const NO_READER: usize = 3;
const SLOT_COUNT: usize = 3;

struct BankState<const C: usize> {
    models: [CurveModel; C],
    active_slot: usize,
    generation: u32,
}

/// `C` curves, and for each a table of `N` numbers. Wait-free and tear-free for the audio thread
/// via three atomic slots.
pub struct CurveBank<const C: usize, const N: usize> {
    state: Mutex<BankState<C>>,
    slots: [[Box<[AtomicU32]>; C]; SLOT_COUNT],
    /// Packs `(u64::from(gen) << 2) | (active_slot as u64)`.
    published: AtomicU64,
    /// Slot index `0..3` currently being copied by the reader, or [`NO_READER`] when idle.
    reading: AtomicUsize,
    bake: fn(&CurveModel, f32) -> f32,
}

impl<const C: usize, const N: usize> std::fmt::Debug for CurveBank<C, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurveBank")
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

impl<const C: usize, const N: usize> CurveBank<C, N> {
    /// `bake` says what the audio thread is to know of a curve at `0..=1`.
    #[must_use]
    pub fn new(models: [CurveModel; C], bake: fn(&CurveModel, f32) -> f32) -> Self {
        let slots = std::array::from_fn(|s| {
            std::array::from_fn(|c| {
                (0..N)
                    .map(|i| {
                        let v = if s == 0 {
                            bake(&models[c], Self::at(i))
                        } else {
                            0.0
                        };
                        AtomicU32::new(v.to_bits())
                    })
                    .collect()
            })
        });
        Self {
            state: Mutex::new(BankState {
                models,
                active_slot: 0,
                generation: 0,
            }),
            slots,
            published: AtomicU64::new(0),
            reading: AtomicUsize::new(NO_READER),
            bake,
        }
    }

    fn at(i: usize) -> f32 {
        i as f32 / (N.max(2) - 1) as f32
    }

    /// Changes with every [`Self::set`].
    #[must_use]
    pub fn generation(&self) -> u32 {
        (self.published.load(Ordering::Acquire) >> 2) as u32
    }

    #[must_use]
    pub fn models(&self) -> [CurveModel; C] {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .models
            .clone()
    }

    pub fn set(&self, new: &[CurveModel; C]) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.models.clone_from(new);
        let reading = self.reading.load(Ordering::SeqCst);
        let next_slot = (0..SLOT_COUNT)
            .find(|&s| s != state.active_slot && s != reading)
            .unwrap_or((state.active_slot + 1) % SLOT_COUNT);
        for (model, table) in new.iter().zip(&self.slots[next_slot]) {
            for (i, slot) in table.iter().enumerate() {
                slot.store((self.bake)(model, Self::at(i)).to_bits(), Ordering::Relaxed);
            }
        }
        state.generation = state.generation.wrapping_add(1);
        state.active_slot = next_slot;
        let packed = (u64::from(state.generation) << 2) | (next_slot as u64);
        self.published.store(packed, Ordering::SeqCst);
        drop(state);
    }

    /// For the audio thread: takes the tables if they are newer than `seen`, and says which
    /// generation they are. Never waits and never leaves `out` partially updated or torn.
    pub fn try_load(&self, seen: Option<u32>, out: &mut [[f32; N]; C]) -> Option<u32> {
        for _ in 0..3 {
            let pub1 = self.published.load(Ordering::SeqCst);
            let generation = (pub1 >> 2) as u32;
            if seen == Some(generation) {
                return None;
            }
            let slot = (pub1 & 3) as usize;
            if slot >= SLOT_COUNT {
                return None;
            }
            self.reading.store(slot, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            let pub2 = self.published.load(Ordering::SeqCst);
            if pub2 == pub1 {
                for (dst, table) in out.iter_mut().zip(&self.slots[slot]) {
                    for (dst_item, cell) in dst.iter_mut().zip(table) {
                        *dst_item = f32::from_bits(cell.load(Ordering::Relaxed));
                    }
                }
                self.reading.store(NO_READER, Ordering::Release);
                return Some(generation);
            }
            self.reading.store(NO_READER, Ordering::Release);
        }
        self.reading.store(NO_READER, Ordering::Release);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CurveConstraints, Knot, SegmentMode};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::thread;

    fn flat_curve(y: f32) -> CurveModel {
        CurveModel::new(
            vec![
                Knot::new(0.0, y, SegmentMode::Linear),
                Knot::new(1.0, y, SegmentMode::Linear),
            ],
            CurveConstraints::default(),
        )
    }

    #[test]
    fn concurrent_set_and_try_load_never_tears() {
        let a = [flat_curve(0.25), flat_curve(0.75)];
        let b = [flat_curve(0.90), flat_curve(0.10)];
        let bank = Arc::new(CurveBank::<2, 257>::new(a.clone(), CurveModel::eval));
        let done = Arc::new(AtomicBool::new(false));

        let writer_bank = Arc::clone(&bank);
        let writer_done = Arc::clone(&done);
        let writer = thread::spawn(move || {
            for i in 0..25_000 {
                writer_bank.set(if i % 2 == 0 { &b } else { &a });
            }
            writer_done.store(true, Ordering::Release);
        });

        let mut seen = None;
        let mut out = [[0.0_f32; 257]; 2];
        let mut loaded = 0_usize;
        while !done.load(Ordering::Acquire) {
            if let Some(g) = bank.try_load(seen, &mut out) {
                seen = Some(g);
                loaded += 1;
                let (c0, c1) = (out[0][0], out[1][0]);
                let matches_a = (c0 - 0.25).abs() < 1e-6 && (c1 - 0.75).abs() < 1e-6;
                let matches_b = (c0 - 0.90).abs() < 1e-6 && (c1 - 0.10).abs() < 1e-6;
                assert!(matches_a || matches_b, "torn pair: c0={c0} c1={c1}");
                assert!(out[0].iter().all(|&v| (v - c0).abs() < 1e-6), "torn c0");
                assert!(out[1].iter().all(|&v| (v - c1).abs() < 1e-6), "torn c1");
            }
        }
        assert!(loaded > 0, "expected at least one concurrent load");
        writer.join().expect("writer thread panicked");
    }
}
