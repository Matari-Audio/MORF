//! Empirical live X11/Xvfb outbound DnD integration test.
//!
//! Proves:
//! 1. Outbound drag without an initiating pointer press is rejected.
//! 2. `XButtonEvent` captures `X11PointerEvent` from real X11 `ButtonPress`.
//! 3. `XUngrabPointer` + `XSync` releases Xlib's active pointer grab before
//!    `x11rb::grab_pointer` starts the XDND session (no `ALREADY_GRABBED`).

#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use crate::common;

use morf_os::dnd::OutboundDragEvent;
use morf_os::{NativeButton, NativeEvent, NativeWindow, ParentWindow, RawSurfaceHandle};
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    BUTTON_PRESS_EVENT, ButtonPressEvent, ConnectionExt, EventMask, KeyButMask,
};
use x11rb::rust_connection::RustConnection;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

#[test]
fn x11_outbound_drag_rejects_missing_press_and_ungrabs_xlib_pointer_before_xdnd() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let mut win = NativeWindow::open(ParentWindow::X11(0), 200, 120, "MORF X11 DnD Xvfb")
        .expect("open X11 window");
    let Some(RawSurfaceHandle::Xlib { display, window }) = win.raw_surface_handle() else {
        panic!("expected Xlib RawSurfaceHandle");
    };

    let tmp = std::env::temp_dir().join(format!("morf_x11_dnd_xvfb_{}.wav", std::process::id()));
    std::fs::write(&tmp, b"RIFFtest").expect("write temp drag file");

    // 1. Missing-press rejection before any ButtonPress arrives.
    let err = win
        .start_file_drag(vec![tmp.clone()], None)
        .expect_err("start_file_drag without initiating press must fail");
    assert!(
        err.to_lowercase().contains("button press"),
        "expected missing press error, got: {err}"
    );

    // 2. Obtain the real Xvfb server timestamp (ICCCM §2.1: zero-length ChangeProperty -> PropertyNotify)
    // and deliver a real X11 ButtonPress event to the window, then drain it via poll_events.
    let (conn, screen_num) = RustConnection::connect(None).expect("x11rb connect");
    let root = conn.setup().roots[screen_num].root;
    let stamp_atom = conn
        .intern_atom(false, b"_MORF_TEST_STAMP")
        .expect("intern")
        .reply()
        .expect("atom")
        .atom;
    conn.change_window_attributes(
        window as u32,
        &x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
            .event_mask(EventMask::PROPERTY_CHANGE),
    )
    .expect("select prop");
    conn.change_property(
        x11rb::protocol::xproto::PropMode::APPEND,
        window as u32,
        stamp_atom,
        x11rb::protocol::xproto::AtomEnum::STRING,
        8,
        0,
        &[],
    )
    .expect("touch prop");
    conn.flush().expect("flush prop");
    let server_time = loop {
        match conn.wait_for_event().expect("wait prop") {
            x11rb::protocol::Event::PropertyNotify(ev)
                if ev.window == window as u32 && ev.atom == stamp_atom =>
            {
                break ev.time;
            }
            _ => {}
        }
    };
    assert_ne!(
        server_time, CURRENT_TIME,
        "Xvfb server timestamp must be non-zero"
    );

    let press = ButtonPressEvent {
        response_type: BUTTON_PRESS_EVENT,
        detail: 1,
        sequence: 0,
        time: server_time,
        root,
        event: window as u32,
        child: 0,
        root_x: 80,
        root_y: 60,
        event_x: 40,
        event_y: 30,
        state: KeyButMask::default(),
        same_screen: true,
    };
    conn.send_event(false, window as u32, EventMask::BUTTON_PRESS, press)
        .expect("send ButtonPress");
    conn.flush().expect("flush ButtonPress");

    let mut saw_down = false;
    let mut events = Vec::new();
    for _ in 0..20 {
        let _ = win.wait_events_timeout(Some(20));
        win.poll_events(&mut events);
        if events
            .iter()
            .any(|ev| matches!(ev, NativeEvent::PointerDown(NativeButton::Primary, x, y, _) if (*x - 40.0).abs() < 0.5 && (*y - 30.0).abs() < 0.5))
        {
            saw_down = true;
            break;
        }
        events.clear();
    }
    assert!(
        saw_down,
        "X11Window must receive and emit PointerDown from ButtonPress"
    );

    // 3. Simulate Xlib's implicit button-press pointer grab on the window's Xlib Display*.
    // Without XUngrabPointer + XSync in start_outbound_drag, x11rb's grab_pointer fails with ALREADY_GRABBED.
    unsafe {
        let lib = dlopen(c"libX11.so.6".as_ptr(), 1);
        assert!(!lib.is_null(), "libX11.so.6 must open");
        type XGrabPointerFn = unsafe extern "C" fn(
            *mut c_void,
            c_ulong,
            c_int,
            c_uint,
            c_int,
            c_int,
            c_ulong,
            c_ulong,
            c_ulong,
        ) -> c_int;
        type XSyncFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
        let grab_sym = dlsym(lib, c"XGrabPointer".as_ptr());
        let sync_sym = dlsym(lib, c"XSync".as_ptr());
        assert!(!grab_sym.is_null() && !sync_sym.is_null());
        let grab: XGrabPointerFn = std::mem::transmute(grab_sym);
        let xsync: XSyncFn = std::mem::transmute(sync_sym);
        let status = grab(
            display as *mut c_void,
            window as c_ulong,
            1,
            0x000C, // ButtonPressMask | ButtonReleaseMask
            1,      // GrabModeAsync
            1,      // GrabModeAsync
            0,
            0,
            c_ulong::from(server_time),
        );
        xsync(display as *mut c_void, 0);
        dlclose(lib);
        assert_eq!(
            status, 0,
            "XGrabPointer on Xlib display must succeed (GrabSuccess = 0)"
        );
    }

    // 4. Start outbound drag: XUngrabPointer must clear Xlib's grab so X11Session starts cleanly.
    win.start_file_drag(vec![tmp.clone()], None)
        .expect("X11 outbound drag must ungrab Xlib pointer and start without ALREADY_GRABBED");

    events.clear();
    let _ = win.wait_events_timeout(Some(5));
    win.poll_events(&mut events);
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, NativeEvent::OutboundDrag(OutboundDragEvent::Started))),
        "expected OutboundDrag(Started), got: {events:?}"
    );

    // 5. Drop cleanly cancels active outbound drag session.
    drop(win);
    let _ = std::fs::remove_file(&tmp);
}
