//! Empirical live X11/Xvfb native desktop edge docking integration test.
//!
//! Proves on a real Xvfb server:
//! 1. `NativeWindow::open_with_options(ParentWindow::X11(0), ..., WindowOpenOptions { dock: Some(...) })`
//!    sets `_NET_WM_WINDOW_TYPE = _NET_WM_WINDOW_TYPE_DOCK`, `_NET_WM_STRUT_PARTIAL`, and `_NET_WM_STRUT`,
//!    and reports `is_dock_reserved() == true`.
//! 2. Live `set_dock_thickness(220)` updates `_NET_WM_STRUT_PARTIAL`, `_NET_WM_STRUT`, and the X11 window width.
//! 3. Thickness below `MIN_DOCK_THICKNESS_PX` (`100`) clamps cleanly to `100`.

#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

use morf_os::{DockEdge, DockOptions, NativeWindow, ParentWindow, RawSurfaceHandle, WindowOpenOptions};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
use x11rb::rust_connection::RustConnection;

fn intern(conn: &RustConnection, name: &[u8]) -> u32 {
    conn.intern_atom(false, name).expect("intern_atom").reply().expect("intern reply").atom
}

fn read_u32_prop(conn: &RustConnection, win: u32, prop: u32, ty: AtomEnum) -> Vec<u32> {
    let reply = conn
        .get_property(false, win, prop, ty, 0, 64)
        .expect("get_property")
        .reply()
        .expect("get_property reply");
    reply.value32().map(Iterator::collect).unwrap_or_default()
}

#[test]
fn x11_dock_sets_ewmh_type_and_struts_and_updates_thickness_live() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let opts = WindowOpenOptions {
        dock: Some(DockOptions::new(DockEdge::Left, 160, None)),
        ..WindowOpenOptions::default()
    };
    let mut win = NativeWindow::open_with_options(
        ParentWindow::X11(0),
        640,
        480,
        "MORF X11 Dock Xvfb",
        opts,
    )
    .expect("open docked X11 window on Xvfb");

    assert!(win.is_dock_reserved(), "outer Left edge on Xvfb must reserve dock strut");
    assert_eq!(win.dock_edge(), Some(DockEdge::Left));
    assert_eq!(win.size().0, 160);

    let Some(RawSurfaceHandle::Xlib { window, .. }) = win.raw_surface_handle() else {
        panic!("expected Xlib RawSurfaceHandle");
    };
    let xid = window as u32;

    let (conn, screen_num) = RustConnection::connect(None).expect("connect x11rb to Xvfb");
    let root = conn.setup().roots[screen_num].root;
    let root_geom = conn.get_geometry(root).expect("root geom").reply().expect("root geom reply");
    let root_h = u32::from(root_geom.height);

    let atom_wm_type = intern(&conn, b"_NET_WM_WINDOW_TYPE");
    let atom_dock = intern(&conn, b"_NET_WM_WINDOW_TYPE_DOCK");
    let atom_partial = intern(&conn, b"_NET_WM_STRUT_PARTIAL");
    let atom_strut = intern(&conn, b"_NET_WM_STRUT");

    let wm_type = read_u32_prop(&conn, xid, atom_wm_type, AtomEnum::ATOM);
    assert!(wm_type.contains(&atom_dock), "expected _NET_WM_WINDOW_TYPE_DOCK, got {wm_type:?}");

    let partial = read_u32_prop(&conn, xid, atom_partial, AtomEnum::CARDINAL);
    assert_eq!(partial, vec![160, 0, 0, 0, 0, root_h - 1, 0, 0, 0, 0, 0, 0]);

    let strut = read_u32_prop(&conn, xid, atom_strut, AtomEnum::CARDINAL);
    assert_eq!(strut, vec![160, 0, 0, 0]);

    let geom = conn.get_geometry(xid).expect("win geom").reply().expect("win geom reply");
    assert_eq!(u32::from(geom.width), 160);
    assert_eq!(u32::from(geom.height), root_h);

    // Live thickness resize to 220 px
    win.set_dock_thickness(220);
    assert_eq!(win.size(), (220, root_h));

    let partial_after = read_u32_prop(&conn, xid, atom_partial, AtomEnum::CARDINAL);
    assert_eq!(partial_after, vec![220, 0, 0, 0, 0, root_h - 1, 0, 0, 0, 0, 0, 0]);

    let strut_after = read_u32_prop(&conn, xid, atom_strut, AtomEnum::CARDINAL);
    assert_eq!(strut_after, vec![220, 0, 0, 0]);

    // On bare Xvfb geometry updates immediately and exact to 1px; under a live fractional-DPI
    // XWayland WM, ConfigureRequest settles asynchronously and may round by 1px.
    let atom_wm_check = intern(&conn, b"_NET_SUPPORTING_WM_CHECK");
    let has_wm = !read_u32_prop(&conn, root, atom_wm_check, AtomEnum::WINDOW).is_empty();
    let tol = u32::from(has_wm);
    let mut events = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut width_after = 0u32;
    while std::time::Instant::now() < deadline {
        win.poll_events(&mut events);
        width_after = u32::from(
            conn.get_geometry(xid).expect("win geom 2").reply().expect("win geom 2 reply").width,
        );
        if width_after.abs_diff(220) <= tol {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        width_after.abs_diff(220) <= tol,
        "expected X11 geometry width 220 (±{tol}), got {width_after}",
    );
    assert!(
        events.iter().any(|ev| matches!(ev, morf_os::NativeEvent::Resize(220, h) if *h == root_h)),
        "live set_dock_thickness(220) must emit NativeEvent::Resize(220, {root_h}), got {events:?}",
    );

    // Clamping below MIN_DOCK_THICKNESS_PX (100)
    win.set_dock_thickness(40);
    assert_eq!(win.size().0, 100);
    let partial_clamped = read_u32_prop(&conn, xid, atom_partial, AtomEnum::CARDINAL);
    assert_eq!(partial_clamped[0], 100);

    win.close();
}
