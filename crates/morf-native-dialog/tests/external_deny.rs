//! Dedicated integration test binary verifying `morf_os::external::deny()` short-circuits
//! every native file dialog entry point cleanly to `Ok(None)` without spawning OS dialogs,
//! subprocesses, or portal D-Bus connections.
//!
//! Kept in its own integration test binary so sticky process-wide `deny()` never interferes
//! with other test targets in single-process `cargo test` runs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use morf_native_dialog::{DialogRequest, DialogRuntime, DialogSession, DialogSlot, run_blocking};

#[test]
fn external_deny_short_circuits_all_dialog_paths_to_cancel() {
    assert!(
        !morf_os::external::denied(),
        "external side effects must start allowed before deny()"
    );
    morf_os::external::deny();
    assert!(morf_os::external::denied());

    // 1. Direct synchronous `run_blocking` across every DialogKind returns Ok(None).
    for req in [
        DialogRequest::open_file("Open"),
        DialogRequest::open_files("Open Multiple"),
        DialogRequest::save_file("Save", Some("preset.json")),
        DialogRequest::pick_folder("Pick Folder"),
    ] {
        assert_eq!(
            run_blocking(&req),
            Ok(None),
            "run_blocking must immediately return Ok(None) when denied: {req:?}"
        );
    }

    // 2. Non-blocking `DialogSlot::spawn_request` resolves cleanly to Ok(Ok(None)) and wakes.
    let woken = Arc::new(AtomicBool::new(false));
    let woken_flag = Arc::clone(&woken);
    let mut slot = DialogSlot::new();
    slot.spawn_request(DialogRequest::open_file("Slot Open"), move || {
        woken_flag.store(true, Ordering::Release);
    })
    .expect("spawn_request succeeds");

    let deadline = Instant::now() + Duration::from_secs(2);
    let slot_result = loop {
        if let Some(res) = slot.poll() {
            break res;
        }
        assert!(
            Instant::now() < deadline,
            "DialogSlot did not finish promptly while denied"
        );
        std::thread::yield_now();
    };
    assert_eq!(slot_result, Ok(Ok(None)));
    while !woken.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "wake callback not invoked");
        std::thread::yield_now();
    }

    // 3. `DialogRuntime::spawn_processed` completes cleanly with `None` (normal user cancel),
    //    covering Linux subprocess fallback (no xdg-portal) and portal path (with xdg-portal).
    let runtime = DialogRuntime::new();
    let session = DialogSession::new();
    let rt_woken = Arc::new(AtomicBool::new(false));
    let rt_woken_flag = Arc::clone(&rt_woken);
    let pending = runtime
        .spawn_processed(
            DialogRequest::open_file("Runtime Open"),
            &session,
            move || rt_woken_flag.store(true, Ordering::Release),
            |paths, _cancelled| Ok(paths),
        )
        .expect("spawn_processed succeeds");

    let rt_result = loop {
        match pending.try_recv() {
            Ok(res) => break res,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                assert!(
                    Instant::now() < deadline,
                    "DialogRuntime did not finish promptly while denied"
                );
                std::thread::yield_now();
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("DialogRuntime worker disconnected unexpectedly");
            }
        }
    };
    assert_eq!(rt_result, Ok(None));
    runtime.shutdown();

    // 4. Linux xdg-portal `DialogService::spawn` returns an immediately finished `Ok(None)` job
    //    without connecting to D-Bus, while still honoring `shutdown()`.
    #[cfg(all(target_os = "linux", feature = "xdg-portal"))]
    {
        let service = morf_native_dialog::DialogService::default();
        let job = service
            .spawn(DialogRequest::open_file("Portal Open"))
            .expect("portal spawn succeeds while denied");
        assert!(
            job.is_finished(),
            "denied portal job must finish immediately without spawning a runtime"
        );
        assert_eq!(job.wait_result(), Some(Ok(None)));

        service.shutdown();
        assert!(
            service
                .spawn(DialogRequest::open_file("After Shutdown"))
                .is_err(),
            "shutdown must still reject subsequent spawn calls even while denied"
        );
    }
}
