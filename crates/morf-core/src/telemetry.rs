//! Wait-free audio-to-UI telemetry and 0 Hz idle wakeup primitives.
//!
//! Guarantees the audio thread never locks a mutex and the UI thread sleeps at
//! 0 Hz whenever input, motion, and audio telemetry are all quiet.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// Wait-free atomic `f32` parameter bridge between DSP and UI threads.
#[derive(Debug, Default)]
pub struct AtomicParam(AtomicU32);

impl AtomicParam {
    #[inline]
    pub const fn new(initial: f32) -> Self {
        Self(AtomicU32::new(initial.to_bits()))
    }

    #[inline]
    pub fn store(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Release);
    }

    #[inline]
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Acquire))
    }
}

/// Wait-free 0 Hz idle wakeup latch.
#[derive(Debug, Default)]
pub struct WakeFlag(AtomicBool);

impl WakeFlag {
    #[inline]
    pub const fn new(initial: bool) -> Self {
        Self(AtomicBool::new(initial))
    }

    #[inline]
    pub fn wake(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[inline]
    pub fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }

    #[inline]
    pub fn is_pending(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// DAW parameter automation edit bracket (CLAP / VST3 / AU).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EditBracket {
    Begin { param_id: u32 },
    Change { param_id: u32, normalized: f32 },
    End { param_id: u32 },
}

/// Single-producer single-consumer telemetry. Prefer [`Self::split`] across threads.
/// Direct calls must serialize each role independently.
#[derive(Debug)]
pub struct TripleBuffer<const N: usize> {
    slots: Box<[AtomicU32]>,
    /// Bits 0..2 = published slot index, bit 2 = dirty flag.
    shared: AtomicUsize,
    writer_slot: AtomicUsize,
    reader_slot: AtomicUsize,
}

impl<const N: usize> TripleBuffer<N> {
    /// Transfer each end to its own thread. No shared facade survives the split.
    pub fn split(self) -> (Producer<N>, Consumer<N>) {
        let shared = std::sync::Arc::new(self);
        (Producer(shared.clone()), Consumer(shared))
    }

    pub fn new() -> Self {
        Self {
            slots: (0..N * 3)
                .map(|_| AtomicU32::new(0))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            shared: AtomicUsize::new(1),
            writer_slot: AtomicUsize::new(0),
            reader_slot: AtomicUsize::new(2),
        }
    }

    /// Audio thread writes `samples` and publishes wait-free in O(N).
    pub fn publish(&self, samples: &[f32; N]) {
        let w = self.writer_slot.load(Ordering::Relaxed);
        let slot = &self.slots[w * N..(w + 1) * N];
        for (dst, &src) in slot.iter().zip(samples.iter()) {
            dst.store(src.to_bits(), Ordering::Relaxed);
        }
        let prev = self.shared.swap(w | 0b100, Ordering::AcqRel);
        self.writer_slot.store(prev & 0b11, Ordering::Relaxed);
    }

    /// UI thread reads the latest published buffer only if dirty. Returns `true` if updated.
    pub fn read_latest(&self, out: &mut [f32; N]) -> bool {
        let cur = self.shared.load(Ordering::Acquire);
        if (cur & 0b100) == 0 {
            return false;
        }
        let r = self.reader_slot.load(Ordering::Relaxed);
        let prev = self.shared.swap(r, Ordering::AcqRel);
        let fresh = prev & 0b11;
        self.reader_slot.store(fresh, Ordering::Relaxed);
        let slot = &self.slots[fresh * N..(fresh + 1) * N];
        for (dst, src) in out.iter_mut().zip(slot.iter()) {
            *dst = f32::from_bits(src.load(Ordering::Relaxed));
        }
        true
    }
}

/// Exclusive publishing end of a [`TripleBuffer`].
#[derive(Debug)]
pub struct Producer<const N: usize>(std::sync::Arc<TripleBuffer<N>>);
impl<const N: usize> Producer<N> {
    pub fn publish(&mut self, samples: &[f32; N]) {
        self.0.publish(samples);
    }
}

/// Exclusive reading end of a [`TripleBuffer`].
#[derive(Debug)]
pub struct Consumer<const N: usize>(std::sync::Arc<TripleBuffer<N>>);
impl<const N: usize> Consumer<N> {
    pub fn read_latest(&mut self, out: &mut [f32; N]) -> bool {
        self.0.read_latest(out)
    }
}

impl<const N: usize> Default for TripleBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves slot handoff invariants on `TripleBuffer<2>` across all 3-step sequential
    /// publish/read schedules and arbitrary `f32` bit patterns:
    /// - slot indices always remain in `0..3` and pairwise distinct (no OOB, no aliasing),
    /// - `read_latest` returns `false` when clean (0 Hz idle),
    /// - `read_latest` returns exact bit-for-bit latest published values (never stale).
    #[kani::proof]
    #[kani::unwind(9)]
    fn proof_triple_buffer_never_reads_torn_or_panics() {
        let tb = TripleBuffer::<2>::new();
        let mut out = [0.0_f32; 2];
        assert!(!tb.read_latest(&mut out));

        let mut last_pub = [0u32; 2];
        let mut dirty = false;

        let mut step = 0usize;
        while step < 3 {
            let do_publish: bool = kani::any();
            if do_publish {
                let bits = [kani::any::<u32>(), kani::any::<u32>()];
                let samples = [f32::from_bits(bits[0]), f32::from_bits(bits[1])];
                tb.publish(&samples);
                last_pub = bits;
                dirty = true;
            } else {
                let updated = tb.read_latest(&mut out);
                assert_eq!(updated, dirty);
                if updated {
                    assert_eq!(out[0].to_bits(), last_pub[0]);
                    assert_eq!(out[1].to_bits(), last_pub[1]);
                    dirty = false;
                }
            }

            let w = tb.writer_slot.load(Ordering::Relaxed);
            let s = tb.shared.load(Ordering::Relaxed) & 0b11;
            let r = tb.reader_slot.load(Ordering::Relaxed);
            assert!(w < 3 && s < 3 && r < 3);
            assert!(w != s && s != r && w != r);
            step += 1;
        }
    }
}
