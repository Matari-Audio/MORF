//! Isolated integration tests verifying that [`morf_os::external::deny`] blocks
//! native OS outbound file drags while leaving headless in-memory drag recording intact.
//!
//! Kept in its own integration test binary because [`morf_os::external::deny`] is
//! process-sticky and must never taint unit tests in `morf-os --lib` that assert
//! `!external::denied()` at startup.

#[cfg(target_os = "linux")]
mod common;

use morf_os::dnd::{OutboundDragEvent, OutboundDragOutcome};
use morf_os::{NativeEvent, NativeWindow, ParentWindow};

#[test]
fn headless_start_file_drag_remains_allowed_when_external_denied() {
    morf_os::external::deny();
    assert!(morf_os::external::denied());

    let tmp = std::env::temp_dir().join(format!(
        "morf_os_headless_drag_deny_{}.wav",
        std::process::id()
    ));
    std::fs::write(&tmp, b"RIFF").expect("write temp drag file");

    let mut win =
        NativeWindow::open(ParentWindow::Headless, 120, 80, "HeadlessDragDeny").expect("open");
    win.start_file_drag(vec![tmp.clone()], None)
        .expect("headless start_file_drag must remain allowed under external::deny()");
    let _ = std::fs::remove_file(&tmp);

    let drags = win.take_outbound_drags();
    assert_eq!(drags.len(), 1, "headless drag must still be recorded");
    assert_eq!(drags[0].0, vec![tmp]);

    let mut evs = Vec::new();
    win.poll_events(&mut evs);
    assert_eq!(
        evs,
        vec![
            NativeEvent::OutboundDrag(OutboundDragEvent::Started),
            NativeEvent::OutboundDrag(OutboundDragEvent::Finished(OutboundDragOutcome::Copied)),
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn native_x11_start_file_drag_is_rejected_when_external_denied() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    if !common::ensure_xvfb() {
        return;
    }

    morf_os::external::deny();
    assert!(morf_os::external::denied());

    let tmp =
        std::env::temp_dir().join(format!("morf_os_x11_drag_deny_{}.wav", std::process::id()));
    std::fs::write(&tmp, b"RIFF").expect("write temp drag file");

    let mut win =
        NativeWindow::open(ParentWindow::X11(0), 160, 100, "NativeDragDeny").expect("open X11");
    let err = win
        .start_file_drag(vec![tmp.clone()], None)
        .expect_err("native start_file_drag must fail when external::denied() is true");
    let _ = std::fs::remove_file(&tmp);

    assert_eq!(
        err, "external file drag denied",
        "native start_file_drag must return external-denied error before touching OS DnD"
    );

    match win.request_clipboard_image() {
        morf_os::ClipboardImageResponse::Ready(outcome) => {
            assert_eq!(
                outcome,
                morf_os::ClipboardImageOutcome::Denied,
                "native request_clipboard_image must return Denied when external::denied() is true"
            );
        }
        morf_os::ClipboardImageResponse::Pending(_) => {
            panic!("native request_clipboard_image must not spawn a worker when denied");
        }
    }
}
