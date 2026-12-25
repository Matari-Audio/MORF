#![forbid(unsafe_code)]
//! Persistent `GpuStyle` slot arena for `DEVICE_LOCAL` path/stroke records with coalescing free-list,
//! tail retraction, and frame-deferred reclamation.
//!
//! Coalescing free-list, tail retraction, and deferred range retirement ported from zgui
//! (`crates/zgui-render-wgpu/src/buffer/persist.rs`, commits `b1da38a` and `8ca69cf`, Apache-2.0).

use core::ops::Range;
use morf_gpu::GpuStyle;

/// One contiguous slice of `GpuStyle` records staged for upload into a persistent `DEVICE_LOCAL` SSBO.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecordUpload<'a> {
    /// First `GpuStyle` slot in the persistent device buffer.
    pub dst_slot: u32,
    /// Records to copy starting at `dst_slot`.
    pub records: &'a [GpuStyle],
}

/// Persistent slot allocator and staged-upload queue for `GpuStyle` record arrays.
///
/// Freed ranges wait `lag` frames before returning to the sorted coalescing free-list so earlier GPU frames
/// still in flight never read overwritten slots. Steady frames with no misses allocate nothing.
#[derive(Debug)]
pub struct RecordArena {
    free: Vec<Range<u32>>,
    retired: Vec<(u64, Range<u32>)>,
    tail: u32,
    lag: u64,
    pending_data: Vec<GpuStyle>,
    pending_spans: Vec<(u32, usize, usize)>,
}

impl Default for RecordArena {
    fn default() -> Self {
        Self::new(crate::FRAMES_IN_FLIGHT as u64)
    }
}

impl RecordArena {
    /// Creates an empty arena whose retired ranges wait `lag` frames before reuse.
    #[must_use]
    pub const fn new(lag: u64) -> Self {
        Self {
            free: Vec::new(),
            retired: Vec::new(),
            tail: 0,
            lag,
            pending_data: Vec::new(),
            pending_spans: Vec::new(),
        }
    }

    /// High-water mark in `GpuStyle` slots; the device buffer must hold at least `tail * 48` bytes.
    #[inline]
    #[must_use]
    pub const fn tail(&self) -> u32 {
        self.tail
    }
    /// Bytes currently staged for upload into the persistent device buffer.
    #[inline]
    #[must_use]
    pub const fn pending_bytes(&self) -> usize {
        self.pending_data.len() * core::mem::size_of::<GpuStyle>()
    }
    /// Whether any new ranges are waiting to be copied to the device buffer.
    #[inline]
    #[must_use]
    pub const fn has_pending(&self) -> bool {
        !self.pending_spans.is_empty()
    }
    /// Number of disjoint free fragments currently held below `tail`.
    #[inline]
    #[must_use]
    pub const fn free_fragment_count(&self) -> usize {
        self.free.len()
    }

    /// Iterates the changed `(dst_slot, records)` slices staged since the last [`Self::mark_sent`].
    pub fn pending_uploads(&self) -> impl Iterator<Item = RecordUpload<'_>> {
        self.pending_spans
            .iter()
            .map(|&(dst_slot, start, len)| RecordUpload {
                dst_slot,
                records: &self.pending_data[start..start + len],
            })
    }

    /// Clears staged uploads after a GPU submit carried them, retaining backing capacities.
    pub fn mark_sent(&mut self) {
        self.pending_data.clear();
        self.pending_spans.clear();
    }

    /// Resets the arena (e.g. on device reset), retaining backing capacities.
    pub fn clear(&mut self) {
        self.free.clear();
        self.retired.clear();
        self.tail = 0;
        self.mark_sent();
    }

    /// Returns retired ranges whose `lag` frames have elapsed to the coalescing free-list.
    pub fn reclaim(&mut self, current_frame: u64) {
        let mut i = 0;
        while i < self.retired.len() {
            if current_frame.saturating_sub(self.retired[i].0) >= self.lag {
                let (_, range) = self.retired.swap_remove(i);
                self.free_now(range);
            } else {
                i += 1;
            }
        }
    }

    /// Allocates `count` contiguous `GpuStyle` slots (first-fit from `free`, else bumping `tail`).
    pub fn alloc(&mut self, count: u32) -> Range<u32> {
        if count == 0 {
            return 0..0;
        }
        for i in 0..self.free.len() {
            let held = self.free[i].clone();
            if held.end - held.start >= count {
                let taken = held.start..held.start + count;
                if taken.end == held.end {
                    self.free.remove(i);
                } else {
                    self.free[i].start = taken.end;
                }
                return taken;
            }
        }
        let start = self.tail;
        let end = start.checked_add(count).expect("RecordArena slot overflow");
        self.tail = end;
        start..end
    }

    /// Allocates slots for `records` and stages them for upload into the persistent device buffer.
    pub fn alloc_and_stage(&mut self, records: &[GpuStyle]) -> Range<u32> {
        let count = u32::try_from(records.len()).expect("RecordArena upload too large");
        let range = self.alloc(count);
        if !records.is_empty() {
            let start = self.pending_data.len();
            self.pending_data.extend_from_slice(records);
            self.pending_spans.push((range.start, start, records.len()));
        }
        range
    }

    /// Retires `range` at `frame`; it becomes eligible for reuse once `reclaim(frame + lag)` runs.
    pub fn retire(&mut self, range: Range<u32>, frame: u64) {
        if range.is_empty() {
            return;
        }
        if self.lag == 0 {
            self.free_now(range);
        } else {
            self.retired.push((frame, range));
        }
    }

    /// Returns `range` immediately, merging left and right neighbours and retracting `tail`.
    fn free_now(&mut self, range: Range<u32>) {
        let range = range.start.min(self.tail)..range.end.min(self.tail);
        if range.is_empty() {
            return;
        }
        let at = self.free.partition_point(|held| held.start < range.start);
        let left = at > 0 && self.free[at - 1].end == range.start;
        let right = at < self.free.len() && range.end == self.free[at].start;
        match (left, right) {
            (true, true) => {
                self.free[at - 1].end = self.free[at].end;
                self.free.remove(at);
            }
            (true, false) => self.free[at - 1].end = range.end,
            (false, true) => self.free[at].start = range.start,
            (false, false) => self.free.insert(at, range),
        }
        while let Some(last) = self.free.last() {
            if last.end != self.tail {
                break;
            }
            self.tail = last.start;
            self.free.pop();
        }
    }
}
