//! NSTextInputClient callbacks must run on the process main thread.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn main() {
    use morf_os::{NativeImeEvent, NativeWindow, ParentWindow, RawSurfaceHandle};
    use objc2::{MainThreadMarker, msg_send};
    use objc2_app_kit::{NSApplication, NSView};
    use objc2_foundation::{NSNotFound, NSRange, NSString};

    let main = MainThreadMarker::new().expect("AppKit main thread");
    let _app = NSApplication::sharedApplication(main);
    let mut window = NativeWindow::open(ParentWindow::AppKit(0), 320, 180, "IME").unwrap();
    let Some(RawSurfaceHandle::Metal { ns_view }) = window.raw_surface_handle() else {
        panic!("expected an AppKit view");
    };
    let replacement = NSRange::new(NSNotFound as usize, 0);
    let selection = NSRange::new(2, 1);
    let marked = NSString::from_str("🎹音");
    let ascii = NSString::from_str("a");
    // SAFETY: window owns the MORF NSView until after the last message. Each selector
    // and argument type matches the SDK's NSTextInputClient declaration.
    unsafe {
        let view = &*(ns_view as *const NSView);
        let _: () = msg_send![view, setMarkedText: &*marked, selectedRange: selection,
                             replacementRange: replacement];
        let range: NSRange = msg_send![view, markedRange];
        assert_eq!(range, NSRange::new(0, 3));
        let selected: NSRange = msg_send![view, selectedRange];
        assert_eq!(selected, selection);
        let _: () = msg_send![view, unmarkText];
        let selected: NSRange = msg_send![view, selectedRange];
        assert_eq!(selected, NSRange::new(0, 0));
        let _: () = msg_send![view, insertText: &*ascii, replacementRange: replacement];
    }
    let mut events = Vec::new();
    window.poll_ime_events(&mut events);
    assert_eq!(
        events,
        [
            NativeImeEvent::Preedit("🎹音".into()),
            NativeImeEvent::Clear,
            NativeImeEvent::Commit("a".into()),
        ]
    );
}

#[cfg(not(target_os = "macos"))]
fn main() {}
