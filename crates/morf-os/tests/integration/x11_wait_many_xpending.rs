//! Empirical live X11/Xvfb regression test for multi-window `wait_many_timeout_detailed`
//! when an XEvent is already buffered in Xlib's userspace event queue (`XPending > 0`,
//! kernel socket fd empty after an Xlib round-trip).

#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use crate::common;

use morf_os::{NativeEvent, NativeWindow, ParentWindow, RawSurfaceHandle, WaitWake};
use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, EXPOSE_EVENT, EventMask, ExposeEvent};
use x11rb::rust_connection::RustConnection;

const RTLD_LAZY: c_int = 1;
const POLLIN: i16 = 0x0001;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
}

struct XlibProcs {
    lib: *mut c_void,
    pending: unsafe extern "C" fn(*mut c_void) -> c_int,
    get_input_focus: unsafe extern "C" fn(*mut c_void, *mut c_ulong, *mut c_int) -> c_int,
}

impl XlibProcs {
    fn load() -> Self {
        // SAFETY: `libX11.so.6` is already loaded by `NativeWindow::open` on X11.
        let lib = unsafe { dlopen(c"libX11.so.6".as_ptr(), RTLD_LAZY) };
        assert!(!lib.is_null(), "dlopen(libX11.so.6) must succeed");
        let p_sym = unsafe { dlsym(lib, c"XPending".as_ptr()) };
        let f_sym = unsafe { dlsym(lib, c"XGetInputFocus".as_ptr()) };
        assert!(!p_sym.is_null() && !f_sym.is_null(), "Xlib symbols missing");
        Self {
            lib,
            // SAFETY: symbol signatures match libX11's `XPending` and `XGetInputFocus`.
            pending: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> c_int>(
                    p_sym,
                )
            },
            get_input_focus: unsafe {
                std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut c_void, *mut c_ulong, *mut c_int) -> c_int,
                >(f_sym)
            },
        }
    }

    fn xpending(&self, display: *mut c_void) -> c_int {
        // SAFETY: caller supplies a live Xlib `Display *` owned by `NativeWindow`.
        unsafe { (self.pending)(display) }
    }

    fn round_trip(&self, display: *mut c_void) {
        let mut focus: c_ulong = 0;
        let mut revert: c_int = 0;
        // SAFETY: caller supplies a live Xlib `Display *`; out-pointers are valid.
        unsafe {
            (self.get_input_focus)(display, &mut focus, &mut revert);
        }
    }
}

impl Drop for XlibProcs {
    fn drop(&mut self) {
        if !self.lib.is_null() {
            // SAFETY: `self.lib` came from `dlopen`.
            unsafe {
                dlclose(self.lib);
            }
        }
    }
}

fn drain_until_quiet(win: &mut NativeWindow, xlib: &XlibProcs, display: *mut c_void) {
    let mut evs = Vec::new();
    for _ in 0..8 {
        xlib.round_trip(display);
        evs.clear();
        win.poll_events(&mut evs);
        if evs.is_empty() && xlib.xpending(display) == 0 {
            break;
        }
    }
}

/// Sends a real X11 `Expose` event to `window`, then triggers an Xlib round-trip on `display`
/// so Xlib drains the event out of the kernel socket into its userspace queue (`XPending > 0`,
/// `poll(fd, 0) == 0`).
fn buffer_expose_in_xlib_userspace_queue(
    conn: &RustConnection,
    xlib: &XlibProcs,
    display: *mut c_void,
    window: u32,
    fd: i32,
) {
    let expose = ExposeEvent {
        response_type: EXPOSE_EVENT,
        sequence: 0,
        window,
        x: 0,
        y: 0,
        width: 32,
        height: 32,
        count: 0,
    };
    conn.send_event(false, window, EventMask::EXPOSURE, expose)
        .expect("send_event(Expose)");
    conn.flush().expect("flush send_event");
    // Synchronize the sender connection so the X server has already dispatched Expose to `display`.
    let _ = conn
        .get_input_focus()
        .expect("sender round-trip")
        .reply()
        .expect("sender round-trip reply");

    // Perform an Xlib round-trip on the receiver `display` (mirroring CPU present / geometry query):
    // Xlib reads the socket up to the GetInputFocus reply, buffering the earlier Expose event in
    // its userspace queue while emptying the kernel socket buffer.
    xlib.round_trip(display);

    let mut pfd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd` points to one valid `PollFd`.
    let rc = unsafe { poll(&mut pfd, 1, 0) };
    assert_eq!(
        rc, 0,
        "precondition: kernel X11 socket fd must be empty after Xlib round-trip"
    );
    assert!(
        xlib.xpending(display) > 0,
        "precondition: Expose must be buffered in Xlib userspace queue (XPending > 0)"
    );
}

#[test]
fn x11_wait_many_timeout_wakes_immediately_on_buffered_xpending_event() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };

    let mut primary = NativeWindow::open(ParentWindow::X11(0), 200, 140, "MORF Primary X11")
        .expect("open primary X11 window");
    let mut child = NativeWindow::open(ParentWindow::X11(0), 160, 100, "MORF Child X11")
        .expect("open child X11 window");

    let Some(RawSurfaceHandle::Xlib {
        display: primary_dpy,
        window: primary_win,
    }) = primary.raw_surface_handle()
    else {
        panic!("expected Xlib RawSurfaceHandle on primary window");
    };
    let Some(RawSurfaceHandle::Xlib {
        display: child_dpy, ..
    }) = child.raw_surface_handle()
    else {
        panic!("expected Xlib RawSurfaceHandle on child window");
    };

    let primary_fd = primary.event_fd().expect("primary event_fd");
    let child_fd = child.event_fd().expect("child event_fd");
    let xlib = XlibProcs::load();

    let primary_dpy = primary_dpy as *mut c_void;
    let child_dpy = child_dpy as *mut c_void;
    drain_until_quiet(&mut primary, &xlib, primary_dpy);
    drain_until_quiet(&mut child, &xlib, child_dpy);

    let (conn, _) = RustConnection::connect(None).expect("x11rb connect");
    buffer_expose_in_xlib_userspace_queue(
        &conn,
        &xlib,
        primary_dpy,
        primary_win as u32,
        primary_fd,
    );

    let start = Instant::now();
    let wake = primary.wait_many_timeout_detailed(&[child_fd], Some(1500));
    let elapsed = start.elapsed();

    assert_eq!(
        wake,
        WaitWake::Primary,
        "wait_many_timeout_detailed must return WaitWake::Primary when Xlib already buffered an event (elapsed={elapsed:?})"
    );
    assert!(
        elapsed < Duration::from_millis(250),
        "wait_many_timeout_detailed must wake immediately instead of sleeping for timeout (elapsed={elapsed:?})"
    );

    let mut evs = Vec::new();
    primary.poll_events(&mut evs);
    assert!(
        evs.iter().any(|ev| matches!(ev, NativeEvent::Expose)),
        "buffered Expose event must be delivered by poll_events, got {evs:?}"
    );
    assert!(
        !primary.has_pending_events(),
        "has_pending_events must return false once poll_events drained the buffered event"
    );
}

#[test]
fn x11_has_pending_events_detects_buffered_xpending_and_clears_after_poll() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };

    let mut child = NativeWindow::open(ParentWindow::X11(0), 160, 100, "MORF Child Pending X11")
        .expect("open child X11 window");
    let Some(RawSurfaceHandle::Xlib {
        display: child_dpy,
        window: child_win,
    }) = child.raw_surface_handle()
    else {
        panic!("expected Xlib RawSurfaceHandle on child window");
    };
    let child_fd = child.event_fd().expect("child event_fd");
    let child_dpy = child_dpy as *mut c_void;
    let xlib = XlibProcs::load();

    drain_until_quiet(&mut child, &xlib, child_dpy);
    assert!(
        !child.has_pending_events(),
        "quiet X11 window must report has_pending_events() == false"
    );

    let (conn, _) = RustConnection::connect(None).expect("x11rb connect");
    buffer_expose_in_xlib_userspace_queue(&conn, &xlib, child_dpy, child_win as u32, child_fd);

    assert!(
        child.has_pending_events(),
        "child window with buffered Xlib event (XPending > 0, empty kernel fd) must report has_pending_events() == true"
    );

    let mut evs = Vec::new();
    child.poll_events(&mut evs);
    assert!(
        evs.iter().any(|ev| matches!(ev, NativeEvent::Expose)),
        "poll_events must deliver buffered Expose, got {evs:?}"
    );
    assert!(
        !child.has_pending_events(),
        "has_pending_events must return false after poll_events drains Xlib queue"
    );
}

#[test]
fn headless_has_pending_events_and_wait_many_detect_queued_events() {
    let mut win = NativeWindow::open(ParentWindow::Headless, 120, 80, "Headless Pending")
        .expect("open headless window");
    assert!(!win.has_pending_events());

    win.push_event(NativeEvent::Expose);
    assert!(
        win.has_pending_events(),
        "queued headless event must report has_pending_events() == true"
    );

    // Consume the wake flag without draining `queue`; `wait_many_timeout_detailed` with a non-empty
    // `extra_fds` slice must still wake immediately as Primary because `queue` is non-empty.
    let _ = win.wait_events_timeout(Some(0));
    assert!(win.has_pending_events());
    let pipe_fds = {
        let mut fds = [0i32; 2];
        let rc = unsafe {
            unsafe extern "C" {
                fn pipe(fds: *mut c_int) -> c_int;
            }
            pipe(fds.as_mut_ptr())
        };
        assert_eq!(rc, 0, "pipe() must succeed");
        fds
    };
    let wake = win.wait_many_timeout_detailed(&[pipe_fds[0]], Some(500));
    unsafe {
        unsafe extern "C" {
            fn close(fd: c_int) -> c_int;
        }
        close(pipe_fds[0]);
        close(pipe_fds[1]);
    }
    assert_eq!(
        wake,
        WaitWake::Primary,
        "headless wait_many_timeout_detailed must wake Primary when events remain queued"
    );

    let mut evs = Vec::new();
    win.poll_events(&mut evs);
    assert_eq!(evs, vec![NativeEvent::Expose]);
    assert!(
        !win.has_pending_events(),
        "has_pending_events must clear after poll_events"
    );
}
