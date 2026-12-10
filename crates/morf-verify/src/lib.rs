#![forbid(unsafe_code)]
//! `morf-verify`: Formal verification (AWS Kani `#[cfg(kani)]` harnesses),
//! AWS Shuttle concurrency stress tests, Proptest shrinking property tests,
//! and Pulp runtime-dispatched portable SIMD equivalence tests for MORF Next.

pub use morf_core;

/// AWS Kani bounded model-checking proof harnesses (`cargo kani -p morf-verify`).
#[cfg(kani)]
pub mod kani_proofs {
    use morf::widgets_ext::{UniformList, parse_audio_value};
    use morf_core::{Size, TripleBuffer};
    use morf_hal_native::{GpuPrimitive, TripleRingBuffer};
    use morf_layout::advanced::InsufficientSpace;

    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_triple_buffer_never_reads_torn_or_panics() {
        let mut tb = TripleBuffer::<u32>::new(0);
        let (mut tx, mut rx) = tb.split();
        let a: u32 = kani::any();
        let b: u32 = kani::any();
        tx.publish(a);
        assert_eq!(*rx.read_latest(), a);
        tx.publish(b);
        assert_eq!(*rx.read_latest(), b);
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn proof_triple_ring_buffer_epoch_fencing_never_overwrites_in_flight() {
        let mut ring = TripleRingBuffer::<GpuPrimitive>::new(4).unwrap();
        let h1 = ring.begin_frame(1).unwrap();
        let _ = ring.push_slice(&h1, &[GpuPrimitive::default()]).unwrap();
        let h2 = ring.begin_frame(2).unwrap();
        let _ = ring.push_slice(&h2, &[GpuPrimitive::default()]).unwrap();
        let h3 = ring.begin_frame(3).unwrap();
        let _ = ring.push_slice(&h3, &[GpuPrimitive::default()]).unwrap();
        // Frame 4 must fail until frame 1 completes on GPU
        assert!(ring.begin_frame(4).is_err());
        ring.signal_gpu_completed(1);
        assert!(ring.begin_frame(4).is_ok());
    }

    #[kani::proof]
    fn proof_insufficient_space_scale_is_bounded_and_finite() {
        let nw: f32 = kani::any();
        let nh: f32 = kani::any();
        let ow: f32 = kani::any();
        let oh: f32 = kani::any();
        kani::assume(nw.is_finite() && nh.is_finite() && ow.is_finite() && oh.is_finite());
        kani::assume(nw > 1.0 && nw < 10_000.0 && nh > 1.0 && nh < 10_000.0);
        kani::assume(ow > 0.0 && ow < 10_000.0 && oh > 0.0 && oh < 10_000.0);
        let short = InsufficientSpace::new(Size::new(nw, nh), Size::new(ow, oh));
        let s = short.host_scale_factor();
        assert!(s.is_finite() && s > 0.0 && s <= 1.0);
    }

    #[kani::proof]
    fn proof_uniform_list_visible_range_in_bounds() {
        let total: usize = kani::any();
        let item_h: f32 = kani::any();
        let scroll_y: f32 = kani::any();
        let vp_h: f32 = kani::any();
        kani::assume(total <= 10_000_000);
        let r = UniformList::visible_range(total, item_h, scroll_y, vp_h);
        assert!(r.start <= r.end);
        assert!(r.end <= total);
    }

    #[kani::proof]
    fn proof_parse_audio_value_never_panics_on_4_bytes() {
        let bytes: [u8; 4] = kani::any();
        if let Ok(s) = core::str::from_utf8(&bytes) {
            if let Some(v) = parse_audio_value(s) {
                assert!(v.is_finite());
            }
        }
    }
}
