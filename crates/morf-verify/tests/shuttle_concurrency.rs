//! AWS Shuttle (`awslabs/shuttle`) randomized concurrency verification for MORF Next's
//! lock-free audio-thread <-> UI-thread primitives (`AtomicParam`, `WakeFlag`, `TypedBridge`).

use moose_morf::{AtomicParam, TypedBridge};
use moose_params::ParamIndex;
use morf_os::WakeFlag;
use shuttle::sync::Arc;
use shuttle::thread;

#[test]
fn shuttle_audio_param_and_wake_flag_never_lose_final_update() {
    shuttle::check_random(
        || {
            let param = AtomicParam::new(1, 0.0);
            let wake = WakeFlag::new();

            let p_audio = param.clone();
            let w_audio = wake.clone();
            let audio_handle = thread::spawn(move || {
                p_audio.store_from_audio(0.25, &w_audio);
                thread::yield_now();
                p_audio.store_from_audio(0.75, &w_audio);
                thread::yield_now();
                p_audio.store_from_audio(1.0, &w_audio);
            });

            let mut observed = 0.0_f32;
            let mut wakes = 0usize;
            for _ in 0..8 {
                if wake.take() {
                    wakes += 1;
                    let v = param.load();
                    assert!(v >= observed, "audio param must be monotonic: {v} < {observed}");
                    observed = v;
                }
                thread::yield_now();
            }

            audio_handle.join().expect("audio thread");
            // Final drain after audio thread joins must observe final value 1.0
            let _ = wake.take();
            let final_v = param.load();
            assert!((final_v - 1.0).abs() < 1e-6);
            assert!(wakes >= 1 || (final_v - 1.0).abs() < 1e-6);
        },
        300,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cutoff;
impl ParamIndex for Cutoff {
    const COUNT: usize = 1;
    fn index(self) -> usize { 0 }
}

#[test]
fn shuttle_typed_bridge_host_updates_converge_and_settle_to_0hz() {
    shuttle::check_random(
        || {
            let bridge = TypedBridge::<Cutoff>::new(1);
            let audio = bridge.clone();
            let t = thread::spawn(move || {
                audio.set_from_host(Cutoff, 0.6);
                thread::yield_now();
                audio.set_from_host(Cutoff, 0.9);
            });

            let mut changes = 0usize;
            for _ in 0..4 {
                changes += usize::from(bridge.take_dirty());
                thread::yield_now();
            }
            t.join().expect("join");

            // The last host value wins, and a settled bridge reports no change (0 Hz idle).
            changes += usize::from(bridge.take_dirty());
            assert!(changes >= 1);
            assert!((bridge.get_param(Cutoff) - 0.9).abs() < 1e-6);
            assert!(!bridge.take_dirty());
            let mut edits = Vec::new();
            bridge.drain_edits(&mut edits);
            assert!(edits.is_empty(), "host updates never echo back as UI edits");
        },
        300,
    );
}

#[test]
fn shuttle_multi_producer_wake_flag_coalesces_cleanly() {
    shuttle::check_random(
        || {
            let wake = Arc::new(WakeFlag::new());
            let mut handles = Vec::new();
            for _ in 0..3 {
                let w = Arc::clone(&wake);
                handles.push(thread::spawn(move || {
                    w.signal();
                    thread::yield_now();
                    w.signal();
                }));
            }
            let mut saw_wake = false;
            for _ in 0..4 {
                if wake.take() {
                    saw_wake = true;
                }
                thread::yield_now();
            }
            for h in handles {
                h.join().expect("join");
            }
            if wake.take() {
                saw_wake = true;
            }
            assert!(saw_wake, "coalesced wake flag must observe at least one wakeup");
            assert!(!wake.take(), "second drain with no writers must be false");
        },
        300,
    );
}
