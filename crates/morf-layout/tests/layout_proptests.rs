#![forbid(unsafe_code)]
//! Property-based invariants for analytical harmonic spring stability.

use morf_layout::motion::Spring;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_spring_is_unconditionally_stable_for_huge_dt(
        start in -100.0_f32..100.0,
        target in -100.0_f32..100.0,
        dt in 0.001_f32..5.0,
    ) {
        let mut s = Spring::snappy(start);
        s.set_target(target);
        for _ in 0..32 {
            s.step(dt);
            prop_assert!(s.value.is_finite() && s.velocity.is_finite());
        }
        // After 32 steps at dt >= 1ms or huge dt, should remain bounded.
        prop_assert!(s.value.abs() < 10_000.0);
    }
}
