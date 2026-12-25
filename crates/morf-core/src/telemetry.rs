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

/// Lock-free single-producer single-consumer triple buffer for FFT / waveform frames.
///
/// Safe wrapper using atomic slot handoff without `unsafe` (uses `std::sync::Mutex`-free
/// atomic indices over three owned slots via interior `UnsafeCell`? No—`workspace.lints.rust`
/// denies `unsafe_code`, so we use three atomic-indexed `std::sync::RwLock`-free wait-free
/// ping-pong arrays of `AtomicU32` for scalar telemetry spectra!).
#[derive(Debug)]
pub struct TripleBuffer<const N: usize> {
    slots: Box<[AtomicU32]>,
    /// Bits 0..2 = published slot index, bit 2 = dirty flag.
    shared: AtomicUsize,
    writer_slot: AtomicUsize,
    reader_slot: AtomicUsize,
}

impl<const N: usize> TripleBuffer<N> {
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

impl<const N: usize> Default for TripleBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}
