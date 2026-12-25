//! Regression tests for `PluginWindowManager::has_pending_events` and child-window wakefulness
//! when an OS event is buffered in a child window's userspace queue (e.g. Xlib `XPending > 0`
//! with an empty kernel socket fd).

use std::cell::Cell;
use std::rc::Rc;

use moose_morf::{
    Backdrop, NativeEvent, NativeWindow, ParentWindow, Placement, PluginWindowManager, UserIntent,
    WindowCaps, WindowRequest,
};
use morf::host::View;
use morf::prelude::{El, Ui, row, text};

struct StaticChildView {
    builds: Rc<Cell<usize>>,
}

impl View for StaticChildView {
    fn build(&mut self, _ui: &mut Ui) -> El {
        self.builds.set(self.builds.get() + 1);
        row([text("Child")]).pad(8.0)
    }
}

#[test]
fn plugin_window_manager_has_pending_events_tracks_queued_child_events() {
    let mut owner =
        NativeWindow::open(ParentWindow::Headless, 400, 300, "Main").expect("open headless owner");
    owner.set_work_area(Some((0, 0, 1920, 1080)));
    owner.set_window_caps(WindowCaps {
        windows: true,
        transient: true,
        positioning: true,
        backdrop: Backdrop::Opaque,
    });
    let mut mgr = PluginWindowManager::new(owner.window_caps());
    let builds = Rc::new(Cell::new(0));
    let opened = mgr
        .open_with_view(
            &owner,
            WindowRequest {
                title: "Popup".into(),
                size: (200, 120),
                min_size: (120, 80),
                resizable: false,
                placement: Placement::NearEditor { dx: 16, dy: 24 },
                focus: false,
                backdrop: Backdrop::Opaque,
            },
            UserIntent::from_input(0, 0),
            StaticChildView {
                builds: Rc::clone(&builds),
            },
        )
        .expect("open headless child window");

    // Settle initial frame to 0 Hz idle.
    let _ = mgr.tick_all(1.0 / 60.0);
    assert!(
        !mgr.tick_all(1.0 / 60.0),
        "settled headless child window must report idle"
    );
    assert!(
        !mgr.has_pending_events(),
        "settled PluginWindowManager must report no pending events"
    );

    // Queue an event on the child window without ticking it yet.
    mgr.window_mut(opened.id)
        .expect("child window")
        .push_event(NativeEvent::Expose);
    assert!(
        mgr.has_pending_events(),
        "PluginWindowManager::has_pending_events must detect queued child events"
    );

    // Ticking drains the queued event and returns to idle.
    assert!(
        mgr.tick_all(1.0 / 60.0),
        "tick_all must process the queued child Expose event"
    );
    assert!(
        !mgr.has_pending_events(),
        "has_pending_events must clear once tick_all pumps the child window"
    );
    assert!(
        !mgr.tick_all(1.0 / 60.0),
        "child window must settle back to 0 Hz idle after draining pending event"
    );
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod x11_child_pending {
    use super::*;
    use morf_os::RawSurfaceHandle;
    use std::ffi::{c_char, c_int, c_ulong, c_void};

    const RTLD_LAZY: c_int = 1;
    const POLLIN: i16 = 0x0001;
    const X_EXPOSE: c_int = 12;

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    #[repr(C)]
    struct XExposeEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: *mut c_void,
        window: c_ulong,
        x: c_int,
        y: c_int,
        width: c_int,
        height: c_int,
        count: c_int,
        _pad: [c_ulong; 16],
    }

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
    }

    #[test]
    fn plugin_window_manager_x11_child_detects_buffered_xpending_event() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }

        let owner = NativeWindow::open(ParentWindow::X11(0), 320, 200, "MORF Owner X11")
            .expect("open X11 owner window");
        let mut mgr = PluginWindowManager::new(owner.window_caps());
        let builds = Rc::new(Cell::new(0));
        let opened = mgr
            .open_with_view(
                &owner,
                WindowRequest {
                    title: "MORF Popup X11".into(),
                    size: (180, 120),
                    min_size: (100, 80),
                    resizable: false,
                    placement: Placement::NearEditor { dx: 16, dy: 24 },
                    focus: false,
                    backdrop: Backdrop::Opaque,
                },
                UserIntent::from_input(0, 0),
                StaticChildView {
                    builds: Rc::clone(&builds),
                },
            )
            .expect("open X11 child window");

        // Drain initial map/configure/expose frames until settled.
        for _ in 0..8 {
            let _ = mgr.tick_all(1.0 / 60.0);
        }
        assert!(
            !mgr.has_pending_events(),
            "settled X11 child window must have no pending events"
        );

        let child_win = mgr.window(opened.id).expect("child window");
        let Some(RawSurfaceHandle::Xlib {
            display: child_dpy,
            window: child_xwin,
        }) = child_win.raw_surface_handle()
        else {
            panic!("expected Xlib RawSurfaceHandle on X11 child window");
        };
        let child_fd = child_win.event_fd().expect("child event_fd");
        let child_dpy = child_dpy as *mut c_void;

        // Put an Expose event directly into Xlib's userspace event queue (identical to what
        // happens when an Xlib round-trip drains an arriving event out of the kernel socket).
        // SAFETY: `libX11.so.6` is already loaded by `NativeWindow::open`; symbols match libX11 ABI.
        unsafe {
            let lib = dlopen(c"libX11.so.6".as_ptr(), RTLD_LAZY);
            assert!(!lib.is_null(), "dlopen(libX11.so.6) must succeed");
            let put_back_sym = dlsym(lib, c"XPutBackEvent".as_ptr());
            let pending_sym = dlsym(lib, c"XPending".as_ptr());
            assert!(
                !put_back_sym.is_null() && !pending_sym.is_null(),
                "XPutBackEvent / XPending symbols must exist"
            );
            let put_back = std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*mut c_void, *mut XExposeEvent) -> c_int,
            >(put_back_sym);
            let pending = std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*mut c_void) -> c_int,
            >(pending_sym);

            let mut ev = XExposeEvent {
                ev_type: X_EXPOSE,
                serial: 0,
                send_event: 1,
                display: child_dpy,
                window: child_xwin as c_ulong,
                x: 0,
                y: 0,
                width: 32,
                height: 32,
                count: 0,
                _pad: [0; 16],
            };
            put_back(child_dpy, &mut ev);

            let mut pfd = PollFd {
                fd: child_fd,
                events: POLLIN,
                revents: 0,
            };
            assert_eq!(
                poll(&mut pfd, 1, 0),
                0,
                "precondition: child kernel socket fd must be empty"
            );
            assert!(
                pending(child_dpy) > 0,
                "precondition: child Xlib queue must have buffered Expose event"
            );
            dlclose(lib);
        }

        // Before ticking, `PluginWindowManager::has_pending_events()` must detect the buffered
        // Xlib event so callers do not sleep forever in `poll(child_fd)`.
        assert!(
            mgr.has_pending_events(),
            "PluginWindowManager::has_pending_events must return true when child XPending > 0"
        );

        // Ticking drains the buffered event and clears `has_pending_events()`.
        let _ = mgr.tick_all(1.0 / 60.0);
        assert!(
            !mgr.has_pending_events(),
            "PluginWindowManager::has_pending_events must return false after tick_all drains child Xlib queue"
        );
    }
}
