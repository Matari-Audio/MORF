//! Layer 2 (Linux Wayland): live headless compositor `wl_shm` multi-frame present & resize test.
//!
//! Mandatory when `MORF_REQUIRE_WAYLAND_TESTS=1` (enabled in Layer 2 CI under headless `weston`);
//! skips cleanly on headless machines without a Wayland compositor when the env var is unset.
#![cfg(target_os = "linux")]

use morf_os::{NativeWindow, ParentWindow, RawSurfaceHandle};

fn require_wayland_tests() -> bool {
    std::env::var("MORF_REQUIRE_WAYLAND_TESTS")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

#[test]
fn wayland_shm_consecutive_presents_resize_and_close_cleanly() {
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if !has_wayland {
        assert!(
            !require_wayland_tests(),
            "MORF_REQUIRE_WAYLAND_TESTS=1 is set, but WAYLAND_DISPLAY is unset or empty"
        );
        // anti-slop:allow-silent-return Wayland integration test requires a live WAYLAND_DISPLAY
        return;
    }

    let mut win = NativeWindow::open(
        ParentWindow::Wayland(0),
        128,
        96,
        "MORF Wayland SHM Present",
    )
    .expect("open Wayland NativeWindow against live compositor");

    assert!(
        matches!(
            win.raw_surface_handle(),
            Some(RawSurfaceHandle::Wayland { display, surface }) if display != 0 && surface != 0
        ),
        "Wayland NativeWindow must expose non-zero wl_display and wl_surface handles"
    );

    // Present 6 consecutive frames to exercise lazy wl_shm allocation and double/triple-buffer
    // busy-buffer handling with zero WindowError::PresentFailed.
    for frame_idx in 0u8..6 {
        let pixel = frame_idx.wrapping_mul(37).wrapping_add(16);
        let frame = vec![pixel; 128 * 96 * 4];
        win.present_rgba8(128, 96, &frame).unwrap_or_else(|err| {
            panic!("Wayland present_rgba8 failed on initial frame {frame_idx}: {err:?}")
        });
    }

    let mut events = Vec::new();
    win.poll_events(&mut events);

    // Resize and present 4 more consecutive frames at the new dimensions.
    win.resize(192, 128);
    for frame_idx in 0u8..4 {
        let pixel = frame_idx.wrapping_mul(53).wrapping_add(32);
        let frame = vec![pixel; 192 * 128 * 4];
        win.present_rgba8(192, 128, &frame).unwrap_or_else(|err| {
            panic!("Wayland present_rgba8 failed on resized frame {frame_idx}: {err:?}")
        });
    }

    win.poll_events(&mut events);
    let (mut popup, _) = win
        .open_top_level(
            &morf_os::WindowRequest {
                title: "Popup lifetime".into(),
                size: (80, 60),
                min_size: (40, 30),
                resizable: true,
                backdrop: morf_os::Backdrop::Opaque,
                placement: morf_os::Placement::Centered,
                focus: false,
            },
            &morf_os::UserIntent::from_input(0, 0),
        )
        .expect("create popup with its own queue");
    win.close();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !popup.surface_ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "popup never configured"
        );
        popup.wait_events_timeout(Some(250));
        popup.poll_events(&mut events);
    }
    popup
        .present_rgba8(80, 60, &vec![128; 80 * 60 * 4])
        .expect("present after parent disconnect request");
    popup.poll_events(&mut events);
    popup.close();
}
