//! Differential state-model tests for [`RecordArena`]: coalescing free-list, tail retraction,
//! deferred reclamation lag, and staged `RecordUpload` fidelity.

use core::ops::Range;
use morf_hal_native::{GpuStyle, RecordArena};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SlotState {
    Free,
    Live(u32),
    Retired(u64),
}

fn make_records(id: u32, len: usize) -> Vec<GpuStyle> {
    (0..len)
        .map(|k| GpuStyle {
            fill_linear: [id as f32, k as f32, (id ^ (k as u32)) as f32, 1.0],
            border_linear: [len as f32, 0.0, 0.0, 0.0],
            specular_linear: [2.0, 1.0, 0.0, 0.0],
        })
        .collect()
}

#[test]
fn record_arena_matches_dense_slot_oracle_across_random_lifecycle() {
    const LAG: u64 = 3;
    let mut arena = RecordArena::new(LAG);
    let mut oracle: Vec<SlotState> = Vec::new();
    let mut device_buf: Vec<GpuStyle> = Vec::new();
    let mut live: Vec<(u32, Range<u32>, Vec<GpuStyle>)> = Vec::new();

    let mut seed = 0x517c_c1b7_2722_0a95u64;
    let mut next = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut next_id = 1u32;
    let mut frame = 0u64;

    for step in 0..2_500usize {
        if step % 9 == 0 {
            // End-of-frame: apply staged uploads to simulated DEVICE_LOCAL buffer, then advance frame & reclaim.
            for up in arena.pending_uploads() {
                let end = up.dst_slot as usize + up.records.len();
                if device_buf.len() < end {
                    device_buf.resize(end, GpuStyle::default());
                }
                device_buf[up.dst_slot as usize..end].copy_from_slice(up.records);
            }
            arena.mark_sent();
            assert!(!arena.has_pending() && arena.pending_bytes() == 0);

            // Verify every live allocation's bytes in the simulated DEVICE_LOCAL buffer remain intact.
            for (id, range, expected) in &live {
                let got = &device_buf[range.start as usize..range.end as usize];
                assert_eq!(
                    got,
                    expected.as_slice(),
                    "step {step}: live allocation {id} corrupted in device buffer"
                );
            }

            frame += 1;
            arena.reclaim(frame);
            for slot in &mut oracle {
                if let SlotState::Retired(until) = *slot
                    && frame >= until
                {
                    *slot = SlotState::Free;
                }
            }
        }

        let do_alloc = live.is_empty() || (live.len() < 48 && next() % 10 < 5);
        if do_alloc {
            let len = 1 + (next() % 24) as usize;
            let id = next_id;
            next_id += 1;
            let recs = make_records(id, len);
            let range = arena.alloc_and_stage(&recs);
            assert_eq!((range.end - range.start) as usize, len);
            assert!(
                range.end <= arena.tail(),
                "step {step}: range {range:?} past tail {}",
                arena.tail()
            );

            if oracle.len() < range.end as usize {
                oracle.resize(range.end as usize, SlotState::Free);
            }
            for (off, slot) in oracle[range.start as usize..range.end as usize]
                .iter_mut()
                .enumerate()
            {
                let idx = range.start as usize + off;
                assert_eq!(
                    *slot,
                    SlotState::Free,
                    "step {step} frame {frame}: slot {idx} reused while {slot:?}"
                );
                *slot = SlotState::Live(id);
            }
            live.push((id, range, recs));
        } else {
            let pick = (next() as usize) % live.len();
            let (id, range, _) = live.swap_remove(pick);
            arena.retire(range.clone(), frame);
            for slot in &mut oracle[range.start as usize..range.end as usize] {
                assert_eq!(*slot, SlotState::Live(id));
                *slot = SlotState::Retired(frame + LAG);
            }
        }
    }

    // Drain every remaining live allocation and advance past LAG: tail must retract to 0 with 0 fragments.
    for (_, range, _) in live.drain(..) {
        arena.retire(range, frame);
    }
    for _ in 0..LAG {
        frame += 1;
        arena.reclaim(frame);
    }
    assert_eq!(
        arena.tail(),
        0,
        "tail failed to retract to 0 after full drain"
    );
    assert_eq!(
        arena.free_fragment_count(),
        0,
        "free list retained fragments after full drain"
    );
}

#[test]
fn record_arena_coalesces_left_right_and_both_neighbours() {
    let mut arena = RecordArena::new(0);
    let a = arena.alloc(4);
    let b = arena.alloc(4);
    let c = arena.alloc(4);
    let d = arena.alloc(4); // pinned tail sentinel
    assert_eq!(
        (a.clone(), b.clone(), c.clone(), d.clone()),
        (0..4, 4..8, 8..12, 12..16)
    );

    // Free a and c first (two disjoint fragments), then b (bridges both -> one 12-slot fragment).
    arena.retire(a, 0);
    arena.retire(c, 0);
    assert_eq!(arena.free_fragment_count(), 2);
    arena.retire(b, 0);
    assert_eq!(
        arena.free_fragment_count(),
        1,
        "middle free must coalesce both left and right neighbours"
    );
    assert_eq!(arena.tail(), 16);

    // A 12-slot allocation must fit inside the coalesced 0..12 hole without growing tail.
    let big = arena.alloc(12);
    assert_eq!(big, 0..12);
    assert_eq!(arena.tail(), 16);
    assert_eq!(arena.free_fragment_count(), 0);

    // Freeing sentinel then big retracts tail back to 0.
    arena.retire(d, 0);
    assert_eq!(arena.tail(), 12);
    arena.retire(big, 0);
    assert_eq!(arena.tail(), 0);
}

#[test]
fn record_arena_blocks_reuse_until_exact_lag_frame() {
    let mut arena = RecordArena::new(3);
    let r = arena.alloc(8);
    arena.retire(r.clone(), 10);

    // Frames 10, 11, 12: still in flight -> must NOT reuse 0..8.
    for f in 10..=12 {
        arena.reclaim(f);
        let other = arena.alloc(8);
        assert_ne!(other, r, "frame {f}: slot reused before lag elapsed");
        arena.retire(other, f);
    }
    // Frame 13 (10 + 3): 0..8 is now free and must be reused.
    arena.reclaim(13);
    assert_eq!(arena.alloc(8), r);
}
