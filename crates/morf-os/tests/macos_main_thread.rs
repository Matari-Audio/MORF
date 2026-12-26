//! Layer 5 (macOS): true OS main-thread `morf-os` `NativeWindow` verification.
//!
//! Uses `harness = false` so `main()` executes on the Darwin main thread (`pthread_main_np() != 0`),
//! verifying `MorfNativeView` click-through (`acceptsFirstMouse:`), layer-backing / `contentsScale`
//! sync, and `present_rgba8` before and after resize.
#![allow(unsafe_code)]

#[cfg(target_os = "macos")]
fn main() {
    use core::ffi::c_int;
    use core::ptr::null;

    use morf_os::{NativeWindow, ParentWindow, RawSurfaceHandle};
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool};

    unsafe extern "C" {
        fn pthread_main_np() -> c_int;
    }

    // SAFETY: `pthread_main_np` is a pure POSIX/Darwin query with no preconditions.
    assert!(
        unsafe { pthread_main_np() } != 0,
        "morf-os macos_main_thread harness=false binary must execute on the Darwin main thread"
    );

    let mut win = NativeWindow::open(ParentWindow::AppKit(0), 160, 120, "MORF macOS OS Test")
        .expect("open AppKit NativeWindow on Darwin main thread");

    let Some(RawSurfaceHandle::Metal { ns_view }) = win.raw_surface_handle() else {
        panic!("expected RawSurfaceHandle::Metal from AppKit NativeWindow");
    };
    assert_ne!(
        ns_view, 0,
        "AppKit NativeWindow must expose non-null NSView"
    );

    let view = ns_view as *const AnyObject;

    // 1. Verify MorfNativeView accepts first-mouse click-through (plugin host UX parity).
    // SAFETY: `view` is a live `MorfNativeView` owned by `win` on the macOS main thread.
    let accepts_first_mouse: Bool =
        unsafe { msg_send![view, acceptsFirstMouse: null::<AnyObject>()] };
    assert!(
        accepts_first_mouse.as_bool(),
        "MorfNativeView must return YES for acceptsFirstMouse:"
    );

    // 2. Verify layer-backing and backing scale sync on the view's CALayer.
    // SAFETY: `wantsLayer` and `layer` are standard AppKit `NSView` accessors on main thread.
    let wants_layer: Bool = unsafe { msg_send![view, wantsLayer] };
    assert!(
        wants_layer.as_bool(),
        "MorfNativeView must enable wantsLayer"
    );
    // SAFETY: `layer` returns a borrowed `CALayer*` valid while `win` stays alive.
    let layer: *const AnyObject = unsafe { msg_send![view, layer] };
    assert!(
        !layer.is_null(),
        "MorfNativeView must have an attached CALayer for rendering"
    );
    // SAFETY: `layer` is non-null and `contentsScale` returns `CGFloat` (`f64` on 64-bit Darwin).
    let layer_scale: f64 = unsafe { msg_send![layer, contentsScale] };
    let win_scale = win.scale_factor();
    assert!(
        layer_scale.is_finite() && layer_scale > 0.0,
        "CALayer contentsScale must be finite and positive, got {layer_scale}"
    );
    assert!(
        (layer_scale - win_scale).abs() < 1e-3,
        "CALayer contentsScale ({layer_scale}) must match NativeWindow::scale_factor ({win_scale})"
    );

    // 3. Verify CPU RGBA8 present succeeds initially and after resize on the Darwin main thread.
    let frame_a = vec![0x66u8; 160 * 120 * 4];
    win.present_rgba8(160, 120, &frame_a)
        .expect("initial present_rgba8 on macOS NativeWindow");
    win.resize(192, 128);
    let frame_b = vec![0x99u8; 192 * 128 * 4];
    win.present_rgba8(192, 128, &frame_b)
        .expect("post-resize present_rgba8 on macOS NativeWindow");

    let mut events = Vec::new();
    win.poll_events(&mut events);
    win.close();

    println!("test macos_morf_os_native_view_first_mouse_scale_and_present ... ok");
}

#[cfg(not(target_os = "macos"))]
fn main() {}
