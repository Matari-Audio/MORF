#![forbid(unsafe_code)]
//! Persistent `GpuStyle` slot arena for `DEVICE_LOCAL` path/stroke records with coalescing free-list,
//! tail retraction, and frame-deferred reclamation.
//!
//! Coalescing free-list, tail retraction, and deferred range retirement ported from zgui
//! (`crates/zgui-render-wgpu/src/buffer/persist.rs`, commits `b1da38a` and `8ca69cf`, Apache-2.0).

use core::ops::Range;
use morf_gpu::GpuStyle;
use std::collections::{BTreeMap, BTreeSet};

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
    /// Free ranges below `tail`, start to end, never touching each other.
    free: BTreeMap<u32, u32>,
    /// The same ranges as `(length, start)`. Long sessions hold tens of thousands of them, so
    /// finding one that fits must not walk them all.
    free_by_len: BTreeSet<(u32, u32)>,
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
            free: BTreeMap::new(),
            free_by_len: BTreeSet::new(),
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
    pub fn free_fragment_count(&self) -> usize {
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
        self.free_by_len.clear();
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

    /// Allocates `count` contiguous `GpuStyle` slots: the smallest free range that fits, lowest
    /// first, else bumping `tail`.
    pub fn alloc(&mut self, count: u32) -> Range<u32> {
        if count == 0 {
            return 0..0;
        }
        if let Some(&(len, start)) = self.free_by_len.range((count, 0)..).next() {
            self.take_free(start, start + len);
            let end = start + count;
            if count < len {
                self.add_free(end, start + len);
            }
            return start..end;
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
        let (mut start, mut end) = (range.start.min(self.tail), range.end.min(self.tail));
        if start >= end {
            return;
        }
        if let Some((&left, &left_end)) = self.free.range(..start).next_back()
            && left_end == start
        {
            self.take_free(left, left_end);
            start = left;
        }
        if let Some(&right_end) = self.free.get(&end) {
            self.take_free(end, right_end);
            end = right_end;
        }
        if end == self.tail {
            self.tail = start;
        } else {
            self.add_free(start, end);
        }
    }

    fn add_free(&mut self, start: u32, end: u32) {
        self.free.insert(start, end);
        self.free_by_len.insert((end - start, start));
    }

    fn take_free(&mut self, start: u32, end: u32) {
        self.free.remove(&start);
        self.free_by_len.remove(&(end - start, start));
    }
}

#[cfg(test)]
mod tests {
    use super::RecordArena;
    use core::ops::Range;

    /// Random churn: live ranges never overlap, a retired range is never handed out early, and
    /// every slot below `tail` is live, waiting or in a sorted, fully merged free-list.
    #[test]
    fn churn_never_hands_out_a_slot_still_in_use() {
        let mut arena = RecordArena::new(3);
        let mut seed = 0x9e37_79b9_u64;
        let mut next = |limit: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % limit
        };
        let mut live: Vec<Range<u32>> = Vec::new();
        for frame in 0..400_u64 {
            arena.reclaim(frame);
            for _ in 0..next(40) {
                let count = u32::try_from(1 + next(50)).unwrap_or(1);
                live.push(arena.alloc(count));
            }
            for _ in 0..next(40).min(live.len() as u64) {
                let at = usize::try_from(next(live.len() as u64)).unwrap_or(0);
                arena.retire(live.swap_remove(at), frame);
            }
            assert!(
                arena.free.values().all(|end| !arena.free.contains_key(end)),
                "frame {frame}: free ranges left unmerged"
            );
            assert!(
                arena.free_by_len.len() == arena.free.len()
                    && arena
                        .free_by_len
                        .iter()
                        .all(|(len, start)| arena.free.get(start) == Some(&(start + len))),
                "frame {frame}: the two views of free space disagree"
            );
            let mut all: Vec<Range<u32>> = live.clone();
            all.extend(arena.retired.iter().map(|(_, range)| range.clone()));
            all.extend(arena.free.iter().map(|(&start, &end)| start..end));
            all.sort_unstable_by_key(|range| range.start);
            let mut at = 0;
            for range in all {
                assert_eq!(range.start, at, "frame {frame}: slot lost or used twice");
                at = range.end;
            }
            assert_eq!(at, arena.tail(), "frame {frame}: tail");
        }
        for range in live.drain(..) {
            arena.retire(range, 400);
        }
        arena.reclaim(403);
        assert_eq!((arena.tail(), arena.free_fragment_count()), (0, 0));
    }
}
